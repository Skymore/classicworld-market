//! Typed translation at the boundary with the existing desktop React build.
use crate::{business::Stats, ledger::Segment, prices::Book, settings, ui, web, wide, Result};
use serde_json::{json, Value};
use std::{cell::RefCell, collections::VecDeque, sync::Mutex};
use windows_sys::Win32::{Foundation::*, UI::WindowsAndMessaging::*};
#[derive(Default)]
struct Shell {
    manual: bool,
    started: Option<f64>,
    events: VecDeque<Value>,
    windows: Vec<Value>,
    paused: bool,
    last: usize,
    updates: String,
}
thread_local! {static SHELL:RefCell<Shell>=RefCell::new(Shell::default());}
static LIVE: Mutex<Option<Value>> = Mutex::new(None);
fn row(s: &Segment, book: &Book, status: &str) -> Value {
    let (loot, cost, pending) = book.value(s);
    let net = s.mesos as f64 + loot as f64 - cost as f64 - s.mesos_spent as f64;
    let rate = |v: f64| (s.active > 0.).then(|| v * 3600. / s.active);
    let items=s.loot.iter().map(|(&id,&qty)|{
 let unit=book.price(id,false);
 json!({"item_id":id,"quantity":qty,"name":book.name(id),"unit":unit.unwrap_or(0.),"value":qty as f64*unit.unwrap_or(0.),"t":s.last,"kind":"loot","priced":unit.is_some(),"notable":false})
 }).collect::<Vec<_>>();
    let used=s.consumption.iter().map(|(&id,&n)|json!({"item_id":id,"used":n,"cost":n as f64*book.price(id,true).unwrap_or(0.),"name":book.name(id),"per_hour":rate(n as f64),"remaining":null,"minutes_left":null})).collect::<Vec<_>>();
    let mobs = s
        .mobs
        .iter()
        .map(|(&id, &kills)| json!({"mob_id":id,"name":format!("#{id}"),"kills":kills}))
        .collect::<Vec<_>>();
    let skills = s
        .skills
        .iter()
        .map(|(&id, &count)| json!({"skill":id,"name":format!("#{id}"),"count":count}))
        .collect::<Vec<_>>();
    let mut data = json!({"id":format!("rust-{}-{}",s.start,s.last),"status":status,"character":{"key":null,"name":null,"level":s.level,"job":s.job},"level":s.level,"level_start":s.level,"job_name":s.job.map(|v|v.to_string()),"map_id":s.map,"started_at":s.start,"ended_at":(status=="ended").then_some(s.last),"active_seconds":s.active,"idle_seconds":(s.last-s.start-s.active).max(0.),"exp":s.exp,"exp_per_hour":rate(s.exp as f64),"mesos":s.mesos,"mesos_spent":s.mesos_spent,"item_value":loot,"basic_value":book.basic(s),"consume_cost":cost,"net":net,"net_per_hour":rate(net),"cash_per_hour":rate(s.mesos as f64),"pending_prices":pending});
    let rest = json!({"kills":s.kills,"kills_per_hour":rate(s.kills as f64),"kills_estimated":false,"gaps":s.estimated_changes,"deaths":0,"exp_lost":0,"damage":s.combat.damage,"attack_count":s.combat.attacks,"hp_lost":s.combat.hp_lost,"hp_drops":0,"mobs":mobs,"recent":[],"drops":[],"loot":items,"consumables":used,"buffs":[],"pets":[],"combat":[],"segments":[{"map_id":s.map,"level":s.level,"job":s.job,"started_at":s.start,"active_seconds":s.active,"exp":s.exp,"kills":s.kills,"mesos":s.mesos}],"attacks":skills,"casts":[]});
    data.as_object_mut()
        .unwrap()
        .extend(rest.as_object().unwrap().clone());
    data
}
pub fn publish(s: &Stats, book: &Book, t: f64, buffs: Vec<Value>) {
    let mut runs = vec![];
    if let Some(seg) = s.current_run(t) {
        let mut r = row(
            &seg,
            book,
            if s.phase(seg.actor) == Some(true) {
                "active"
            } else {
                "paused"
            },
        );
        r["buffs"] = json!(buffs);
        if let Some([hp, max]) = s.hp {
            r["vitals"] = json!({"hp":hp,"max_hp":max,"mp":s.mp.map(|m|m[0]),"max_mp":s.mp.map(|m|m[1]),"danger":max/4})
        }
        runs.push(r)
    }
    let v = json!({"runs":runs,"finished":[],"characters":[{"name":null,"level":s.level,"job":s.job,"map_id":s.map,"buffs":buffs,"pets":[],"drops":[]}],"recording":s.rules.record_frames,"alive_at":t,"stale":false,"calibration":[],"shops":s.shops,"items":s.rows,"channel":s.channel,"room":s.map.and_then(|x|x.checked_sub(80002000)).filter(|x|*x<=20),"connected":s.frames>0});
    *LIVE.lock().unwrap() = Some(v)
}
fn history() -> Result<Value> {
    let dir = crate::home()?.join("history");
    if web::testing() {
        return Ok(json!([]));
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
    paths.sort_by_key(|p| std::cmp::Reverse(p.metadata().and_then(|m| m.modified()).ok()));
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
                if let Ok(v) = crate::sync::read(&path) {
                    if let Some(rows) = v["repaired"].as_array() {
                        runs.extend(rows.iter().cloned());
                        repaired = true
                    }
                }
            }
        } else if let Ok((s, _)) = crate::history::load(&path) {
            runs.extend(s.runs.iter().map(|seg| row(seg, &book, "ended")));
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
    runs.sort_by(|a, b| {
        b["started_at"]
            .as_f64()
            .partial_cmp(&a["started_at"].as_f64())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(Value::Array(runs))
}
pub fn begin(id: usize) {
    *LIVE.lock().unwrap() = None;
    SHELL.with_borrow_mut(|s| {
        s.last = id;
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
fn state(h: HWND) -> Value {
    let cfg = settings::current();
    let running = ui::job();
    let live = LIVE.lock().unwrap();
    let v = live.as_ref().unwrap_or(&Value::Null);
    SHELL.with_borrow(|s|{
 let scan=matches!(running,Some(9|10|14));
 let connected=running.is_some()&&v["connected"]==true;
 json!({"version":env!("CARGO_PKG_VERSION"),"phase":if scan{"scanning"}else if s.paused{"paused"}else{"idle"},"mode":if s.manual&&running==Some(1){"manual"}else{"scan"},"message":s.events.front().map(|e|&e["text"]),"room":v["room"],"channel":v["channel"],"visited":0,"uploaded":0,"run_shops":v["shops"].as_u64().unwrap_or(0),"run_items":v["items"].as_u64().unwrap_or(0),"run_started_at":s.started.filter(|_|running.is_some()),"capture":if connected{"capturing"}else if running.is_some(){"waiting"}else{"no_game"},"upload":"ready","updates":if s.updates.is_empty(){"current"}else{&s.updates},"windows":s.windows,"selected":s.windows.first().map(|w|&w["id"]),"theme":cfg.theme,"language":cfg.language,"activities":s.events,"maximized":unsafe{IsZoomed(h)!=0}})
 })
}
pub fn progress(h: HWND, done: bool, msg: &str) {
    if done && SHELL.with_borrow(|s| matches!(s.last, 2 | 4 | 16 | 17 | 19)) {
        unsafe {
            MessageBoxW(h, wide(msg).as_ptr(), wide("OneBanana").as_ptr(), MB_OK);
        }
    }
    if done && SHELL.with_borrow(|s| s.last == 6) {
        SHELL.with_borrow_mut(|s| {
            s.updates = if msg.starts_with("未完成") {
                "failed".into()
            } else {
                "current".into()
            }
        })
    }
    web::post(false, json!({"state":state(h)}));
}
fn grind_state() -> Value {
    let cfg = settings::current();
    let live = if ui::job().is_some() {
        LIVE.lock().unwrap().clone()
    } else {
        None
    };
    json!({"live":live,"settings":&*cfg,"language":cfg.language,"calibrating":false,"calibration":null})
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
        s.save()?;
        if v.get("hotkeys").is_some() {
            ui::apply_keys(h)
        }
        if v.get("overlay").is_some() {
            ui::apply_overlay(h)
        }
    }
    Ok(next)
}
unsafe fn games() {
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
        if let Some(path) = ui::choose(h, "设置文件\0*.json\0") {
            let s = settings::current().import(&path)?;
            if MessageBoxW(
                h,
                wide("将导入所选设置并更新本机测试版，原文件保持不变。继续吗？").as_ptr(),
                wide("OneBanana").as_ptr(),
                MB_YESNO | MB_DEFBUTTON2,
            ) == IDYES
            {
                save(h, serde_json::to_value(s)?)?;
                notice("已导入旧设置");
            }
        }
    } else if selected != 0 {
        ui::action(h, selected)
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
            SetWindowPos(
                h,
                std::ptr::null_mut(),
                0,
                0,
                (width * scale) as i32,
                (height * scale) as i32,
                SWP_NOMOVE | SWP_NOZORDER,
            );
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
                | ("workspace", "status" | "page")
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
            "state" => Ok(grind_state()),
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
            "regions" => Ok(json!(true)),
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
        ("tools", _) => {
            if let Err(e) = tools(h) {
                notice(&e.to_string())
            }
            web::post(false, json!({"state":state(h)}));
        }
        ("command", "theme" | "language") => {
            save(h, json!({(name):v}))?;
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
        ("command", "update") => ui::action(h, 6),
        ("workspace", "page")
            if web::testing() && !matches!(v["page"].as_str(), Some("account" | "sweep")) =>
        {
            return Err("offline".into())
        }
        ("workspace", "page") => return page(v),
        ("workspace", "devices") => return Ok(json!({"devices":[]})),
        ("workspace", "status") => {
            return Ok(json!({"linked":false,"account":null,"device":null,"sweep":null}))
        }
        ("workspace", "inventory") => return Ok(json!({"holdings":[]})),
        ("grind", "state") => return Ok(grind_state()),
        ("grind", "history") => return history(),
        ("grind", "settings") => return save(h, v.clone()),
        ("grind", "command") => return run_control(v.as_str().unwrap_or("")),
        ("grind", "compare") => return Ok(Value::Null),
        _ => return Err("此测试版未接入该服务".into()),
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
