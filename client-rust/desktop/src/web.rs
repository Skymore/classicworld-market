//! STA-only WebView2 host. Serve only the bundled React build from memory.
//! Top-level navigation is pinned. Iframes never get a native message handler.
use crate::{wide, Result};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ptr::null_mut,
    sync::mpsc,
};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    core::{w, Interface, PCWSTR, PWSTR},
    Win32::{
        Foundation::{E_POINTER, HWND, RECT},
        System::Com::*,
        UI::Shell::SHCreateMemStream,
    },
};
use windows_sys::Win32::{Foundation::HWND as Handle, UI::WindowsAndMessaging::*};
pub const WORKSPACE: &str = "http://127.0.0.1:17872/";
// The site allows embedded views under loopback parents. Both origins
// are fully served by this WebView, on distinct ports, with no listeners.
const ROOT: &str = "http://127.0.0.1:17871/";
const ASSETS: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/assets.rs"));
const LOADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/loader.bin"));
pub const MESSAGE: u32 = WM_APP + 28;
struct View {
    host: Handle,
    overlay: bool,
    zoom: Cell<f64>,
    controller: ICoreWebView2Controller,
    view: ICoreWebView2,
}
thread_local! {
 static VIEWS:RefCell<Vec<View>>=const{RefCell::new(Vec::new())};
 static PENDING:RefCell<VecDeque<(bool,Value)>>=const{RefCell::new(VecDeque::new())};
 static PROBE:Cell<u8>=const{Cell::new(0)};
 static MOUNTED:Cell<bool>=const{Cell::new(false)};
 static TEST:Cell<bool>=const{Cell::new(false)};
}
pub fn mounted() -> bool {
    MOUNTED.get()
}
pub fn testing() -> bool {
    TEST.get()
}
pub fn public_probe() -> bool {
    cfg!(debug_assertions) && testing() && std::env::var("CW_TEST_PUBLIC").as_deref() == Ok("1")
}
pub fn success() -> bool {
    PROBE.get() == 3
}

