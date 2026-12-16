//! Typed translation at the boundary with the existing desktop React build.
use crate::{
    business::State, business::Stats, details, prices::Book, settings, ui, web, wide, Result,
};
use serde_json::{json, Value};
use std::{cell::RefCell, collections::VecDeque, sync::Mutex};
use windows_sys::Win32::{Foundation::*, UI::WindowsAndMessaging::*};
#[derive(Default)]
struct Shell {
    manual: bool,
    started: Option<f64>,
    events: VecDeque<Value>,
    windows: Vec<Value>,
    scan_status: String,
    paused: bool,
    last: usize,
    diagnostics: Value,
    calibration: Value,
    calibrating: bool,
}
thread_local! {static SHELL:RefCell<Shell>=RefCell::new(Shell::default());}
static LIVE: Mutex<Option<std::sync::Arc<Value>>> = Mutex::new(None);
static UPLOADED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[derive(Default)]
struct Scans {
    pending: usize,
    shops: usize,
    items: usize,
    last: Option<f64>,
}
static COUNTS: Mutex<Scans> = Mutex::new(Scans {
    pending: 0,
    shops: 0,
    items: 0,
    last: None,
});
pub fn grind_live() -> Option<std::sync::Arc<Value>> {
    LIVE.lock().unwrap().clone()
}
pub fn refresh_pending() {
    let Ok(dir) = crate::sync::outbox() else {
        return;
    };
    let n = dir
        .read_dir()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|f| {
            f.path().extension().is_some_and(|x| x == "json")
                && f.file_type().is_ok_and(|t| t.is_file())
        })
        .count();
    let mut c = COUNTS.lock().unwrap();
    *c = Scans {
        pending: n,
        ..Default::default()
    };
}
pub fn queued(items: usize, t: f64) {
    let mut c = COUNTS.lock().unwrap();
    c.pending += 1;
    c.shops += 1;
    c.items += items;
    c.last = Some(t)
}
pub fn uploaded(n: usize) {
    let mut c = COUNTS.lock().unwrap();
    c.pending = c.pending.saturating_sub(n);
    UPLOADED.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}
