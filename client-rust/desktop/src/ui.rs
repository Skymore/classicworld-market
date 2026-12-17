//! Win32 desktop. Only the UI thread accesses HWNDs. Work and backpressure
//! are bounded; stop/close use a cancellation flag and release pending work at shutdown.
use crate::{wide, Result};
use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    io,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{sync_channel, Receiver},
        Arc,
    },
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::Dialogs::*, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
thread_local! {
    static RELEASES:RefCell<Option<Receiver<()>>>=const{RefCell::new(None)};
    static RETRY_UPDATE:Cell<Option<std::time::Instant>>=const{Cell::new(None)};
    static UPDATES: RefCell<crate::update::Checker> = RefCell::new(Default::default());
    static CLOSING: Cell<bool> = const{Cell::new(false)};
}
pub fn update_status() -> (&'static str, Option<String>) {
    UPDATES.with_borrow(|u| {
        let (state, tag) = u.status();
        (state, tag.map(str::to_owned))
    })
}
fn update_busy() -> bool {
    job().is_some()
        || crate::diagnostics::active()
        || EDITING.get()
        || MONITORING.get()
        || CLOSING.get()
}
pub fn check_updates(h: HWND) {
    if !MONITORING.get() && !CLOSING.get() && !crate::web::testing() {
        UPDATES.with_borrow_mut(|u| u.check());
        crate::desktop::progress(h, false, "");
    }
}
unsafe fn poll_updates(h: HWND) {
    if !CLOSING.get() && !MONITORING.get() && !crate::web::testing() {
        let now = std::time::Instant::now();
        let pushed = RELEASES.with_borrow(|rx| rx.as_ref().is_some_and(|r| r.try_recv().is_ok()));
        if pushed || RETRY_UPDATE.get().is_some_and(|due| now >= due) {
            RETRY_UPDATE.set(None);
            check_updates(h);
        }
    }
    let busy = update_busy() || IsWindowEnabled(h) == 0;
    let (changed, install) = UPDATES.with_borrow_mut(|u| (u.poll(), u.take_idle(busy)));
    if let Some(c) = install {
        launch(h, 6, None, None, None, Some(c));
    }
    if changed {
        RETRY_UPDATE.set(
            (update_status().0 == "retry_later")
                .then(|| std::time::Instant::now() + std::time::Duration::from_secs(300)),
        );
        crate::desktop::progress(h, false, "");
    }
}
// The old scanner hands off only after a manual install request and
// a saved closed-shop boundary. Merely checking for a release cannot stop it.
static UPDATE_AT_BOUNDARY: AtomicBool = AtomicBool::new(false);
pub fn scan_update_pending() -> bool {
    UPDATE_AT_BOUNDARY.load(Ordering::Acquire)
}
fn requested_boundary(id: Option<usize>, status: &str) -> bool {
    id == Some(14) && status == "queued"
}
#[test]
fn only_explicitly_queued_ordinary_scan_can_handoff() {
    for status in ["checking", "ready_to_update", "retry_later", "checked"] {
        assert!(!requested_boundary(Some(14), status));
    }
    for id in [None, Some(20), Some(18), Some(3)] {
        assert!(!requested_boundary(id, "queued"));
    }
    assert!(requested_boundary(Some(14), "queued"));
}
struct Job {
    id: usize,
    control: std::sync::mpsc::SyncSender<&'static str>,
    rx: Receiver<(bool, String)>,
    stop: Arc<AtomicBool>,
}
thread_local! {static JOB:RefCell<Option<Job>>=const{RefCell::new(None)};}
thread_local! {
 static HUD:Cell<HWND>=const{Cell::new(null_mut())};
 static CARD_HEIGHT:Cell<Option<f64>>=const{Cell::new(None)};
}
pub fn card_height(css: f64) {
    CARD_HEIGHT.set(Some(css));
}
unsafe fn work_area(screen: HMONITOR) -> RECT {
    let mut monitor: MONITORINFO = std::mem::zeroed();
    monitor.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(screen, &mut monitor) != 0 {
        monitor.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        }
    }
}
fn bound_window(work: RECT, window: RECT) -> RECT {
    let w = (window.right - window.left).min(work.right - work.left);
    let h = (window.bottom - window.top).min(work.bottom - work.top);
    let left = window.left.clamp(work.left, work.right - w);
    let top = window.top.clamp(work.top, work.bottom - h);
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}
pub unsafe fn place(h: HWND, window: RECT) {
    let work = work_area(MonitorFromRect(&window, MONITOR_DEFAULTTONEAREST));
    let r = bound_window(work, window);
    SetWindowPos(
        h,
        null_mut(),
        r.left,
        r.top,
        r.right - r.left,
        r.bottom - r.top,
        SWP_NOACTIVATE | SWP_NOZORDER,
    );
}
#[test]
fn taskbar_and_secondary_screen() {
    let work = RECT {
        left: -1366,
        top: 0,
        right: 0,
        bottom: 720,
    };
    let r = bound_window(
        work,
        RECT {
            left: -1200,
            top: 20,
            right: -100,
            bottom: 945,
        },
    );
    assert_eq!((r.left, r.top, r.right, r.bottom), (-1200, 0, -100, 720));
    let r = bound_window(
        work,
        RECT {
            left: -800,
            top: -23,
            right: 80,
            bottom: 687,
        },
    );
    assert_eq!((r.left, r.top, r.right, r.bottom), (-880, 0, 0, 710));
}
unsafe fn overlay(h: HWND, id: usize) {
    if id == 11 {
        let visible = !crate::settings::current().overlay.enabled;
        if crate::desktop::save(h, serde_json::json!({"overlay":{"enabled":visible}})).is_err() {
            set(h, STATUS, "无法保存悬浮窗开关");
        }
    } else {
        let sent = control(if id == 12 { "toggle" } else { "end" });
        if !sent {
            set(h, STATUS, "请先启动实时采集。")
        }
    }
}
const TITLE: i32 = 101;
const OUTPUT: i32 = 102;
const STATUS: i32 = 103;
const ACTIONS: [&str; 10] = [
    "实时采集",
    "录像与历史",
    "画面识别",
    "导入截图",
    "上传市场记录",
    "检查更新",
    "停止",
    "上传刷图与名单",
    "本房跑店",
    "跑店并换线",
];
pub unsafe fn choose(h: HWND, filter: &str) -> Option<PathBuf> {
    let mut path = vec![0u16; 32768];
    let mut dlg: OPENFILENAMEW = std::mem::zeroed();
    let spec = wide(filter);
    dlg.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    dlg.hwndOwner = h;
    dlg.lpstrFilter = spec.as_ptr();
    dlg.lpstrFile = path.as_mut_ptr();
    dlg.nMaxFile = path.len() as u32;
    dlg.Flags = OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY;
    if GetOpenFileNameW(&mut dlg) == 0 {
        return None;
    }
    Some(OsString::from_wide(&path[..path.iter().position(|x| *x == 0)?]).into())
}
unsafe fn set(_: HWND, id: i32, msg: &str) {
    if id == STATUS || id == OUTPUT {
        crate::desktop::notice(msg)
    }
}
pub fn stopping() -> bool {
    JOB.with_borrow(|s| s.as_ref().is_some_and(|j| j.stop.load(Ordering::Acquire)))
}
pub fn job() -> Option<usize> {
    JOB.with_borrow(|v| v.as_ref().map(|j| j.id))
}
pub fn panel() -> HWND {
    HUD.get()
}
pub fn control(msg: &'static str) -> bool {
    crate::collector::control(msg)
        || JOB.with_borrow(|v| {
            v.as_ref()
                .is_some_and(|j| j.id == 18 && j.control.try_send(msg).is_ok())
        })
}
fn work(
    id: usize,
    path: Option<PathBuf>,
    member: Option<PathBuf>,
    bridge: Option<crate::bridge::Config>,
    selected: Option<(crate::sweep::Target, Arc<crate::route::Feed>)>,
    control: Receiver<&'static str>,
    send: impl FnMut(String) -> bool,
) -> Result<String> {
    if matches!(id, 1 | 3 | 5 | 9 | 10 | 14 | 18 | 20) {
        crate::desktop::refresh_pending()
    }
    match id {
        2 | 16 => {
            let file = path.ok_or("缺少录像或摘要")?;
            let (stats, history) = if file.extension().is_some_and(|e| e == "json") {
                crate::history::load(&file)?
            } else {
                let mut stats = crate::business::Stats::totals();
                crate::replay::run_with_progress(&file, &mut stats, send)?;
                (stats, String::new())
            };
            if id == 16 {
                return crate::prices::Book::refresh(&stats, &member.ok_or("缺少采集身份")?);
            }
            Ok(format!(
                "{history}{}\r\n{}\r\n\r\n分场统计\r\n{}\r\n\r\n物品明细    编号 × 数量\r\n{}\r\n\r\n消耗明细\r\n{}",
                stats.summary(),crate::prices::Book::load().summary(&stats),stats.runs.iter().map(|r|r.summary()).collect::<Vec<_>>().join("\r\n"),
                stats
                    .loot
                    .iter()
                    .map(|(a, b)| format!("{a} × {b}"))
                    .collect::<Vec<_>>()
                    .join("     "),
                stats
                    .consumption
                    .iter()
                    .map(|(a, b)| format!("{a} × {b}"))
                    .collect::<Vec<_>>()
                    .join("     ")
            ))
        }
        3 => crate::scanner::watch(send),
        4 => crate::scanner::png(&path.ok_or("缺少截图")?),
        5 => crate::sync::upload(
            &crate::home()?.join("pending"),
            &path.ok_or("缺少身份文件")?,
            send,
        ),
        8 => crate::sync::upload(
            &crate::home()?.join("statistics"),
            &path.ok_or("缺少身份文件")?,
            send,
        ),
        17 => crate::identity::register(),
        19 => {
            let db = path.ok_or("未选择历史数据")?;
            let mut progress = send;
            let report = crate::repair::process(&db, true, &mut progress)?;
            let Some(folder) = db
                .parent()
                .filter(|p| p.ends_with("grind"))
                .and_then(|p| p.parent())
                .filter(|p| p.ends_with("captures"))
            else {
                return Ok(report);
            };
            if !progress("正在核对同目录的市场记录".into()) {
                return Ok(report);
            }
            let market = crate::business::market::migrate(
                folder,
                &crate::home()?.join("market-history"),
                progress,
            )
            .unwrap_or_else(|_| "市场记录未完成，已保留刷图修复结果".into());
            Ok(format!("{report}\r\n{market}"))
        }
        18 => crate::live::relay(bridge.ok_or("缺少配置")?, control, send),
        14 => {
            let (target, feed) = selected.ok_or("无法连接选中的游戏窗口")?;
            crate::sweep::tour(send, None, Some(target), feed)
        }
        20 => {
            let t = crate::buyer::current()
                .filter(|t| t.valid())
                .ok_or("本机授权失效")?;
            let out = match selected {
                Some((target, feed)) => {
                    crate::sweep::tour(send, Some(t.clone()), Some(target), feed)
                }
                None => Err("请打开唯一的游戏窗口再启动扫货".into()),
            };
            t.stop();
            out
        }
        9 | 10 => crate::sweep::run(id == 10, send),

        _ => Err("未知操作".into()),
    }
}
thread_local! {
 static EDITING:Cell<bool>=const{Cell::new(false)};
 static MONITORING:Cell<bool>=const{Cell::new(false)};
}
pub fn settings_warning() {
    unsafe {
        MessageBoxW(
            null_mut(),
            wide("设置无效，已使用默认值。请在设置中检查并重新保存。").as_ptr(),
            wide("OneBanana").as_ptr(),
            MB_ICONWARNING,
        );
    }
}
fn bind_keys(
    keys: &crate::settings::Hotkeys,
    mut register: impl FnMut(i32, u32, u32) -> bool,
) -> serde_json::Value {
    let mut errors = serde_json::json!({});
    for (index, (name, key)) in [
        ("overlay", &keys.overlay),
        ("pause", &keys.pause),
        ("end", &keys.end),
    ]
    .into_iter()
    .enumerate()
    {
        match crate::settings::binding(key) {
            Err(_) => errors[name] = "invalid".into(),
            Ok(Some((mods, vk))) if !register(index as i32 + 11, mods | MOD_NOREPEAT, vk) => {
                errors[name] = "taken".into()
            }
            _ => {}
        }
    }
    errors
}
pub unsafe fn apply_keys(h: HWND) {
    for i in 11..=13 {
        UnregisterHotKey(h, i);
    }
    crate::desktop::hotkey_errors(bind_keys(
        &crate::settings::current().hotkeys,
        |id, mods, vk| RegisterHotKey(h, id, mods, vk) != 0,
    ));
}
fn overlay_size(o: &crate::settings::Overlay) -> (f64, f64) {
    let (mut w, mut h) = match o.layout.as_str() {
        "slim" => (296., 230.),
        "rail" => (140., 550.),
        "compact" => (730., 185.),
        "big" => (290., 380.),
        "detailed" => (360., 785.),
        _ => (330., 640.),
    };
    if o.fields.iter().any(|f| f == "dps") {
        if o.layout == "compact" {
            w += 110.;
        } else {
            h += 30.;
        }
    }
    if o.fields.iter().any(|f| f == "party") {
        h += if o.layout == "rail" { 270. } else { 230. };
    }
    let scale = o.scale.clamp(0.6, 2.);
    ((w * scale).trunc(), (h * scale).trunc())
}
#[test]
fn legacy_overlay_layout_and_hotkey_errors() {
    use crate::settings::{Hotkeys, Overlay};
    let mut o = Overlay::default();
    assert_eq!(overlay_size(&o), (296., 230.));
    o.fields.extend(["party".to_owned(), "dps".to_owned()]);
    for (layout, w, h) in [
        ("rail", 140., 850.),
        ("big", 290., 640.),
        ("standard", 330., 900.),
        ("detailed", 360., 1045.),
        ("compact", 840., 415.),
        ("slim", 296., 490.),
    ] {
        o.layout = layout.into();
        assert_eq!(overlay_size(&o), (w, h));
    }
    o.scale = 1.25;
    assert_eq!(overlay_size(&o), (370., 612.));
    let keys = Hotkeys {
        overlay: "bad".into(),
        pause: "".into(),
        ..Default::default()
    };
    let errors = bind_keys(&keys, |id, mods, key| {
        assert_eq!((id, mods, key), (13, MOD_NOREPEAT | 3, 69));
        false
    });
    assert_eq!(
        errors,
        serde_json::json!({"overlay":"invalid","end":"taken"})
    );
}
pub unsafe fn apply_overlay(h: HWND) {
    let s = crate::settings::current();
    let o = &s.overlay;
    let panel = HUD.with(Cell::get);
    let style = WS_EX_NOACTIVATE
        | WS_EX_TOPMOST
        | WS_EX_LAYERED
        | if o.stream {
            WS_EX_APPWINDOW
        } else {
            WS_EX_TOOLWINDOW
        }
        | if o.mouse_through {
            WS_EX_TRANSPARENT
        } else {
            0
        };
    let was = GetWindowLongW(panel, GWL_EXSTYLE) as u32;
    if (was ^ style) & (WS_EX_APPWINDOW | WS_EX_TOOLWINDOW) != 0 {
        ShowWindow(panel, SW_HIDE);
    }
    SetWindowLongW(panel, GWL_EXSTYLE, style as i32);
    let dpi = GetDpiForWindow(panel) as f64 / 96.;
    let scale = |v: f64| (v * dpi).round() as i32;
    let (w, height) = overlay_size(o);
    let start = || {
        (
            (GetSystemMetrics(SM_CXSCREEN) - scale(w + 24.)).max(0),
            scale(96.),
        )
    };
    let (mut x, mut y) = o.x.zip(o.y).unwrap_or_else(start);
    let sx = GetSystemMetrics(SM_XVIRTUALSCREEN);
    let sy = GetSystemMetrics(SM_YVIRTUALSCREEN);
    if x < sx || x > sx + GetSystemMetrics(SM_CXVIRTUALSCREEN) - 75 {
        x = start().0
    }
    if y < sy || y > sy + GetSystemMetrics(SM_CYVIRTUALSCREEN) - 45 {
        y = start().1
    }
    SetWindowPos(
        panel,
        HWND_TOPMOST,
        x,
        y,
        scale(w),
        CARD_HEIGHT
            .get()
            .map_or_else(|| scale(height), |css| (css * dpi).ceil() as i32),
        SWP_NOACTIVATE | SWP_FRAMECHANGED,
    );
    crate::web::resize(panel);
    SetLayeredWindowAttributes(panel, 0, (o.opacity * 255.).round() as u8, LWA_ALPHA);
    let hide = o.hide_in_capture && !o.stream;
    if SetWindowDisplayAffinity(
        panel,
        if hide {
            WDA_EXCLUDEFROMCAPTURE
        } else {
            WDA_NONE
        },
    ) == 0
        && hide
    {
        ShowWindow(panel, SW_HIDE);
        set(h, STATUS, "系统不支持录屏隐藏，已隐藏悬浮窗。");
        return;
    }
    ShowWindow(
        panel,
        if s.enabled && o.enabled {
            SW_SHOWNOACTIVATE
        } else {
            SW_HIDE
        },
    );
}
// Only the updated child can retire itself. Disable the idle watchdog
// before dispatching a command (including dialogs), during edits and jobs.
use std::sync::atomic::AtomicU64;
static TICK: AtomicU64 = AtomicU64::new(0);
fn stale(last: u64, now: u64) -> bool {
    last != 0 && now.saturating_sub(last) >= 120
}
fn clock() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs()
        + 1
}
fn guard_trial() {
    std::thread::spawn(|| loop {
        std::thread::sleep(std::time::Duration::from_secs(5));
        let last = TICK.load(Ordering::Acquire);
        if stale(last, clock())
            && TICK
                .compare_exchange(last, 0, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            std::process::exit(18)
        }
    });
}
#[test]
fn watchdog_is_idle_only() {
    assert!(!stale(0, 10000));
    assert!(!stale(1, 120));
    assert!(stale(1, 121));
    assert!(!stale(200, 100))
}
pub unsafe fn action(h: HWND, id: usize) {
    TICK.store(0, Ordering::Release);
    if (11..=13).contains(&id) {
        overlay(h, id);
        return;
    }
    if !matches!(id, 14 | 16 | 17 | 18 | 19 | 20) && !(1..=ACTIONS.len()).contains(&id) {
        return;
    }
    if id == 1 {
        if !crate::web::testing() && job().is_none() {
            crate::collector::tick();
        }
        return;
    }
    if id == 6 {
        if crate::web::testing() {
            return;
        }
        let busy = update_busy() || IsWindowEnabled(h) == 0;
        if let Some(c) = UPDATES.with_borrow_mut(|u| u.request(busy)) {
            launch(h, 6, None, None, None, Some(c));
        } else {
            UPDATE_AT_BOUNDARY.store(
                requested_boundary(job(), update_status().0),
                Ordering::Release,
            );
        }
        crate::desktop::progress(h, false, "");
        return;
    }
    if id == 7 {
        crate::scan_guard::cancel();
        if job() == Some(20) {
            crate::buyer::cancel()
        }
        if JOB.with_borrow(|j| j.as_ref().is_some_and(|v| v.id == 18)) {
            set(h, STATUS, "停止接入，等待已建立的游戏连接自然关闭…")
        }
        JOB.with_borrow(|active| {
            if let Some(j) = active {
                j.stop.store(true, Ordering::Relaxed)
            }
        });
        return;
    }
    if crate::diagnostics::active() {
        set(h, STATUS, "请先结束远程诊断");
        return;
    }
    if JOB.with_borrow(|v| v.is_some()) {
        set(h, STATUS, "当前任务还在运行，请先停止或等待完成。");
        return;
    }
    let confirm = |msg: &str| {
        MessageBoxW(
            h,
            wide(msg).as_ptr(),
            wide("确认连接").as_ptr(),
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        ) == IDYES
    };
    if id==17 && !confirm("将向 mxd.ruit.me 注册匿名采集身份，使用当前 Windows 用户加密保存。已有身份不会被覆盖。如果已有旧版 member.json，可直接用它上传，无需注册。是否继续？"){return}
    let bridge = if id == 18 {
        let Some(cfg) = choose(h, "本机回环配置\0*.json\0") else {
            return;
        };
        let read = || -> Result<crate::bridge::Config> {
            serde_json::from_value::<crate::bridge::Config>(crate::sync::read(&cfg)?)?.checked()
        };
        let conf = match read() {
            Ok(c) => c,
            Err(_) => {
                set(h, STATUS, "请选择本机回环配置 JSON，格式见包内说明。");
                return;
            }
        };
        if !confirm(&format!("将监听 {} 并把游戏连接原样转发到本机代理 {}。仅选择信任的本机代理，须已有软件将游戏指向监听端口。不会改变系统设置。停止后等待已有连接自然关闭。启动吗？",conf.endpoints(),conf.targets())){return}
        Some(conf)
    } else {
        None
    };
    let member = if id == 16 {
        if !confirm("请先选择 member.json，再选择录像或摘要。将按物品、地图和怪物编号向 mxd.ruit.me 查询名称和价格，更新本机缓存。不会上传录像、数量或战斗明细。是否继续？"){return}
        let Some(p) = choose(h, "采集器身份文件\0member.json\0") else {
            return;
        };
        Some(p)
    } else {
        None
    };
    let path = match id {
        19 => {
            if MessageBoxW(h,wide("只读核对旧客户端的刷图历史、录像、价格和同一采集目录的市场记录。在本机另存修复结果，不上传或修改原库。继续吗？").as_ptr(),wide("修复本地历史").as_ptr(),MB_YESNO|MB_DEFBUTTON2|MB_ICONQUESTION)!=IDYES{return}
            choose(h, "客户端历史\0history.sqlite\0")
        }
        8 => {
            if MessageBoxW(h,wide("将发送本机统计队列的匿名刷图汇总，以及包含频道、房间和角色编号的完整房间名单。缺价的物品将按零计入估值。不会发送录像或战斗明细。").as_ptr(),wide("确认上传到官网").as_ptr(),MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2)!=IDYES{return}
            choose(h, "采集器身份文件\0member.json\0")
        }
        2 | 16 => choose(h, "录像与摘要\0*.jsonl;*.jsonl.gz;*.gz;*.json\0"),
        4 => choose(h, "PNG 截图\0*.png\0"),
        5 => {
            if MessageBoxW(h,wide("选择本机 member.json 后，将把本客户端队列中的市场记录发送至 mxd.ruit.me。不会上传录像或截图。").as_ptr(),wide("确认上传").as_ptr(),MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2)!=IDYES{return}
            choose(h, "采集器身份文件\0member.json\0")
        }
        _ => None,
    };
    if matches!(id, 2 | 4 | 5 | 8 | 16 | 19) && path.is_none() {
        return;
    }
    if matches!(id, 9 | 10 | 14 | 20)
        && RegisterHotKey(h, 15, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_F11.into()) == 0
    {
        set(h, STATUS, "停止热键 Ctrl+Alt+F11 被占用，未启动跑店。");
        return;
    }
    set(
        h,
        TITLE,
        match id {
            14 => "跨房扫描",
            20 => "云端扫货",
            16 => "查询物价",
            17 => "采集身份",
            18 => "回环兼容",
            19 => "修复历史",
            _ => ACTIONS[id - 1],
        },
    );
    if matches!(id, 9 | 10 | 14 | 20) {
        let ok = RegisterHotKey(h, 24, MOD_NOREPEAT, VK_F9.into());
        if id == 20 && ok == 0 {
            UnregisterHotKey(h, 15);
            set(h, STATUS, "F9 被占用，未启动扫货");
            return;
        }
    }
    launch(h, id, path, member, bridge, None);
}
unsafe fn launch(
    h: HWND,
    id: usize,
    path: Option<PathBuf>,
    member: Option<PathBuf>,
    bridge: Option<crate::bridge::Config>,
    candidate: Option<crate::update::Candidate>,
) {
    set(h, OUTPUT, "正在读取…");
    set(h, STATUS, "运行中");
    // Relay, screen capture, and updater handoff exclusively own their source.
    if matches!(id, 3 | 6 | 18) {
        crate::collector::stop(id == 6);
    }
    if id != 6 {
        crate::desktop::begin(id);
    }
    let (tx, rx) = sync_channel(4);
    let (sender, control) = sync_channel(8);
    let stop = Arc::new(AtomicBool::new(false));
    let selected = if matches!(id, 14 | 20) {
        if id == 20 {
            crate::desktop::games();
        }
        crate::desktop::selected_window(id == 20).and_then(|hwnd| {
            let target = crate::sweep::Target::activate(hwnd, stop.clone());
            crate::collector::route(target.pid()).map(|feed| {
                if id == 14 {
                    crate::scan_guard::begin(hwnd, target.pid(), stop.clone());
                }
                (target, feed)
            })
        })
    } else {
        None
    };
    JOB.with_borrow_mut(|j| {
        *j = Some(Job {
            id,
            control: sender,
            rx,
            stop: stop.clone(),
        })
    });
    std::thread::spawn(move || {
        let send = |text: String| {
            if stop.load(Ordering::Relaxed) && text != crate::update::SUPERVISING {
                if id == 18 && text.starts_with(crate::live::FORWARD_ONLY) {
                    let _ = tx.try_send((false, text));
                }
                return false;
            }
            if text == crate::update::SUPERVISING {
                return tx.send((false, text)).is_ok();
            }
            let _ = tx.try_send((false, text));
            true
        };
        let result = match candidate {
            Some(c) => crate::home()
                .and_then(|home| crate::update::upgrade(&home.join("updates"), c, send)),
            None => work(id, path, member, bridge, selected, control, send),
        };
        let _ = tx.send((
            true,
            match result {
                Ok(s) => s,
                Err(e) => format!("未完成    {e}"),
            },
        ));
    });
}
// Packet counters, decoder state, raw OCR and updater handoff messages are
// telemetry. Keep the live state refresh, but never log each sample as an event.
fn activity(id: usize, done: bool, text: &str) -> Option<&str> {
    if cfg!(feature = "internal-tools") {
        return Some(text);
    }
    match id {
        1 | 3 | 18 if done && text.starts_with("未完成") => {
            Some("采集未完成，请检查管理员权限和游戏连接")
        }
        1 | 3 | 18 if done => Some("采集已结束"),
        1 | 3 | 18 if text.starts_with(crate::live::FORWARD_ONLY) => {
            Some("采集已停止，正在等待现有连接结束")
        }
        1 | 18 if text.contains("恢复文件写入失败") => {
            Some("无法保存恢复记录，请检查磁盘空间")
        }
        1 | 18 if text.contains("本机录像已停止") => Some("本机录像已停止，请检查磁盘空间"),
        1 | 18 if text.contains("尚未解出游戏握手") => {
            Some("等待游戏连接，请在采集开启后重新连接游戏")
        }
        1 | 3 | 18 => None,
        9 | 10 | 14 | 20 if !done => None,
        6 if done => Some("更新未能完成，已保留当前版本"),
        6 => None,
        _ => Some(text),
    }
}
#[cfg(all(test, not(feature = "internal-tools")))]
#[test]
fn public_activity_excludes_samples_and_terminal_summaries() {
    for id in [1, 3, 18] {
        assert_eq!(
            activity(id, false, "系统补充源 已连接 上行 18806 解码中断 12"),
            None
        );
        assert_eq!(activity(id, true, "系统补充源 已连接"), Some("采集已结束"));
    }
    assert_eq!(activity(14, false, "正在扫描"), None);
    assert_eq!(activity(14, true, "扫描已结束"), Some("扫描已结束"));
}
unsafe fn refresh(h: HWND) {
    let msg = JOB.with_borrow_mut(|v| {
        let j = v.as_ref()?;
        let row = match j.rx.try_recv() {
            Ok(row) => row,
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(_) => (true, "工作线程已退出".into()),
        };
        let id = j.id;
        let worker_failed = row.0 && row.1 == "工作线程已退出" && !j.stop.load(Ordering::Acquire);
        let row = if row.0 && matches!(id, 9 | 10 | 14 | 20) {
            (
                true,
                crate::desktop::scan_finished(&row.1, j.stop.load(Ordering::Acquire)).to_owned(),
            )
        } else {
            row
        };
        if row.0 {
            if j.id == 14 {
                if UPDATE_AT_BOUNDARY.swap(false, Ordering::AcqRel) {
                    crate::scan_guard::cancel();
                } else {
                    crate::scan_guard::finished(worker_failed);
                }
            }
            if matches!(j.id, 9 | 10 | 14 | 20) {
                UnregisterHotKey(h, 15);
                UnregisterHotKey(h, 24);
            }
            *v = None
        }
        Some((id, row))
    });
    if let Some((id, (done, msg))) = msg {
        set(h, STATUS, if done { "已结束" } else { "运行中" });
        if !done && msg == crate::update::SUPERVISING {
            MONITORING.with(|v| v.set(true));
            crate::cloud::standby(true);
            crate::watch::close();
            for id in 11..=13 {
                UnregisterHotKey(h, id);
            }
            ShowWindow(h, SW_HIDE);
            HUD.with(|v| {
                ShowWindow(v.get(), SW_HIDE);
            });
            return;
        }
        if done && msg == crate::update::SWITCHED {
            DestroyWindow(h);
            return;
        }
        if done && MONITORING.with(|v| v.replace(false)) {
            KillTimer(h, 3);
            let _ = crate::settings::init();
            crate::cloud::standby(false);

            ShowWindow(h, SW_RESTORE);
            apply_keys(h);
            apply_overlay(h);
        }
        if id == 6 && done {
            UPDATES.with_borrow_mut(|u| u.failed());
        }
        if matches!(id, 9 | 10 | 14 | 20) {
            crate::desktop::scan_status(if done { "" } else { &msg });
        }
        if let Some(text) = activity(id, done, &msg) {
            set(h, OUTPUT, text);
        }
        crate::desktop::progress(h, done && id != 6, &msg);
    }
}
unsafe extern "system" fn handler(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        crate::web::MESSAGE => {
            crate::web::receive(h);
            0
        }
        WM_SIZE => {
            crate::web::resize(h);
            0
        }
        WM_DPICHANGED if l != 0 => {
            place(h, *(l as *const RECT));
            crate::web::resize(h);
            0
        }
        WM_DISPLAYCHANGE if IsIconic(h) == 0 && IsZoomed(h) == 0 => {
            let mut r = std::mem::zeroed();
            if GetWindowRect(h, &mut r) != 0 {
                place(h, r);
            }
            0
        }
        WM_TIMER if w == 6 => {
            DestroyWindow(h);
            0
        }
        WM_HOTKEY if w == 25 => {
            crate::diagnostics::stop(h);
            crate::desktop::progress(h, false, "");
            0
        }
        WM_HOTKEY if w == 15 || w == 24 => {
            action(h, 7);
            0
        }
        WM_HOTKEY if (11..=13).contains(&w) => {
            overlay(h, w);
            0
        }
        #[cfg(feature = "internal-tools")]
        WM_COMMAND if w >> 16 == 0 => {
            action(h, w & 65535);
            0
        }
        WM_TIMER if w == 4 => {
            KillTimer(h, 4);
            EnableWindow(h, 1);
            apply_keys(h);
            apply_overlay(h);
            0
        }
        WM_TIMER if w == 5 => {
            if !crate::web::mounted() {
                return 0;
            }
            KillTimer(h, 5);
            SetTimer(h, 4, 2600, None);
            println!("READY v{}", env!("CARGO_PKG_VERSION"));
            0
        }
        WM_TIMER if w == 3 => {
            if JOB.with_borrow(|v| v.is_none()) {
                DestroyWindow(h);
            }
            0
        }
        WM_TIMER if w == 8 => {
            KillTimer(h, 8);
            if !crate::web::testing() && !CLOSING.get() {
                RELEASES.with_borrow_mut(|v| *v = Some(crate::update::subscribe()));
                UPDATES.with_borrow_mut(|u| u.check());
                crate::desktop::progress(h, false, "");
            }
            0
        }
        WM_TIMER if w == 2 => {
            check_updates(h);
            0
        }
        WM_TIMER => {
            crate::services::drain(h);
            crate::cloud::drain(h);
            if crate::grind_cloud::apply_pending() {
                apply_overlay(h);
            }
            crate::watch::drain();
            if crate::diagnostics::tick(h) {
                crate::desktop::progress(h, false, "")
            }
            refresh(h);
            if !crate::web::testing()
                && !MONITORING.get()
                && !CLOSING.get()
                && IsWindowEnabled(h) != 0
                && !matches!(job(), Some(3 | 6 | 18))
                && crate::collector::tick()
            {
                crate::desktop::refresh_windows();
                crate::desktop::progress(h, false, "");
            }
            if !crate::web::testing() && !CLOSING.get() && !MONITORING.get() {
                if let Some((hwnd, pid)) = crate::scan_guard::tick() {
                    crate::desktop::resume_interrupted(h, hwnd, pid);
                }
            }
            poll_updates(h);
            let idle = IsWindowEnabled(h) != 0
                && !EDITING.with(Cell::get)
                && JOB.with_borrow(|j| j.is_none());
            TICK.store(if idle { clock() } else { 0 }, Ordering::Release);
            0
        }
        WM_CLOSE if MONITORING.with(Cell::get) => 0,
        WM_CLOSE if JOB.with_borrow(|v| v.is_some()) => {
            CLOSING.set(true);
            action(h, 7);
            set(h, STATUS, "正在停止并保存，请稍候…");
            SetTimer(h, 3, 200, None);
            0
        }
        WM_DESTROY => {
            crate::scan_guard::cancel();
            crate::collector::stop(false);
            crate::diagnostics::stop(h);
            crate::web::close();
            TICK.store(0, Ordering::Release);
            UnregisterHotKey(h, 15);
            UnregisterHotKey(h, 24);
            for id in 11..=13 {
                UnregisterHotKey(h, id);
            }
            HUD.with(|v| {
                let hwnd = v.replace(null_mut());
                if !hwnd.is_null() {
                    DestroyWindow(hwnd);
                }
            });
            JOB.with_borrow_mut(|j| {
                if let Some(job) = j.take() {
                    job.stop.store(true, Ordering::Relaxed)
                }
            });
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(h, msg, w, l),
    }
}
pub fn run(test: bool) -> Result<()> {
    // SAFETY: the HWNDs and WebView controllers stay on the same UI thread.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let scale = |px: i32| MulDivLocal::scale(px);
        let instance = GetModuleHandleW(null());
        let cls = wide("OneBananaPreview");
        let ico = include_bytes!("../../../assets/app-icon.ico");
        let icon = (0..u16::from_le_bytes([ico[4], ico[5]]) as usize)
            .find_map(|i| {
                let dir = ico.get(6 + i * 16..22 + i * 16)?;
                if dir[0] != 32 {
                    return None;
                }
                let size = u32::from_le_bytes(dir[8..12].try_into().ok()?);
                let pos = u32::from_le_bytes(dir[12..16].try_into().ok()?) as usize;
                let bytes = ico.get(pos..pos + size as usize)?;
                Some(CreateIconFromResourceEx(
                    bytes.as_ptr(),
                    size,
                    1,
                    0x30000,
                    32,
                    32,
                    LR_DEFAULTCOLOR,
                ))
            })
            .unwrap_or_default();
        let wc = WNDCLASSW {
            hIcon: icon,
            lpfnWndProc: Some(handler),
            hInstance: instance,
            lpszClassName: cls.as_ptr(),
            hbrBackground: GetStockObject(WHITE_BRUSH) as _,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let work = work_area(MonitorFromPoint(
            POINT { x: 0, y: 0 },
            MONITOR_DEFAULTTOPRIMARY,
        ));
        let (mut width, mut height) = (scale(880), scale(740));
        if !test {
            width = width.min(work.right - work.left);
            height = height.min(work.bottom - work.top);
        } else if cfg!(debug_assertions) && std::env::var("CW_TEST_SMALL").as_deref() == Ok("1") {
            (width, height) = (scale(736), scale(520));
        }
        let win = CreateWindowExW(
            0,
            cls.as_ptr(),
            wide("OneBanana").as_ptr(),
            WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_CLIPCHILDREN,
            work.left + ((work.right - work.left - width) / 2).max(0),
            work.top + ((work.bottom - work.top - height) / 2).max(0),
            width,
            height,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if win.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let overlay_cls = wide("OneBananaOverlayPanel");
        let overlay_wc = WNDCLASSW {
            lpfnWndProc: Some(crate::overlay_input::handler),
            lpszClassName: overlay_cls.as_ptr(),
            ..wc
        };
        if RegisterClassW(&overlay_wc) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let panel = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            overlay_cls.as_ptr(),
            wide("OneBanana   ·   等待统计").as_ptr(),
            WS_POPUP | WS_CLIPCHILDREN,
            scale(18),
            scale(36),
            scale(590),
            scale(195),
            win,
            null_mut(),
            instance,
            null(),
        );
        if panel.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        SetLayeredWindowAttributes(panel, 0, 222, LWA_ALPHA);

        HUD.with(|v| v.set(panel));
        if let Err(e) = crate::web::start(win, panel, test) {
            if !test && !std::env::args_os().any(|a| a == "--trial") {
                MessageBoxW(
                    win,
                    wide(&format!(
                        "界面启动失败。请确认已安装受支持的 Microsoft Edge WebView2 运行时。\n{e}"
                    ))
                    .as_ptr(),
                    wide("OneBanana").as_ptr(),
                    MB_ICONERROR,
                );
            }
            return Err(e);
        }
        if std::env::args_os().nth(1).is_some_and(|a| a == "--trial") {
            guard_trial();
            EnableWindow(win, 0);
            SetTimer(win, 5, 300, None);
        } else if !test {
            apply_keys(win);
            apply_overlay(win);
        }
        SetTimer(win, 1, 150, None);
        if !test {
            crate::desktop::started();
            crate::sync::start();
            crate::rebuild::start();
            SetTimer(win, 8, 5000, None);
            SetTimer(win, 2, 3600000, None);
        }
        if test {
            SetTimer(
                win,
                6,
                if crate::web::public_probe() {
                    45000
                } else {
                    15000
                },
                None,
            );
        } else {
            ShowWindow(win, SW_SHOW);
        }
        let mut msg: MSG = std::mem::zeroed();
        loop {
            match GetMessageW(&mut msg, null_mut(), 0, 0) {
                0 => break,
                -1 => return Err(io::Error::last_os_error().into()),
                _ => {}
            }
            {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if test && !crate::web::success() {
            return Err("旧版界面未通过加载检查".into());
        }
        Ok(())
    }
}
struct MulDivLocal;
impl MulDivLocal {
    fn scale(px: i32) -> i32 {
        (px * unsafe { GetDpiForSystem() } as i32 + 48) / 96
    }
}