fn response(path: &str) -> Option<(&'static str, std::borrow::Cow<'static, [u8]>)> {
    use std::borrow::Cow;
    if path == "native.js" {
        return Some((
            "application/javascript",
            Cow::Borrowed(include_bytes!("native.js")),
        ));
    }
    let Ok(i) = ASSETS.binary_search_by_key(&path, |a| a.0) else {
        // Future IDs may be absent in a given offline asset set. Do not
        // substitute the icon of another known monster or issue a web request.
        let key = path
            .strip_prefix("grind-icons/monsters/")
            .or_else(|| path.strip_prefix("grind-icons/skills/"))?
            .strip_suffix(".png")?;
        if !(1..=10).contains(&key.len()) || !key.bytes().all(|x| x.is_ascii_digit()) {
            return None;
        }
        return Some(("image/svg+xml",Cow::Borrowed(br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#f8e9be" stroke="#986233" stroke-width="1.5" d="M12 2 22 8v8l-10 6-10-6V8z"/><path stroke-linecap="round" stroke="#744325" stroke-width="2.2" fill="none" d="M9 9a3 3 0 1 1 5 2l-2 2v.5M12 16.8v.2"/></svg>"##)));
    };
    let data = ASSETS[i].1;
    if path == "web/css/client.css" {
        let mut css = data.to_vec();
        css.extend_from_slice(include_bytes!("workspace.css"));
        return Some(("text/css", Cow::Owned(css)));
    }
    if path == "web/index.html" {
        if testing() {
            let text=std::str::from_utf8(data).ok()?.replace("</body>",r#"<script>
            if(location.pathname==='/watch'){
               fetch('/api/v1/account?stats=0').then(r=>r.json()).then(profile=>{
                const poll=setInterval(()=>{if(profile.sync_scope==='watch' && document.querySelector('.watch-page')){clearInterval(poll);window.parent.postMessage({probe:'watch'},'http://127.0.0.1:17871');}},100);
               });
            }
            const ready=setInterval(()=>{const app=document.querySelector('[data-client-pane]');if(app&&app.querySelector('[data-account-pane], [data-native-start]')){clearInterval(ready);window.parent.postMessage({probe:app.dataset.clientPane},'http://127.0.0.1:17871');}},100);
            </script></body>"#);
            return Some(("text/html; charset=utf-8", Cow::Owned(text.into_bytes())));
        }
        return Some(("text/html; charset=utf-8", Cow::Borrowed(data)));
    }
    let kind = match path.rsplit('.').next()? {
        "html" => {
            let html = std::str::from_utf8(data).ok()?.replace(
                "</head>",
                if public_probe() {
                    r#"<script src="/native.js" data-test="public"></script></head>"#
                } else if testing() {
                    "<script src=\"/native.js\" data-test=\"1\"></script></head>"
                } else {
                    "<script src=\"/native.js\"></script></head>"
                },
            );
            #[cfg(feature = "internal-tools")]
            let html = html.replace(
                "src=\"/native.js\"",
                "src=\"/native.js\" data-internal=\"1\"",
            );
            let html = if path == "index.html" {
                html.replace(
                    "</head>",
                    &format!("<style>{}</style></head>", include_str!("desktop.css")),
                )
            } else {
                html
            };
            return Some(("text/html; charset=utf-8", Cow::Owned(html.into_bytes())));
        }
        "js" => "application/javascript",
        "css" => "text/css",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "mp3" => "audio/mpeg",
        _ => return None,
    };
    Some((kind, Cow::Borrowed(data)))
}
// Load only the exact SDK bytes embedded in the verified executable. Keep a
// read lock over validation and load. No search on PATH or the working directory.
unsafe fn environment() -> Result<ICoreWebView2Environment> {
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        io::{Read, Write},
        os::windows::fs::OpenOptionsExt,
    };
    use windows_sys::Win32::System::LibraryLoader::*;
    let root = crate::home()?.join("webview");
    fs::create_dir_all(&root)?;
    let dll = root.join(format!(
        "loader-{}.dll",
        hex::encode(Sha256::digest(LOADER))
    ));
    if !dll.try_exists()? {
        let mut f = fs::File::create_new(&dll)?;
        f.write_all(LOADER)?;
        f.sync_all()?;
    }
    let handle = fs::File::options().read(true).share_mode(1).open(&dll)?;
    let mut buf = Vec::new();
    (&handle)
        .take(LOADER.len() as u64 + 1)
        .read_to_end(&mut buf)?;
    if buf != LOADER {
        return Err("WebView2 加载器校验失败".into());
    }
    let module = LoadLibraryExW(
        wide(dll.to_str().ok_or("无效目录")?).as_ptr(),
        null_mut(),
        LOAD_LIBRARY_SEARCH_SYSTEM32,
    );
    if module.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    type Init = unsafe extern "system" fn(
        *const u16,
        *const u16,
        *mut std::ffi::c_void,
        *mut std::ffi::c_void,
    ) -> windows::core::HRESULT;
    let init: Init = std::mem::transmute(
        GetProcAddress(
            module,
            c"CreateCoreWebView2EnvironmentWithOptions".as_ptr().cast(),
        )
        .ok_or("WebView2 API 不可用")?,
    );
    let profile = wide(
        root.join(if testing() { "test" } else { "profile" })
            .to_str()
            .ok_or("无效目录")?,
    );
    let (tx, rx) = mpsc::channel();
    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| {
            init(
                std::ptr::null(),
                profile.as_ptr(),
                null_mut(),
                handler.as_raw(),
            )
            .ok()
            .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |hr, env| {
            let _ =
                tx.send(hr.and_then(|_| env.ok_or_else(|| windows::core::Error::from(E_POINTER))));
            Ok(())
        }),
    )
    .map_err(|e| format!("WebView2 {e:?}"))?;
    Ok(rx.recv()??)
}
unsafe fn create(
    env: &ICoreWebView2Environment,
    h: Handle,
    main: Handle,
    overlay: bool,
) -> Result<View> {
    let (tx, rx) = mpsc::channel();
    let e = env.clone();
    CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| {
            e.CreateCoreWebView2Controller(HWND(h), &handler)
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |hr, x| {
            let _ =
                tx.send(hr.and_then(|_| x.ok_or_else(|| windows::core::Error::from(E_POINTER))));
            Ok(())
        }),
    )
    .map_err(|e| format!("WebView2 {e:?}"))?;
    let controller = rx.recv()??;
    let view = controller.CoreWebView2()?;
    let prefs = view.Settings()?;
    prefs.SetAreDefaultContextMenusEnabled(false)?;
    prefs.SetAreDevToolsEnabled(false)?;
    prefs.SetIsZoomControlEnabled(false)?;
    prefs.SetAreHostObjectsAllowed(false)?;
    let mut token = Default::default();
    let url = format!(
        "{ROOT}{}",
        if overlay {
            "overlay.html"
        } else {
            "index.html"
        }
    );
    let expected = url.clone();
    view.add_NavigationStarting(
        &NavigationStartingEventHandler::create(Box::new(move |_, args| {
            if let Some(a) = args {
                let mut p = PWSTR::null();
                a.Uri(&mut p)?;
                if CoTaskMemPWSTR::from(p).to_string() != expected {
                    a.SetCancel(true)?
                }
            }
            Ok(())
        })),
        &mut token,
    )?;
    view.add_NewWindowRequested(
        &NewWindowRequestedEventHandler::create(Box::new(|_, a| {
            if let Some(a) = a {
                a.SetHandled(true)?
            }
            Ok(())
        })),
        &mut token,
    )?;
    let e = env.clone();
    view.cast::<ICoreWebView2_22>()?
        .AddWebResourceRequestedFilterWithRequestSourceKinds(
            if testing() && !public_probe() {
                w!("*")
            } else {
                w!("http://127.0.0.1:17871/*")
            },
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
            COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
        )?;
    view.cast::<ICoreWebView2_22>()?
        .AddWebResourceRequestedFilterWithRequestSourceKinds(
            w!("http://127.0.0.1:17872/*"),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
            COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
        )?;
    view.add_WebResourceRequested(&WebResourceRequestedEventHandler::create(Box::new(move|_,args|{
 if let Some(a)=args{
 let mut p=PWSTR::null();a.Request()?.Uri(&mut p)?;
 let url=CoTaskMemPWSTR::from(p).to_string();
 let path=url.split('?').next().unwrap_or("");
 let asset=if let Some(local)=path.strip_prefix(WORKSPACE){
   if local.starts_with("api/"){return crate::watch::handle(&e,&a,&url[WORKSPACE.len()-1..])}
   match local{
      "watch"|"client/account"|"client/sweep"=>response("web/index.html"),
      x if x.starts_with("web/")=>response(x),
      _=>None,
   }
 }else{path.strip_prefix(ROOT).filter(|x|!x.starts_with("web/")).and_then(response)};
 let code=if asset.is_some(){200}else{404};
 let(kind,bytes)=asset.unwrap_or(("text/plain",std::borrow::Cow::Borrowed(b"Missing")));
 let stream=SHCreateMemStream(Some(&bytes)).ok_or_else(||windows::core::Error::from(E_POINTER))?;
 let headers=wide(&format!("Content-Type: {kind}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n"));
 let r=e.CreateWebResourceResponse(&stream,code,w!("Response"),PCWSTR(headers.as_ptr()))?;
 a.SetResponse(&r)?;
 }
 Ok(())})),&mut token)?;
    let expected = url.clone();
    view.add_WebMessageReceived(
        &WebMessageReceivedEventHandler::create(Box::new(move |_, a| {
            if let Some(a) = a {
                let mut p = PWSTR::null();
                a.Source(&mut p)?;
                if CoTaskMemPWSTR::from(p).to_string() != expected {
                    return Ok(());
                }
                let mut raw = PWSTR::null();
                a.WebMessageAsJson(&mut raw)?;
                let msg = CoTaskMemPWSTR::from(raw).to_string();
                if msg.len() <= 262144
                    || (msg.len() <= 1410000 && !overlay && msg.contains("\"report_bug\""))
                {
                    if let Ok(req) = serde_json::from_str::<Value>(&msg) {
                        PENDING.with_borrow_mut(|q| {
                            if q.len() < 64 {
                                q.push_back((overlay, req));
                                PostMessageW(main, MESSAGE, 0, 0);
                            }
                        });
                    }
                }
            }
            Ok(())
        })),
        &mut token,
    )?;
    let x = View {
        host: h,
        overlay,
        zoom: Cell::new(1.0),
        controller,
        view,
    };
    x.resize();
    x.controller.SetIsVisible(true)?;
    x.view.Navigate(PCWSTR(wide(&url).as_ptr()))?;
    Ok(x)
}
fn fit_zoom(width: i32, height: i32, dpi: u32) -> f64 {
    let logical = 96. / f64::from(dpi.max(1));
    ((width as f64 / 880.).min(height as f64 / 620.) * logical).clamp(0.25, 1.)
}
#[test]
fn compact_work_area() {
    assert_eq!(fit_zoom(880, 740, 96), 1.);
    assert_eq!(fit_zoom(1320, 1110, 144), 1.);
    assert!(fit_zoom(1366, 720, 120) < 1.);
    assert!(fit_zoom(736, 520, 96) * 880. <= 736.);
}
impl View {
    unsafe fn resize(&self) {
        let mut r = std::mem::zeroed();
        GetClientRect(self.host, &mut r);
        if !self.overlay && r.right > 0 && r.bottom > 0 {
            let dpi = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(self.host);
            let zoom = fit_zoom(r.right, r.bottom, dpi);
            if zoom != self.zoom.get() && self.controller.SetZoomFactor(zoom).is_ok() {
                self.zoom.set(zoom);
            }
        }
        let _ = self.controller.SetBounds(RECT {
            left: 0,
            top: 0,
            right: r.right,
            bottom: r.bottom,
        });
    }
}
pub unsafe fn start(h: Handle, panel: Handle, test: bool) -> Result<()> {
    TEST.set(test);
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    let env = environment()?;
    let a = create(&env, h, h, false)?;
    VIEWS.with_borrow_mut(|v| v.push(a));
    let b = create(&env, panel, h, true)?;
    VIEWS.with_borrow_mut(|v| v.push(b));
    Ok(())
}
pub unsafe fn resize(h: Handle) {
    VIEWS.with_borrow(|v| {
        for x in v {
            if x.host == h {
                x.resize()
            }
        }
    })
}
pub unsafe fn close() {
    crate::watch::close();
    let list = VIEWS.take();
    for x in list {
        let _ = x.controller.Close();
    }
    CoUninitialize();
}
pub fn post(overlay: bool, msg: Value) {
    post_encoded(overlay, wide(&msg.to_string()))
}
pub fn post_encoded(overlay: bool, data: Vec<u16>) {
    if data.last() != Some(&0) {
        return;
    }
    let view = VIEWS.with_borrow(|v| v.get(usize::from(overlay)).map(|x| x.view.clone()));
    if let Some(v) = view {
        unsafe {
            let _ = v.PostWebMessageAsJson(PCWSTR(data.as_ptr()));
        }
    }
}
pub unsafe fn receive(h: Handle) {
    let Some((o, m)) = PENDING.with_borrow_mut(|q| q.pop_front()) else {
        return;
    };
    if !o && m["method"] == "mounted" {
        MOUNTED.set(true);
        return;
    }
    if testing() && m["method"] == "snapshot" {
        if let Some(folder) = std::env::var_os("CW_UI_TEST_DIR") {
            let file = match m["name"].as_str() {
                Some("watch") if public_probe() => "watch.png",
                Some("home") if public_probe() => "home.png",
                Some("dex") if public_probe() => "dex.png",
                Some("selling") if public_probe() => "selling.png",
                Some("tools") if public_probe() => "tools.png",
                Some("board") if public_probe() => "board.png",
                Some("all") if public_probe() => "all.png",
                Some("scan") => "scan.png",
                Some("account") => "account.png",
                Some("sweep") => "sweep.png",
                Some("settings") => "settings.png",
                Some("live") => "live.png",
                Some("history") => "history.png",
                Some("run") => "run.png",
                _ => return,
            };
            let path = std::path::PathBuf::from(folder).join(file);
            if let Some(view) = VIEWS.with_borrow(|v| v.first().map(|x| x.view.clone())) {
                if let Err(e) = preview(view, &path) {
                    eprintln!("preview {e}")
                }
            }
        }
        post(false, json!({"captured":m["name"]}));
        return;
    }
    if testing() && m["method"] == "tested" {
        if m["name"] == "ok" {
            PROBE.set(PROBE.get() | if o { 2 } else { 1 })
        } else {
            eprintln!("UI probe failed: {}", m["name"]);
            PostMessageW(h, WM_CLOSE, 0, 0);
        }
        if success() {
            PostMessageW(h, WM_CLOSE, 0, 0);
        }
        return;
    }
    let Some(id) = m["id"].as_u64() else { return };
    if !o && !testing() && (crate::services::dispatch(id, &m) || crate::cloud::dispatch(h, id, &m))
    {
        return;
    }
    let result = crate::desktop::command(
        h,
        o,
        m["method"].as_str().unwrap_or_default(),
        m["name"].as_str().unwrap_or_default(),
        &m["value"],
    );
    post(
        o,
        match result {
            Ok(data) => json!({"id":id,"data":data}),
            Err(e) => json!({"id":id,"error":e.to_string()}),
        },
    )
}
#[test]
fn only_compiled_resources() {
    assert!(ROOT.starts_with("http://127.0.0.1:") && ROOT != WORKSPACE);
    assert!(include_str!("native.js").contains(ROOT.trim_end_matches('/')));
    assert!(response("index.html").is_some());
    assert_eq!(
        response("grind-icons/monsters/1.png").unwrap().0,
        "image/png"
    );
    assert_eq!(
        response("grind-icons/monsters/4294967295.png").unwrap().0,
        "image/svg+xml"
    );
    assert!(response("grind-icons/monsters/../1.png").is_none());
    assert!(response("../settings.json").is_none());
    assert!(response("https://mxd.ruit.me").is_none());
}

// Optional capture in isolated smoke tests only. Never capture a user's
// app session, desktop or game. The test pages have no personal data.
unsafe fn preview(view: ICoreWebView2, path: &std::path::Path) -> Result<()> {
    use windows::Win32::UI::Shell::SHCreateStreamOnFileEx;
    let stream = SHCreateStreamOnFileEx(
        PCWSTR(wide(path.to_str().ok_or("invalid path")?).as_ptr()),
        (STGM_WRITE | STGM_SHARE_EXCLUSIVE).0,
        0,
        true,
        None,
    )?;
    let sink = stream.clone();
    CapturePreviewCompletedHandler::wait_for_async_operation(
        Box::new(move |cb| {
            view.CapturePreview(COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, &sink, &cb)
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |hr| {
            hr?;
            stream.Commit(STGC_DEFAULT)?;
            Ok(())
        }),
    )
    .map_err(|e| format!("{e:?}"))?;
    Ok(())
}
