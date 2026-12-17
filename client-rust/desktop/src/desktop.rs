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
    selected: Option<(usize, u32)>,
    scan_status: String,
    terminal: Option<&'static str>,
    paused: bool,
    last: usize,
    diagnostics: Value,
    calibration: Value,
    calibrating: bool,
    hotkey_errors: Option<Value>,
}
thread_local! {static SHELL:RefCell<Shell>=RefCell::new(Shell::default());}
static LIVE: Mutex<Option<std::sync::Arc<Value>>> = Mutex::new(None);
static UPLOADED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[derive(Default, Clone, Copy)]
struct RoomProgress {
    place: Option<(u8, u8)>,
    visited: usize,
    at: Option<f64>,
}
impl RoomProgress {
    fn confirm(&mut self, place: (u8, u8), visited: usize, now: f64) {
        if self.place != Some(place) || self.visited != visited {
            self.place = Some(place);
            self.visited = visited;
            self.at = Some(now);
        }
    }
}
pub fn room_progress(place: (u8, u8), visited: usize) {
    COUNTS
        .lock()
        .unwrap()
        .room
        .confirm(place, visited, crate::now());
}
#[derive(Default, Clone, Copy)]
struct Scans {
    room: RoomProgress,
    pending: usize,
    shops: usize,
    items: usize,
    last: Option<f64>,
}
static COUNTS: Mutex<Scans> = Mutex::new(Scans {
    room: RoomProgress {
        place: None,
        visited: 0,
        at: None,
    },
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
    COUNTS.lock().unwrap().pending = n;
}
impl Scans {
    fn observed(&mut self, items: usize, t: f64) {
        self.pending += 1;
        self.shops += 1;
        self.items += items;
        self.last = Some(t);
    }
}
pub fn queued(items: usize, t: f64) {
    COUNTS.lock().unwrap().observed(items, t)
}
pub fn started() {
    SHELL.with_borrow_mut(|s| s.started = Some(crate::now()));
    refresh_pending();
}
pub fn uploaded(n: usize) {
    let mut c = COUNTS.lock().unwrap();
    c.pending = c.pending.saturating_sub(n);
    UPLOADED.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}
pub fn publish<'a>(s: &Stats, book: &Book, t: f64, states: impl Iterator<Item = &'a State>) {
    let mut actors = std::collections::BTreeMap::<u64, &State>::new();
    let mut ordered = Vec::new();
    let mut seen = false;
    for st in states {
        if st.retired(s) || !(0.0..=15.).contains(&(t - st.assist.last_frame)) {
            continue;
        }
        seen = true;
        if let Some(id) = st.ledger_id() {
            if actors.get(&id).is_none_or(|old| st.seen_at > old.seen_at) {
                actors.insert(id, st);
            }
        } else if st.seen_at.is_some() {
            // Tracker.publish shows buffs even before a character snapshot
            // or the first EXP reading. Never bind a ledger by proximity.
            ordered.push(st);
        }
    }
    let (current, prior) = s.live_records(t);
    let runs = current
        .iter()
        .map(|seg| {
            let status = if s.phase(seg.ledger_id()) == Some(true) {
                "active"
            } else {
                "paused"
            };
            details::row(
                seg,
                s,
                book,
                status,
                seg.ledger_id().and_then(|id| actors.get(&id).copied()),
                t,
            )
        })
        .collect::<Vec<_>>();
    ordered.extend(actors.values().copied());
    ordered.sort_by(|a, b| {
        a.actor.is_none().cmp(&b.actor.is_none()).then_with(|| {
            b.seen_at
                .unwrap_or_default()
                .total_cmp(&a.seen_at.unwrap_or_default())
        })
    });
    let characters = ordered
        .into_iter()
        .map(|st| details::character(st, book, t))
        .collect::<Vec<_>>();
    let holdings = if actors.len() == 1 {
        details::holdings(actors.values().next().unwrap())
    } else {
        Value::Null
    };
    let mut finished = s
        .runs
        .iter()
        .rev()
        .take(5)
        .chain(prior.iter())
        .collect::<Vec<_>>();
    finished.sort_by(|a, b| b.last.total_cmp(&a.last));
    let finished = finished
        .into_iter()
        .take(5)
        .map(|seg| details::row(seg, s, book, "ended", None, seg.last))
        .collect::<Vec<_>>();
    let mut v = json!({"recording":s.rules.record_frames,"alive_at":t,"stale":!seen,"calibration":crate::services::checks(),"protocol_warning":s.protocol_warning(),"frames":s.frames,"shops":s.shops,"items":s.rows,"channel":s.channel,"room":s.map.and_then(|x|x.checked_sub(80002000)).filter(|x|*x<=20),"connected":seen});
    v["auto_buff"] = Value::Null;
    v["runs"] = Value::Array(runs);
    v["finished"] = Value::Array(finished);
    v["characters"] = Value::Array(characters);
    v["holdings"] = holdings;
    *LIVE.lock().unwrap() = Some(std::sync::Arc::new(v))
}
fn refresh_map_name(row: &mut Value, book: &Book) {
    if let Some(name) = row["map_id"]
        .as_u64()
        .and_then(|i| u32::try_from(i).ok())
        .and_then(|id| book.map_name(id))
    {
        row["map_name"] = name.into()
    }
}
pub fn history() -> Result<Value> {
    history_limit(100)
}
pub fn history_limit(limit: usize) -> Result<Value> {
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
        } else if let Ok(s) = crate::history::completed(&path) {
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
    for row in &mut runs {
        if let Some(o) = row.as_object_mut() {
            o.remove("recent");
        }
        for r in row
            .get_mut("segments")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            refresh_map_name(r, &book)
        }
        refresh_map_name(row, &book)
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
    runs.truncate(limit);
    let old = crate::legacy::shares(&db.with_file_name("sync.sqlite")).unwrap_or_default();
    crate::services::attach_shares(&dir, &mut runs, old);
    Ok(Value::Array(runs))
}
fn window_id(w: &Value) -> Option<(usize, u32)> {
    Some((
        w["id"].as_u64()? as usize,
        w["pid"].as_u64()?.try_into().ok()?,
    ))
}
impl Shell {
    fn selected(&self, unique: bool) -> Option<(usize, u32)> {
        if !unique {
            if let Some(chosen) = self.selected {
                return self
                    .windows
                    .iter()
                    .any(|w| window_id(w) == Some(chosen))
                    .then_some(chosen);
            }
        }
        if self.windows.len() != 1 {
            return None;
        }
        window_id(&self.windows[0])
    }
    fn select(&mut self, id: &Value, resume: bool) -> Result<()> {
        if resume {
            if !self.paused || self.selected.is_none() || self.selected(false).is_none() {
                return Err("原游戏窗口已关闭，请重新选择".into());
            }
        } else {
            let chosen = self
                .windows
                .iter()
                .find(|w| w["id"] == *id)
                .and_then(window_id)
                .ok_or("请打开游戏并重新选择游戏窗口")?;
            self.selected = Some(chosen);
        }
        self.manual = false;
        Ok(())
    }
}
pub unsafe fn resume_interrupted(h: HWND, hwnd: usize, pid: u32) {
    games();
    let valid = SHELL.with_borrow_mut(|s| {
        if !s.windows.iter().any(|w| window_id(w) == Some((hwnd, pid))) {
            return false;
        }
        s.selected = Some((hwnd, pid));
        s.manual = false;
        true
    });
    if valid {
        ui::action(h, 14);
        if ui::job() == Some(14) {
            ShowWindow(h, SW_MINIMIZE);
        }
    } else {
        notice("原游戏窗口已关闭，请重新选择");
    }
}
pub fn selected_window(unique: bool) -> Option<usize> {
    SHELL.with_borrow(|s| s.selected(unique).map(|p| p.0))
}
pub fn scan_finished(message: &str, stopped: bool) -> &str {
    SHELL.with_borrow_mut(|s| {
        s.scan_status.clear();
        let (phase, text) = if s.paused {
            ("paused", "已暂停，扫描进度已保留。")
        } else if stopped
            || message
                .trim_start_matches("未完成")
                .trim()
                .starts_with("已停止")
        {
            ("stopped", "已停止扫描")
        } else if message.starts_with("未完成") || message == "工作线程已退出" {
            ("error", message)
        } else {
            ("stopped", message)
        };
        s.terminal = Some(phase);
        text
    })
}
pub fn scan_status(text: &str) {
    SHELL.with_borrow_mut(|s| s.scan_status = text.lines().next().unwrap_or_default().into());
}
pub fn begin(id: usize) {
    if !crate::collector::active() {
        *LIVE.lock().unwrap() = None;
    }
    SHELL.with_borrow_mut(|s| {
        s.last = id;
        if matches!(id, 9 | 10 | 14 | 20) {
            COUNTS.lock().unwrap().room = RoomProgress::default();
            s.scan_status.clear();
            s.paused = false;
            s.terminal = None;
        }
    })
}
pub fn dismiss_notice(text: &str) {
    SHELL.with_borrow_mut(|s| s.events.retain(|e| e["text"] != text));
}

