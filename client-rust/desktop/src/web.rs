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
const ROOT: &str = "https://onebanana.invalid/";
const ASSETS: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/assets.rs"));
const LOADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/loader.bin"));
pub const MESSAGE: u32 = WM_APP + 28;
struct View {
    host: Handle,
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
    let i = ASSETS.binary_search_by_key(&path, |a| a.0).ok()?;
    let data = ASSETS[i].1;
    if path == "web/index.html" {
        if testing() {
            let text=std::str::from_utf8(data).ok()?.replace("</body>",r#"<script>
            const ready=setInterval(()=>{const app=document.querySelector('[data-client-pane]');if(app&&app.querySelector('[data-account-pane]')){clearInterval(ready);window.parent.postMessage({probe:app.dataset.clientPane},'https://onebanana.invalid');}},100);
            </script></body>"#);
            return Some(("text/html; charset=utf-8", Cow::Owned(text.into_bytes())));
        }
        return Some(("text/html; charset=utf-8", Cow::Borrowed(data)));
    }
    let kind = match path.rsplit('.').next()? {
        "html" => {
            let html = std::str::from_utf8(data).ok()?.replace(
                "</head>",
                if testing() {
                    "<script src=\"/native.js\" data-test=\"1\"></script></head>"
                } else {
                    "<script src=\"/native.js\"></script></head>"
                },
            );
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
            w!("https://onebanana.invalid/*"),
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
   match local{
      "client/account"|"client/sweep"=>response("web/index.html"),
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
                if msg.len() <= 262144 {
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
        controller,
        view,
    };
    x.resize();
    x.controller.SetIsVisible(true)?;
    x.view.Navigate(PCWSTR(wide(&url).as_ptr()))?;
    Ok(x)
}
impl View {
    unsafe fn resize(&self) {
        let mut r = std::mem::zeroed();
        GetClientRect(self.host, &mut r);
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
    let list = VIEWS.take();
    for x in list {
        let _ = x.controller.Close();
    }
    CoUninitialize();
}
pub fn post(overlay: bool, msg: Value) {
    let view = VIEWS.with_borrow(|v| v.get(usize::from(overlay)).map(|x| x.view.clone()));
    if let Some(v) = view {
        unsafe {
            let _ = v.PostWebMessageAsJson(PCWSTR(wide(&msg.to_string()).as_ptr()));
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
                Some("scan") => "scan.png",
                Some("settings") => "settings.png",
                _ => return,
            };
            let path = std::path::PathBuf::from(folder).join(file);
            if let Some(view) = VIEWS.with_borrow(|v| v.first().map(|x| x.view.clone())) {
                if let Err(e) = preview(view, &path) {
                    eprintln!("preview {e}")
                }
            }
        }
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
    assert!(response("index.html").is_some());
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