pub fn publish<'a>(s: &Stats, book: &Book, t: f64, states: impl Iterator<Item = &'a State>) {
    let mut actors = std::collections::BTreeMap::<u32, &State>::new();
    let mut seen = false;
    for st in states {
        if !(0.0..=15.).contains(&(t - st.assist.last_frame)) {
            continue;
        }
        seen = true;
        if let Some(id) = st.actor {
            if actors
                .get(&id)
                .is_none_or(|old| st.assist.last_frame > old.assist.last_frame)
            {
                actors.insert(id, st);
            }
        }
    }
    let runs = s
        .live_runs(t)
        .iter()
        .map(|seg| {
            let status = if s.phase(seg.actor) == Some(true) {
                "active"
            } else {
                "paused"
            };
            details::row(
                seg,
                s,
                book,
                status,
                seg.actor.and_then(|id| actors.get(&id).copied()),
                t,
            )
        })
        .collect::<Vec<_>>();
    let characters = actors
        .values()
        .map(|st| details::character(st, book, t))
        .collect::<Vec<_>>();
    let holdings = if actors.len() == 1 {
        details::holdings(actors.values().next().unwrap())
    } else {
        Value::Null
    };
    let finished = s
        .runs
        .iter()
        .rev()
        .take(3)
        .map(|seg| details::row(seg, s, book, "ended", None, seg.last))
        .collect::<Vec<_>>();
    let mut v = json!({"recording":s.rules.record_frames,"alive_at":t,"stale":!seen,"calibration":crate::services::checks(s),"protocol_warning":s.protocol_warning(),"frames":s.frames,"shops":s.shops,"items":s.rows,"channel":s.channel,"room":s.map.and_then(|x|x.checked_sub(80002000)).filter(|x|*x<=20),"connected":seen});
    v["runs"] = Value::Array(runs);
    v["finished"] = Value::Array(finished);
    v["characters"] = Value::Array(characters);
    v["holdings"] = holdings;
    *LIVE.lock().unwrap() = Some(std::sync::Arc::new(v))
}
pub fn history() -> Result<Value> {
    let dir = crate::home()?.join("history");
    if web::testing() {
        return Ok(json!([example("ended")]));
    }
    let book = Book::load();
    let mut paths = dir
        .read_dir()
        .into_iter()
        .flatten()
        .flatten()
        .map(|x| x.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect::<Vec<_>>();
    paths.sort_by_cached_key(|p| std::cmp::Reverse(p.metadata().and_then(|m| m.modified()).ok()));
    let mut runs = vec![];
    let mut repaired = false;
    for path in paths {
        if path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("repaired-")
        {
            if !repaired {
                if let Ok(rows) = crate::history::repaired(&path) {
                    runs.extend(rows);
                    repaired = true
                }
            }
        } else if let Ok(s) = crate::history::stats(&path) {
            runs.extend(
                s.runs
                    .iter()
                    .map(|seg| details::row(seg, &s, &book, "ended", None, seg.last)),
            );
        }
    }
    let db = crate::home()?
        .with_file_name("ClassicWorldMarket")
        .join("captures/grind/history.sqlite");
    if db.is_file() {
        if let Ok(rows) = crate::legacy::rows(&db) {
            let ids = runs
                .iter()
                .map(|r| r["id"].to_string())
                .collect::<std::collections::HashSet<_>>();
            runs.extend(
                rows.into_iter()
                    .filter(|r| !ids.contains(&r["id"].to_string())),
            );
        }
    }
    // Checkpoints and repeated imports have a stable run id. The most
    // recently modified snapshot wins without discarding id-less old rows.
    let mut seen = std::collections::HashSet::new();
    runs.retain(|r| {
        r["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .is_none_or(|id| seen.insert(id.to_owned()))
    });
    runs.sort_by(|a, b| {
        b["started_at"]
            .as_f64()
            .partial_cmp(&a["started_at"].as_f64())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(Value::Array(runs))
}
pub fn selected_window() -> Option<usize> {
    SHELL.with_borrow(|s| {
        if s.windows.len() != 1 {
            return None;
        }
        s.windows.first()?.get("id")?.as_u64().map(|h| h as usize)
    })
}
pub fn scan_status(text: &str) {
    SHELL.with_borrow_mut(|s| s.scan_status = text.lines().next().unwrap_or_default().into());
}
pub fn begin(id: usize) {
    *LIVE.lock().unwrap() = None;
    SHELL.with_borrow_mut(|s| {
        s.last = id;
        s.scan_status.clear();
        s.started = Some(crate::now());
        s.paused = false;
    })
}
pub fn notice(text: &str) {
    if text.is_empty() || matches!(text, "已结束" | "运行中" | "正在读取…") {
        return;
    }
    SHELL.with_borrow_mut(|s| {
        let line = text
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(160)
            .collect::<String>();
        if s.events.front().is_some_and(|e| e["text"] == line) {
            return;
        }
        s.events
            .push_front(json!({"at":crate::now(),"text":line,"kind":"scan"}));
        s.events.truncate(40)
    })
}
pub fn connected() -> bool {
    LIVE.lock().unwrap().as_ref().is_some_and(|v| {
        v["connected"] == true
            && (0.0..=15.).contains(&(crate::now() - v["alive_at"].as_f64().unwrap_or_default()))
    })
}
pub fn holdings() -> Value {
    let live = LIVE.lock().unwrap();
    live.as_ref()
        .filter(|v| {
            (0.0..=15.).contains(&(crate::now() - v["alive_at"].as_f64().unwrap_or_default()))
        })
        .map(|v| v["holdings"].clone())
        .unwrap_or_default()
}
pub fn counters() -> Value {
    let live = LIVE.lock().unwrap();
    let v = live.as_deref().unwrap_or(&Value::Null);
    json!({"shops":v["shops"].as_u64(),"items":v["items"].as_u64(),"frames":v["frames"].as_u64()})
}
fn state(h: HWND) -> Value {
    let cfg = settings::current();
    let running = ui::job();
    let (updates, version) = ui::update_status();
    let live = LIVE.lock().unwrap();
    let v = live.as_deref().unwrap_or(&Value::Null);
    let c = COUNTS.lock().unwrap();
    SHELL.with_borrow(|s| {
        let scan = matches!(running, Some(9 | 10 | 14 | 20));
        let connected = running.is_some() && v["connected"] == true;
        let recording = matches!(running, Some(1 | 3 | 9 | 10 | 14 | 18 | 20));
        let pending = if web::testing() { 0 } else { c.pending };
        let phase = if scan {
            "scanning"
        } else if s.paused {
            "paused"
        } else {
            "idle"
        };
        let screen = matches!(s.last, 3 | 9 | 10);
        let mut data = json!({
            "diagnostics":s.diagnostics,"remote_debug":crate::diagnostics::status(),
            "version":env!("CARGO_PKG_VERSION"),"phase":phase,
            "mode":if s.manual&&running==Some(1){"manual"}else{"scan"},
            "message":s.events.front().map(|e|&e["text"]),
            "room":v["room"],"channel":v["channel"],
            "visited":c.shops,"pending_uploads":pending,
            "last_progress_at":c.last,"last_shop_at":c.last,
            "uploaded":UPLOADED.load(std::sync::atomic::Ordering::Relaxed),
            "run_shops":if screen{c.shops as u64}else{v["shops"].as_u64().unwrap_or(0)},
            "run_items":if screen{c.items as u64}else{v["items"].as_u64().unwrap_or(0)},
            "run_started_at":s.started.filter(|_|recording),
            "capture":if connected{"capturing"}else if recording{"waiting"}else if !s.windows.is_empty(){"window_found"}else{"no_game"},
            "scan_status":s.scan_status,
            "upload":if running==Some(5)||crate::sync::sending(){"uploading"}else{"ready"},
            "updates":updates,"update_version":version,"can_stop":matches!(running,Some(1|3|18)),
            "windows":s.windows,"selected":s.windows.first().map(|w|&w["id"]),
            "theme":cfg.theme,"language":cfg.language,
            "activities":s.events,"maximized":unsafe{IsZoomed(h)!=0}
        });
        if cfg!(debug_assertions) && web::testing() {
            if let Ok(lang) = std::env::var("CW_TEST_LANGUAGE") {
                if matches!(lang.as_str(), "ko" | "en" | "zh") {
                    data["language"] = lang.into();
                    data["theme"] = "dark".into();
                }
            }
        }
        if v["protocol_warning"] == true && recording {
            data["capture_warning"] = "部分报文缺失，请确认新连接".into();
        }
        data
    })
}
pub fn progress(h: HWND, done: bool, msg: &str) {
    if done && SHELL.with_borrow(|s| matches!(s.last, 2 | 4 | 16 | 17 | 19)) {
        unsafe {
            MessageBoxW(h, wide(msg).as_ptr(), wide("OneBanana").as_ptr(), MB_OK);
        }
    }
    web::post(false, json!({"state":state(h)}));
}
pub fn calibrating(value: bool) {
    SHELL.with_borrow_mut(|s| s.calibrating = value)
}
pub fn on_response(h: HWND, name: &str, v: Value) -> Value {
    match name {
        "report_bug" => {
            SHELL.with_borrow_mut(|s| s.diagnostics = v);
            state(h)
        }
        "calibrate" => {
            SHELL.with_borrow_mut(|s| s.calibration = v);
            json!(true)
        }
        _ => v,
    }
}
// Exercise the original live and history React components without reading a
// local recording or starting collection. Use the same Rust view projection.
fn example(status: &str) -> Value {
    use crate::ledger::{Event, Segment};
    let t = crate::now();
    let mut s = Segment {
        start: t - 360.,
        last: t,
        active: 360.,
        map: Some(100000000),
        level: Some(35),
        job: Some(100),
        mesos: 0,
        kills: 36,
        ..Default::default()
    };
    let mut player = State::default();
    player.actor = Some(1);
    player.name = Some("离线示例".into());
    player.bag = Some(Default::default());
    player.level = 35;
    player.job = s.job;
    player.hp = Some([1210, 1500]);
    player.mp = Some([280, 450]);
    player.experience = Some(50000);
    player.client_at = Some(t);
    for i in 1..=36 {
        let at = s.start + f64::from(i * 10);
        let n = 668 + (i as u64 * 113) % 70;
        s.exp += n;
        let money = 210 + (i as u64 * 83) % 360;
        s.mesos += money;
        s.track.push(at, Event::Money(money));
        if i % 5 == 0 {
            *s.loot.entry(4000159).or_default() += 1;
            s.track.push(at, Event::Item(4000159, 1));
        }
        if i % 10 == 0 {
            *s.consumption.entry(2020027).or_default() += 1;
            s.track.push(at, Event::Used(2020027, 1, false));
        }
        for e in [
            Event::Gain(n),
            Event::Kill(1),
            Event::Action(
                0,
                crate::combat::Meter {
                    damage: 4600,
                    hits: 2,
                    attacks: 1,
                    ..Default::default()
                },
            ),
        ] {
            s.track.push(at, e);
            s.team.push(at, e);
        }
    }
    s.combat.damage = 4600 * 36;
    s.combat.hits = 72;
    s.skills.insert(0, 36);
    s.mobs.insert(1, 36);
    let mut book: Book = serde_json::from_value(json!({"items":{
        "4000159":{"name":"示例材料","typical":550.0,"npc_sell":50.0},
        "2020027":{"name":"示例药水","typical":750.0}
    }}))
    .unwrap();
    book.mobs.insert(1, json!({"name":"示例怪物"}));
    book.maps.insert(100000000, json!({"name":"离线测试地图"}));
    details::row(&s, &Stats::default(), &book, status, Some(&player), t)
}
fn grind_state() -> Value {
    let cfg = settings::current();
    let live = if web::testing() {
        Some(std::sync::Arc::new(
            json!({"runs":[example("active")],"finished":[],"characters":[],"calibration":[],"alive_at":crate::now(),"stale":false,"recording":false}),
        ))
    } else if ui::job().is_some() {
        LIVE.lock().unwrap().clone()
    } else {
        None
    };
    SHELL.with_borrow(|s|json!({"live":live.as_deref(),"settings":&*cfg,"language":cfg.language,"calibrating":s.calibrating,"calibration":s.calibration}))
}
fn page(v: &Value) -> Result<Value> {
    let page = v["page"].as_str().unwrap_or("");
    let path = match page {
        "home" => "/",
        "dex" => "/search?kind=item",
        "watch" => "/watch",
        "selling" => "/selling",
        "tools" => "/tools",
        "sweep" => "/client/sweep",
        "account" => "/client/account",
        "grind_board" => "/grind?tab=board",
        "grind_all" => "/grind?tab=all",
        _ => return Err("无效页面".into()),
    };
    let lang = match v["lang"].as_str() {
        Some("ko") => "ko",
        Some("en") => "en",
        _ => "zh",
    };
    let theme = if v["theme"] == "dark" {
        "dark"
    } else {
        "light"
    };
    let sep = if path.contains('?') { "&" } else { "?" };
    if page == "watch" {
        return Ok(
            json!({"url":format!("{}watch?lang={lang}&theme={theme}&embed=1",web::WORKSPACE)}),
        );
    }
    if matches!(page, "account" | "sweep") {
        return Ok(
            json!({"url":format!("{}client/{page}?lang={lang}&theme={theme}&embed=1&own=1",web::WORKSPACE)}),
        );
    }
    let own = if matches!(page, "selling" | "grind_board" | "grind_all") {
        "&own=1"
    } else {
        ""
    };
    Ok(
        json!({"url":format!("https://mxd.ruit.me{path}{sep}lang={lang}&theme={theme}&embed=1{own}")}),
    )
}

fn update(v: &Value) -> Result<Value> {
    let mut next = serde_json::to_value(&*settings::current())?;
    for (key, val) in v.as_object().ok_or("设置格式错误")? {
        let entry = next.get_mut(key).ok_or("未知设置")?;
        if matches!(key.as_str(), "performance" | "hotkeys" | "overlay") {
            entry
                .as_object_mut()
                .unwrap()
                .extend(val.as_object().ok_or("设置格式错误")?.clone())
        } else {
            *entry = val.clone()
        }
    }
    Ok(serde_json::to_value(settings::Settings::parse(
        &next.to_string(),
    )?)?)
}
unsafe fn save(h: HWND, v: Value) -> Result<Value> {
    let next = update(&v)?;
    let s = settings::Settings::parse(&next.to_string())?;
    if !web::testing() {
        let old = settings::current();
        let needs_restart = matches!(ui::job(), Some(1 | 14 | 18 | 20))
            && (s.record_frames && !old.record_frames
                || s.auto_buff && !old.auto_buff
                || s.auto_potion && !old.auto_potion);
        s.save()?;
        if needs_restart {
            notice("录制或辅助已设置，停止后重新启动采集并确认生效");
        }
        if v.get("hotkeys").is_some() {
            ui::apply_keys(h)
        }
        if v.get("overlay").is_some() {
            ui::apply_overlay(h)
        }
    }
    Ok(next)
}
pub unsafe fn games() {
    SHELL.with_borrow_mut(|s| s.windows.clear());
    let Ok(pids) = crate::live::game_pids() else {
        return;
    };
    let mut wins: Vec<Value> = Vec::new();
    unsafe extern "system" fn each(h: HWND, p: LPARAM) -> i32 {
        let (pids, wins) = &mut *(p as *mut (&std::collections::HashSet<u32>, &mut Vec<Value>));
        let mut pid = 0;
        GetWindowThreadProcessId(h, &mut pid);
        if pids.contains(&pid) && IsWindowVisible(h) != 0 && GetWindow(h, GW_OWNER).is_null() {
            wins.push(json!({"id":h as usize,"pid":pid,"title":"MapleStory"}));
        }
        1
    }
    if !pids.is_empty() {
        let mut pair = (&pids, &mut wins);
        EnumWindows(Some(each), (&mut pair as *mut _) as isize);
    }
    SHELL.with_borrow_mut(|s| s.windows = wins)
}
#[cfg(feature = "internal-tools")]
unsafe fn tools(h: HWND) -> Result<()> {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return Err("菜单不可用".into());
    }
    for (id, label) in [
        (1, "实时采集"),
        (18, "回环兼容"),
        (7, "停止当前任务"),
        (2, "打开录像或摘要"),
        (19, "修复个人历史"),
        (20, "导入旧设置"),
        (3, "画面识别"),
        (4, "预览 PNG"),
        (9, "本房跑店"),
        (10, "跑店并换线"),
        (16, "查询物价"),
        (17, "采集身份"),
        (5, "上传市场记录"),
        (8, "上传刷图与名单"),
        (6, "检查更新"),
    ] {
        AppendMenuW(menu, MF_STRING, id, wide(label).as_ptr());
    }
    let mut p = POINT { x: 0, y: 0 };
    GetCursorPos(&mut p);
    let selected = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_NONOTIFY,
        p.x,
        p.y,
        0,
        h,
        std::ptr::null(),
    ) as usize;
    DestroyMenu(menu);
    if selected == 20 {
        import_settings(h)?;
    } else if selected != 0 {
        ui::action(h, selected);
    }
    Ok(())
}
unsafe fn import_settings(h: HWND) -> Result<()> {
    if let Some(path) = ui::choose(h, "设置文件\0*.json\0") {
        let s = settings::current().import(&path)?;
        let mut msg = "将导入所选设置并更新本机客户端，原文件保持不变。".to_owned();
        if s.sweep != settings::current().sweep {
            msg.push_str(&format!(
                "\n网页发起普通扫货 {}，单轮限额 {}，单笔限额 {}，保留金币 {}。每轮仍需本机确认。",
                if s.sweep.allow_web_start {
                    "开启"
                } else {
                    "关闭"
                },
                s.sweep.max_spend,
                s.sweep.max_order,
                s.sweep.reserve_mesos
            ))
        }
        msg.push_str("\n继续吗？");
        if MessageBoxW(
            h,
            wide(&msg).as_ptr(),
            wide("OneBanana").as_ptr(),
            MB_YESNO | MB_DEFBUTTON2,
        ) == IDYES
        {
            save(h, serde_json::to_value(s)?)?;
            notice("已导入旧设置");
        }
    }
    Ok(())
}
unsafe fn window(h: HWND, v: &Value) -> Result<()> {
    if let Some(d) = v["resize"].as_array() {
        let width = d
            .first()
            .and_then(Value::as_f64)
            .ok_or("尺寸")?
            .clamp(880., 7680.);
        let height = d
            .get(1)
            .and_then(Value::as_f64)
            .ok_or("尺寸")?
            .clamp(740., 4320.);
        let scale = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(h) as f64 / 96.;
        if IsZoomed(h) == 0 {
            let mut r = std::mem::zeroed();
            if GetWindowRect(h, &mut r) != 0 {
                r.right = r.left + (width * scale) as i32;
                r.bottom = r.top + (height * scale) as i32;
                ui::place(h, r);
            }
        }
    } else {
        match v.as_str() {
            Some("close") => {
                PostMessageW(h, WM_CLOSE, 0, 0);
            }
            Some("maximize") => {
                ShowWindow(
                    h,
                    if IsZoomed(h) != 0 {
                        SW_RESTORE
                    } else {
                        SW_MAXIMIZE
                    },
                );
            }
            Some("minimize") => {
                ShowWindow(h, SW_MINIMIZE);
            }
            _ => return Err("无效窗口命令".into()),
        }
    }
    Ok(())
}
fn run_control(a: &str) -> Result<Value> {
    let msg = match a {
        "toggle" => "toggle",
        "pause" => "pause",
        "resume" => "resume",
        "end" => "end",
        _ => return Err("无效指令".into()),
    };
    if !ui::control(msg) {
        return Err("请先启动实时采集".into());
    }
    Ok(json!(true))
}
pub unsafe fn command(h: HWND, o: bool, method: &str, name: &str, v: &Value) -> Result<Value> {
    if web::testing()
        && !matches!(
            (method, name),
            ("ready" | "state" | "fit" | "regions", _)
                | ("grind", "state" | "history")
                | ("workspace", "status" | "page" | "devices" | "inventory")
        )
    {
        return Err("离线自检".into());
    }
    if method == "drag" {
        let target = if o { ui::panel() } else { h };
        if IsZoomed(target) == 0 {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
            SendMessageW(
                target,
                WM_SYSCOMMAND,
                SC_MOVE as usize + HTCAPTION as usize,
                0,
            );
            if o {
                let mut r: RECT = std::mem::zeroed();
                GetWindowRect(target, &mut r);
                save(h, json!({"overlay":{"x":r.left,"y":r.top}}))?;
            }
        }
        return Ok(json!(true));
    }
    if o {
        return match method {
            "state" => {
                crate::alerts::overlay_poll();
                Ok(grind_state())
            }
            "command" => run_control(name),
            "toggle" if name == "buff_sound" => {
                let on = !settings::current().buff_sound;
                save(h, json!({"buff_sound":on}))?;
                Ok(json!(on))
            }
            "fit" => {
                let p = ui::panel();
                let mut r: RECT = std::mem::zeroed();
                GetWindowRect(p, &mut r);
                let dpi = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(p);
                let height = v.as_f64().unwrap_or(100.).clamp(20., 1200.);
                ui::card_height(height);
                SetWindowPos(
                    p,
                    std::ptr::null_mut(),
                    0,
                    0,
                    r.right - r.left,
                    (height * dpi as f64 / 96.).ceil() as i32,
                    SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
                );
                web::resize(p);
                Ok(json!(true))
            }
            "scale" => {
                save(h, json!({"overlay":{"scale":v}}))?;
                Ok(v.clone())
            }
            "regions" => crate::overlay_input::regions(v),
            "update" => {
                ui::action(h, 6);
                Ok(json!(true))
            }
            _ => Err("无效悬浮窗操作".into()),
        };
    }
    match (method, name) {
        ("ready", _) | ("command", "refresh") => {
            if !web::testing() {
                games()
            }
        }
        #[cfg(feature = "internal-tools")]
        ("tools", _) => {
            if let Err(e) = tools(h) {
                notice(&e.to_string())
            }
            web::post(false, json!({"state":state(h)}));
        }
        ("command", "theme" | "language") => {
            save(h, json!({(name):v}))?;
        }
        ("command", "website") => crate::account::site(None)?,
        ("grind", "open_share") => {
            crate::account::site(Some(v.as_str().ok_or("编号无效")?))?;
            return Ok(json!(true));
        }
        ("command", "window") => window(h, v)?,
        ("command", "mode") => {
            let manual = v == "manual";
            SHELL.with_borrow_mut(|s| s.manual = manual);
            if manual && ui::job().is_none() {
                ui::action(h, 1)
            } else if !manual && ui::job() == Some(1) {
                ui::action(h, 7)
            }
        }
        ("command", "start" | "resume") => {
            games();
            if !SHELL.with_borrow(|s| {
                s.windows.len() == 1 && (name == "resume" || s.windows[0]["id"] == *v)
            }) {
                return Err("仅支持一个已确认的游戏窗口，请刷新后重试".into());
            }
            ui::action(h, 14)
        }
        ("command", "pause" | "stop") => {
            SHELL.with_borrow_mut(|s| s.paused = name == "pause");
            ui::action(h, 7)
        }
        #[cfg(feature = "internal-tools")]
        ("command", "debug_start") => crate::diagnostics::start(h, v)?,
        #[cfg(feature = "internal-tools")]
        ("command", "debug_stop") => crate::diagnostics::stop(h),
        ("command", "check_updates") => ui::check_updates(h),
        ("command", "update") => ui::action(h, 6),
        ("command", "local") => match v.as_str() {
            Some("settings") => import_settings(h)?,
            Some("history") => ui::action(h, 19),
            Some("replay") => ui::action(h, 2),
            Some("screen") => ui::action(h, 3),
            Some("proxy") => ui::action(h, 18),
            Some("prices") => ui::action(h, 16),
            Some("market") => crate::sync::retry_pending()?,
            Some("statistics") => ui::action(h, 8),
            _ => return Err("未知操作".into()),
        },
        ("workspace", "page")
            if web::testing()
                && !web::public_probe()
                && !matches!(v["page"].as_str(), Some("account" | "sweep" | "watch")) =>
        {
            return Err("offline".into())
        }
        ("workspace", "page") => return page(v),
        ("workspace", "devices") if web::testing() => {
            return Ok(
                json!({"devices":[{"id":"offline","name":"离线测试设备","online":true,"state":{"sweep":{"shared_sweep":true,"executor":{"ready":false}}}}]}),
            );
        }
        ("workspace", "status")
            if web::testing() && std::env::var("CW_TEST_LINKED").as_deref() == Ok("1") =>
        {
            return Ok(
                json!({"linked":true,"account":{"id":"demo","nickname":"离线测试账号"},"device":{"id":"offline","name":"离线测试设备"},"sweep":{"settings":{"allow_web_start":false,"max_spend":0,"max_order":0,"reserve_mesos":0},"holdings":{"mesos":1250000},"run":null,"rules":{"watches":[]},"executor":{"ready":false,"reason":"离线自检"},"recent":[]}}),
            );
        }
        ("workspace", "status") if web::testing() => {
            return Ok(json!({"linked":false,"account":null,"device":null,"sweep":null}))
        }
        ("workspace", "inventory") if web::testing() => {
            let mut s = State::default();
            s.balance = Some(1250000);
            s.observed = crate::now();
            s.revision = 1;
            s.bag = Some(Default::default());
            let mut bag = details::holdings(&s);
            bag["equipment"] = json!([{"item_id":1002000,"slot":1,"decoded":false,"stats":[]}]);
            return Ok(json!({"holdings":bag}));
        }
        ("workspace", "inventory") => return Ok(json!({"holdings":holdings()})),
        ("grind", "state") => return Ok(grind_state()),
        ("grind", "history") => return history(),
        ("grind", "settings") => return save(h, v.clone()),
        ("grind", "command") => return run_control(v.as_str().unwrap_or("")),
        ("grind", "compare") => return Ok(Value::Null),
        _ => return Err("此客户端未接入该服务".into()),
    }
    Ok(state(h))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_settings_preserve_other_values() {
        let v =
            update(&json!({"overlay":{"enabled":true},"hotkeys":{"end":"Ctrl+Alt+F2"}})).unwrap();
        assert_eq!(v["overlay"]["enabled"], true);
        assert!(v["overlay"]["fields"].is_array());
        assert_eq!(v["hotkeys"]["end"], "Ctrl+Alt+F2");
        assert!(update(&json!({"unexpected":true})).is_err())
    }
    #[test]
    fn embedded_pages_are_fixed() {
        assert!(page(&json!({"page":"file:///private"})).is_err());
        assert_eq!(
            page(&json!({"page":"dex","lang":"en","theme":"dark"})).unwrap()["url"],
            "https://mxd.ruit.me/search?kind=item&lang=en&theme=dark&embed=1"
        );
    }
}