#[test]
fn reconnect_clears_only_the_temporary_capture_notice() {
    let saved = SHELL.take();
    let temporary = "采集未连接，正在重试";
    notice("已记录 1 家");
    notice(temporary);
    notice("等待游戏窗口停稳");
    dismiss_notice(temporary);
    dismiss_notice(temporary);
    SHELL.with_borrow(|s| {
        assert_eq!(s.events.len(), 2);
        assert_eq!(s.events[0]["text"], "等待游戏窗口停稳");
        assert_eq!(s.events[1]["text"], "已记录 1 家");
    });
    SHELL.set(saved);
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
// Manual browsing needs a fresh greeting supplied by the player.
// The ordinary scanner can obtain one itself, before it needs a map.
fn capture_label(
    status: &'static str,
    manual: bool,
    scanning: bool,
    has_window: bool,
) -> &'static str {
    match status {
        "handshake" if !manual && scanning => "connecting",
        "handshake" if !manual && has_window => "window_found",
        "handshake" if !manual => "waiting",
        other => other,
    }
}
#[test]
fn fresh_greeting_is_an_automatic_scan_step() {
    assert_eq!(
        capture_label("handshake", false, false, true),
        "window_found"
    );
    assert_eq!(capture_label("handshake", false, true, true), "connecting");
    assert_eq!(capture_label("handshake", false, false, false), "waiting");
    assert_eq!(capture_label("handshake", true, false, true), "handshake");
    for status in ["no_inbound", "offline", "capturing", "connected", "no_game"] {
        assert_eq!(capture_label(status, false, true, true), status);
    }
}
fn state(h: HWND) -> Value {
    let cfg = settings::current();
    let running = ui::job();
    let (updates, version) = ui::update_status();
    let background = crate::collector::active();
    let live = LIVE.lock().unwrap();
    let v = live.as_deref().unwrap_or(&Value::Null);
    // Release before reading the selected feed. Upload notifications also take COUNTS.
    let c = *COUNTS.lock().unwrap();
    SHELL.with_borrow(|s| {
        let scan = matches!(running, Some(9 | 10 | 14 | 20));
        let connected = (background || running==Some(18)) && v["connected"] == true
            && v["alive_at"].as_f64().is_some_and(|t|(0.0..=15.).contains(&(crate::now()-t)));
        let recording = background || matches!(running, Some(1 | 3 | 9 | 10 | 14 | 18 | 20));
        let pending = if web::testing() { 0 } else { c.pending };
        let phase = if scan {
            if ui::stopping() {"stopping"} else {match s.scan_status.as_str() {
                "正在领取扫描房间" | "正在等待可用房间" | "等待新的命中店铺"=>"waiting_task",
                "正在重新领取扫描房间" | "重新确认扫描窗口"=>"rebuilding",
                _=>"scanning",
            }}
        } else if s.paused { "paused" } else {s.terminal.unwrap_or("idle")};
        let selected_feed=scan.then(||s.selected(running==Some(20))).flatten()
            .and_then(|(_,pid)|crate::collector::route(pid));
        let place=selected_feed.as_ref().and_then(|feed|feed.lock().ok()?.place);
        let (room,channel)=if selected_feed.is_some() {
            (json!(place.map(|(_,r)|r)), json!(place.map(|(ch,_)|ch)))
        } else { (v["room"].clone(),v["channel"].clone()) };
        let mut data = json!({
            "diagnostics":s.diagnostics,"remote_debug":crate::diagnostics::status(),
            "version":env!("CARGO_PKG_VERSION"),"phase":phase,
            "desired":scan || s.paused,
            "mode":if s.manual{"manual"}else{"scan"},
            "message":if scan&&!s.scan_status.is_empty(){Some(json!(s.scan_status))}else{s.events.front().map(|e|e["text"].clone())},
            "room":room,"channel":channel,
            "visited":c.room.visited,"pending_uploads":pending,
            "last_progress_at":c.room.at,"last_shop_at":c.last,
            "uploaded":UPLOADED.load(std::sync::atomic::Ordering::Relaxed),
            "run_shops":c.shops,
            "run_items":c.items,
            "run_started_at":s.started,
            "capture":crate::collector::status().map(|health|capture_label(health,s.manual,scan,!s.windows.is_empty())).unwrap_or_else(||if connected{"capturing"}else if !recording && !web::testing() {"offline"}else if s.windows.is_empty(){"no_game"}else if recording{"waiting"}else{"window_found"}),
            "scan_status":s.scan_status,
            "upload":if running==Some(5)||crate::sync::sending(){"uploading"}else{"ready"},
            "updates":updates,"update_version":version,"can_stop":matches!(running,Some(1|3|18)),
            "windows":s.windows,"selected":s.selected(false).map(|p|p.0).or_else(||s.windows.first().and_then(window_id).map(|p|p.0)),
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
pub fn hotkey_errors(errors: Value) {
    SHELL.with_borrow_mut(|s| s.hotkey_errors = Some(errors));
}
fn grind_state() -> Value {
    let cfg = settings::current();
    let live = if web::testing() {
        Some(std::sync::Arc::new(
            json!({"runs":[example("active")],"finished":[],"characters":[],"calibration":[],"alive_at":crate::now(),"stale":false,"recording":false}),
        ))
    } else if crate::collector::active() || ui::job().is_some() {
        LIVE.lock().unwrap().clone()
    } else {
        None
    };
    let (state, version) = ui::update_status();
    let state = if state == "queued" {
        "requested"
    } else {
        state
    };
    SHELL.with_borrow(|s|json!({"live":live.as_deref(),"settings":&*cfg,"language":cfg.language,"calibrating":s.calibrating,"calibration":s.calibration,
        "hotkey_errors":s.hotkey_errors.clone().unwrap_or_else(||json!({})),
        "update":{"state":state,"version":version}}))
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
pub(crate) unsafe fn save(h: HWND, v: Value) -> Result<Value> {
    let next = update(&v)?;
    let s = settings::Settings::parse(&next.to_string())?;
    if !web::testing() {
        let old = settings::current();
        let needs_restart = (crate::collector::active() || ui::job() == Some(18))
            && s.record_frames
            && !old.record_frames;
        s.save()?;
        if needs_restart {
            notice("录制设置将在下次采集时生效");
        }
        if v.get("hotkeys").is_some() {
            ui::apply_keys(h)
        }
        if v.get("overlay").is_some() || v.get("enabled").is_some() {
            ui::apply_overlay(h)
        }
    }
    Ok(next)
}
pub unsafe fn refresh_windows() {
    if ui::job().is_none() && !SHELL.with_borrow(|s| s.paused) {
        games();
    }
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
            let mut title = [0u16; 512];
            let len = GetWindowTextW(h, title.as_mut_ptr(), title.len() as i32).max(0) as usize;
            let title = if len == 0 {
                "MapleStory".to_owned()
            } else {
                String::from_utf16_lossy(&title[..len])
            };
            wins.push(json!({"id":h as usize,"pid":pid,"title":title}));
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
// Only stop jobs controlled by the scan page. A stale WebView event must
// never cancel a repair, an install or a newly selected offline file.
fn scan_stop_target(job: Option<usize>, pause: bool) -> bool {
    job == Some(14) || (!pause && matches!(job, Some(1 | 3 | 9 | 10 | 18 | 20)))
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
                let height = v.as_f64().ok_or("高度无效")?.clamp(24., 1600.).trunc();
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
                Ok(json!(height))
            }
            "scale" => {
                let scale = (v.as_f64().ok_or("缩放值无效")?.clamp(0.6, 2.) * 100.)
                    .round_ties_even()
                    / 100.;
                save(h, json!({"overlay":{"scale":scale}}))?;
                Ok(json!(scale))
            }
            "regions" => crate::overlay_input::regions(v),
            "update" if ui::update_status().0 == "ready_to_update" => {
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
            if !matches!(v.as_str(), Some("scan" | "manual")) {
                return Err("无效采集方式".into());
            }
            if matches!(ui::job(), Some(9 | 10 | 14 | 20)) || SHELL.with_borrow(|s| s.paused) {
                return Err("请先停止自动扫描".into());
            }
            SHELL.with_borrow_mut(|s| s.manual = v == "manual");
            notice(if v == "manual" {
                "照常逛摊即可，报价会自动上传。"
            } else {
                "准备就绪，选择游戏后即可开始。"
            });
        }
        ("command", "start" | "resume") => {
            let paused = SHELL.with_borrow(|s| s.paused);
            if ui::job() == Some(14) || (name == "resume") != paused {
                return Ok(state(h));
            }
            if ui::job().is_some() {
                return Err("请等待当前任务结束".into());
            }
            if !crate::collector::active() {
                return Err("采集服务未连接".into());
            }
            games();
            SHELL.with_borrow_mut(|s| s.select(v, name == "resume"))?;
            ui::action(h, 14);
            if ui::job() == Some(14) {
                ShowWindow(h, SW_MINIMIZE);
            }
        }
        ("command", "pause" | "stop") => {
            let job = ui::job();
            let pause = name == "pause" && !ui::scan_update_pending();
            let stop_job = scan_stop_target(job, pause);
            if name == "stop" && crate::diagnostics::active() {
                crate::diagnostics::stop(h);
            }
            if stop_job || (!pause && SHELL.with_borrow(|s| s.paused)) {
                SHELL.with_borrow_mut(|s| {
                    s.paused = pause;
                    if !pause {
                        s.terminal = Some("stopped");
                        s.scan_status.clear();
                    }
                });
                if stop_job {
                    ui::action(h, 7)
                } else {
                    crate::scan_guard::cancel();
                    notice("已停止扫描");
                }
            }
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
    fn pause_and_emergency_stop_are_not_failed_scans() {
        SHELL.with_borrow_mut(|s| s.paused = true);
        assert_eq!(
            scan_finished("未完成    已停止", true),
            "已暂停，扫描进度已保留。"
        );
        SHELL.with_borrow_mut(|s| s.paused = false);
        assert_eq!(scan_finished("未完成    已停止扫描", false), "已停止扫描");
        assert_eq!(
            scan_finished("未完成    连接中断", false),
            "未完成    连接中断"
        );
        SHELL.with_borrow(|s| assert_eq!(s.terminal, Some("error")));
    }
    #[test]
    fn stale_scan_commands_do_not_cancel_offline_and_update_jobs() {
        for job in [None, Some(2), Some(6), Some(16), Some(19)] {
            assert!(!scan_stop_target(job, false));
            assert!(!scan_stop_target(job, true));
        }
        for id in [1, 3, 9, 10, 14, 18, 20] {
            assert!(scan_stop_target(Some(id), false));
            assert_eq!(scan_stop_target(Some(id), true), id == 14);
        }
    }
    #[test]
    fn room_counts_and_progress_are_independent_of_background_uploads() {
        let mut s = Scans::default();
        s.room.confirm((2, 11), 4, 10.);
        s.observed(8, 12.);
        s.room.confirm((2, 11), 4, 13.);
        assert_eq!(
            (s.room.visited, s.room.at, s.last),
            (4, Some(10.), Some(12.))
        );
        s.room.confirm((3, 11), 0, 14.);
        assert_eq!((s.room.visited, s.room.at, s.shops), (0, Some(14.), 1));
    }
    #[test]
    fn shop_totals_span_rooms_uploads_and_mode_changes() {
        let mut totals = Scans::default();
        totals.observed(3, 1.);
        totals.pending = 0;
        totals.observed(2, 2.);
        totals.observed(0, 3.);
        assert_eq!(
            (totals.shops, totals.items, totals.pending, totals.last),
            (3, 5, 2, Some(3.))
        );
        assert_eq!(Scans::default().shops, 0);
    }
    #[test]
    fn selected_scan_is_bound_to_original_window_and_process() -> Result<()> {
        let mut s = Shell {
            windows: vec![json!({"id":1,"pid":100}), json!({"id":2,"pid":200})],
            ..Default::default()
        };
        assert!(s.selected(false).is_none());
        s.select(&json!(2), false)?;
        assert_eq!(s.selected(false), Some((2, 200)));
        assert!(s.selected(true).is_none());
        s.paused = true;
        s.windows.reverse();
        s.select(&Value::Null, true)?;
        s.windows[0]["pid"] = json!(201);
        assert!(s.select(&Value::Null, true).is_err());
        assert!(s.selected(false).is_none());
        Ok(())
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
