//! Private account synchronization. No packet frames, imported history, or credentials
//! enter the outbox. The cloud thread owns the login lifetime, never the HTTP work.
use crate::{
    business::Stats,
    cloud, desktop, identity, services,
    settings::{self, Settings},
    Result,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

pub const RUN: &str = "/api/v1/collector/grind-run";
pub const LIVE: &str = "/api/v1/collector/grind-live";
pub const SETTINGS: &str = "/api/v1/collector/grind-settings";
const MAX_RUN: usize = 192 * 1024;
const PATHS: &[&str] = &[
    "/idle_seconds",
    "/end_after_seconds",
    "/start_events",
    "/start_window",
    "/price_basis",
    "/count_mesos_spent",
    "/min_upload_seconds",
    "/min_record_seconds",
    "/buff_warn_seconds",
    "/buff_sound",
    "/hp_warn",
    "/exclude_enabled",
    "/exclude_loot",
    "/exclude_used",
    "/drop_party",
    "/drop_tiers",
    "/drop_voice",
    "/overlay/layout",
    "/overlay/theme",
    "/overlay/opacity",
    "/overlay/scale",
    "/overlay/fields",
    "/performance/enabled",
    "/performance/exp_per_10k",
    "/performance/income_per_10k",
    "/performance/cost_per_10k",
    "/performance/other_per_10k",
    "/performance/per_hour",
];
pub(crate) fn write(path: &Path, v: &Value) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(path.parent().ok_or("同步目录无效")?)?;
    let tmp = path.with_extension(format!(
        "{}-{}-{}.part",
        std::process::id(),
        crate::now(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut f = fs::File::create_new(&tmp)?;
    let result = (|| -> Result<()> {
        serde_json::to_writer(&mut f, v)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
fn set(v: &mut Value, path: &str, x: Value) {
    let key = &path[1..];
    if let Some((a, b)) = key.split_once('/') {
        if !v[a].is_object() {
            v[a] = json!({});
        }
        v[a][b] = x;
    } else {
        v[key] = x;
    }
}
fn shared(s: &Settings) -> Result<Value> {
    let all = serde_json::to_value(s)?;
    let mut v = json!({});
    for p in PATHS {
        set(&mut v, p, all.pointer(p).ok_or("缺少刷图字段")?.clone());
    }
    Ok(v)
}
fn allowed(path: &str, x: &Value, current: &Value) -> bool {
    match path {
        "/overlay/layout" => matches!(
            x.as_str(),
            Some("slim" | "compact" | "standard" | "detailed" | "rail" | "big")
        ),
        "/overlay/theme" => matches!(x.as_str(), Some("dark" | "market" | "cute" | "maple")),
        "/overlay/fields" => x.as_array().is_some_and(|v| {
            v.len() <= 32 && v.iter().all(|f| f.as_str().is_some_and(|s| s.len() <= 32))
        }),
        "/exclude_used" | "/exclude_loot" => x.as_array().is_some_and(|v| {
            v.len() <= 100
                && v.iter()
                    .all(|n| n.as_u64().is_some_and(|n| (1..=9999999).contains(&n)))
        }),
        _ if current.is_boolean() => x.is_boolean(),
        _ if current.is_string() => x.is_string(),
        _ => x.is_number(),
    }
}
// Account wins on a first meeting, version reset or conflict. Unknown remote
// keys survive writes. Never deserialize the server object as local settings.
fn merge(local: &Settings, state: &Value, answer: &Value) -> Result<(Settings, Value)> {
    let mut next = serde_json::to_value(local)?;
    let mut remote = match &answer["value"] {
        Value::Null => json!({}),
        Value::Object(_) => answer["value"].clone(),
        _ => return Err("账号设置格式无效".into()),
    };
    let version = answer["version"].as_u64().ok_or("缺少账号设置版本")?;
    let base = state["version"]
        .as_u64()
        .filter(|v| *v <= version)
        .map(|_| &state["base"]);
    for path in PATHS {
        let here = next.pointer(path).ok_or("本机刷图字段无效")?;
        let prior = base.and_then(|v| v.pointer(path));
        match remote.pointer(path) {
            Some(theirs) if !allowed(path, theirs, here) => continue,
            Some(theirs) if prior != Some(theirs) || here == theirs => {
                let theirs = theirs.clone();
                set(&mut next, path, theirs);
            }
            _ => set(&mut remote, path, here.clone()),
        }
    }
    Ok((Settings::parse(&next.to_string())?, remote))
}
struct Login {
    account: String,
    dir: PathBuf,
    since: f64,
    recent: Mutex<std::collections::VecDeque<[u8; 32]>>,
}
impl Login {
    // A late HTTP reply must not mutate the new user's profile. Recheck the
    // device file even if the UI logout is still waiting on its network call.
    fn matches_device(&self, home: &Path) -> bool {
        crate::account::Record::read(home)
            .is_ok_and(|r| r.is_some_and(|r| r.account.id == self.account))
    }
    fn enqueue(&self, run: &Value) -> Result<()> {
        let hash: [u8; 32] = Sha256::digest(serde_json::to_vec(run)?).into();
        let mut recent = self.recent.lock().unwrap();
        if !recent.contains(&hash) {
            queue(&self.dir, run)?;
            recent.push_back(hash);
            if recent.len() > 500 {
                recent.pop_front();
            }
        }
        Ok(())
    }
}
struct Update {
    login: Arc<Login>,
    before: Arc<Settings>,
    next: Settings,
    state: Value,
}
static OWNER: Mutex<Option<Arc<Login>>> = Mutex::new(None);
static PENDING: Mutex<Option<Update>> = Mutex::new(None);
fn current(login: &Arc<Login>) -> bool {
    OWNER
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|v| Arc::ptr_eq(v, login))
}
// Executed by the window thread so local edits cannot race a remote write.
pub fn apply_pending() -> bool {
    let Some(u) = PENDING.lock().unwrap().take() else {
        return false;
    };
    let owner = OWNER.lock().unwrap();
    if !owner.as_ref().is_some_and(|v| Arc::ptr_eq(&u.login, v))
        || !Arc::ptr_eq(&settings::current(), &u.before)
        || !crate::home().is_ok_and(|dir| u.login.matches_device(&dir))
    {
        return false;
    }
    if u.next.save().is_err() {
        return false;
    }
    let _ = write(&u.login.dir.join("prefs.json"), &u.state);
    true
}
fn preferences(
    login: &Arc<Login>,
    before: &Arc<Settings>,
    post: &mut impl FnMut(&str, Value) -> Result<Value>,
) -> Result<bool> {
    let path = login.dir.join("prefs.json");
    let saved = if path.try_exists()? {
        crate::sync::read(&path)?
    } else {
        Value::Null
    };
    let mut answer = post(SETTINGS, json!({}))?;
    if answer["linked"] != true {
        return Ok(false);
    }
    let (mut next, remote) = merge(before, &saved, &answer)?;
    if remote != answer["value"] {
        if serde_json::to_vec(&remote)?.len() > 8192 {
            return Err("账号设置超出上限".into());
        }
        answer = post(
            SETTINGS,
            json!({"value":remote,"version":answer["version"]}),
        )?;
        if answer["linked"] != true || answer["value"] != remote {
            return Ok(false);
        }
        // Revalidate a confirmed server reply before recording agreement.
        next = merge(before, &Value::Null, &answer)?.0;
    }
    let agreed = shared(&next)?;
    let state = json!({"version":answer["version"],"base":agreed});
    if current(login) && Arc::ptr_eq(before, &settings::current()) {
        if agreed != shared(before)? {
            *PENDING.lock().unwrap() = Some(Update {
                login: login.clone(),
                before: before.clone(),
                next,
                state,
            });
        } else if state != saved {
            write(&path, &state)?;
        }
    }
    Ok(true)
}

// Private account history uses the same allowlist as explicit sharing, plus
// derived private metrics. Never include pets, raw bytes, screen data or names
// from third-party characters. Only first-party live snapshots enter this path.
fn clean(run: &Value, since: f64) -> Option<Value> {
    let id = run["id"].as_str()?;
    if id.len() != 32
        || !id.bytes().all(|c| c.is_ascii_hexdigit())
        || run["started_at"].as_f64()? < since
        || run["active_seconds"].as_f64()? < 0.
    {
        return None;
    }
    let mut v = services::summary(run, true, true);
    for k in [
        "exp_bridged",
        "exp_per_hour_5m",
        "exp_per_hour_1m",
        "percent_per_hour",
        "eta_seconds",
        "pause_reason",
        "pet_used",
        "hp",
        "mp",
        "hp_max",
        "mp_max",
    ] {
        if let Some(n) = run.get(k).filter(|n| !n.is_object() && !n.is_array()) {
            v[k] = n.clone();
        }
    }
    Some(v)
}
fn queue(dir: &Path, run: &Value) -> Result<()> {
    let hash = hex::encode(Sha256::digest(serde_json::to_vec(run)?));
    let file = dir.join("outbox").join(format!("{hash}.json"));
    if !file.try_exists()? {
        write(&file, run)?;
    }
    Ok(())
}
pub fn finished(s: &Stats) -> Result<()> {
    if !s.rules.upload || !settings::current().upload || s.runs.is_empty() {
        return Ok(());
    }
    let Some(login) = OWNER.lock().unwrap().clone() else {
        return Ok(());
    };
    let book = crate::prices::Book::load();
    for seg in &s.runs {
        let row = crate::details::row(seg, s, &book, "ended", None, seg.last);
        if let Some(run) = clean(&row, login.since) {
            login.enqueue(&run)?;
        }
    }
    Ok(())
}
fn drain(dir: &Path, post: &mut impl FnMut(&str, Value) -> Result<Value>) -> Result<()> {
    let folder = dir.join("outbox");
    if !folder.try_exists()? {
        return Ok(());
    }
    let mut paths = folder
        .read_dir()?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect::<Vec<_>>();
    paths.sort_by_cached_key(|p| p.metadata().and_then(|m| m.modified()).ok());
    for file in paths.into_iter().take(20) {
        let run = match crate::sync::read(&file) {
            Ok(raw) => clean(&raw, 0.),
            Err(e) if e.downcast_ref::<std::io::Error>().is_some() => return Err(e),
            Err(_) => None,
        };
        let result = if let Some(run) = run.filter(|r| r["status"] == "ended") {
            let body = json!({"run":run});
            if serde_json::to_vec(&body)?.len() <= MAX_RUN {
                post(RUN, body)
            } else {
                Err("HTTP 400".into())
            }
        } else {
            Err("HTTP 400".into())
        };
        match result {
            Ok(a) if a["ok"] == true => fs::remove_file(file)?,
            Err(e) if e.to_string() == "HTTP 400" => {
                fs::rename(&file, file.with_extension("rejected"))?
            }
            Err(e) => return Err(e),
            _ => return Err("场次未确认".into()),
        }
    }
    Ok(())
}
#[derive(Default)]
struct Feed {
    last: Option<(Vec<u8>, Instant)>,
}
impl Feed {
    fn send(
        &mut self,
        login: &Login,
        data: &Value,
        now: Instant,
        post: &mut impl FnMut(&str, Value) -> Result<Value>,
    ) -> Result<()> {
        for run in data["finished"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| v["status"] == "ended")
        {
            if let Some(v) = clean(run, login.since) {
                login.enqueue(&v)?;
            }
        }
        let mut runs = data["runs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| matches!(r["status"].as_str(), Some("active" | "paused")))
            .filter_map(|v| clean(v, login.since))
            .take(4)
            .collect::<Vec<_>>();
        while serde_json::to_vec(&runs)?.len() + 9 > MAX_RUN * 2 {
            runs.pop();
        }
        let body = json!({"runs":runs});
        let digest = Sha256::digest(serde_json::to_vec(&body)?).to_vec();
        if self.last.as_ref().is_some_and(|(old, at)| {
            *old == digest && (runs.is_empty() || now.duration_since(*at) < Duration::from_secs(45))
        }) {
            return Ok(());
        }
        if post(LIVE, body)?["ok"] == true {
            self.last = Some((digest, now));
        }
        Ok(())
    }
}
#[derive(Default)]
pub struct Worker {
    login: Option<Arc<Login>>,
    task: Option<std::thread::JoinHandle<()>>,
}
impl Worker {
    fn stop(&mut self) {
        if let Some(last) = self.login.take() {
            let mut owner = OWNER.lock().unwrap();
            if owner.as_ref().is_some_and(|v| Arc::ptr_eq(v, &last)) {
                *owner = None;
            }
        }
        self.task = None;
    }
    pub fn tick(&mut self, account: Option<&str>) {
        if self.login.as_ref().map(|l| l.account.as_str()) == account
            && self.task.as_ref().is_none_or(|h| !h.is_finished())
        {
            return;
        }
        self.stop();
        if cfg!(test) {
            return;
        }
        let Some(id) = account else {
            return;
        };
        let Ok(home) = crate::home() else {
            return;
        };
        let dir = home
            .join("grind-account")
            .join(hex::encode(Sha256::digest(id.as_bytes())));
        let login = Arc::new(Login {
            account: id.to_owned(),
            dir,
            since: crate::now(),
            recent: Default::default(),
        });
        *OWNER.lock().unwrap() = Some(login.clone());
        self.login = Some(login.clone());
        self.task = std::thread::Builder::new()
            .name("account-grind".into())
            .spawn(move || worker(login, home))
            .ok();
        if self.task.is_none() {
            self.stop();
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}
fn worker(login: Arc<Login>, home: PathBuf) {
    let mut feed = Feed::default();
    let mut before = settings::current();
    let mut check = Instant::now();
    let mut live = check;
    let mut history = check;
    let mut linked = false;
    while current(&login) {
        let now = Instant::now();
        let s = settings::current();
        if !Arc::ptr_eq(&s, &before) {
            before = s.clone();
            check = now;
        }
        if now >= check || (linked && s.upload && (now >= live || now >= history)) {
            let token = identity::load(&home.join("member.json"));
            let mut post = |path: &str, body: Value| -> Result<Value> {
                if !current(&login)
                    || !login.matches_device(&home)
                    || (path != SETTINGS && !settings::current().upload)
                {
                    return Err("账号同步已停止".into());
                }
                cloud::api(
                    path,
                    Some(token.as_ref().map_err(|_| "未读取采集身份")?),
                    Some(body),
                )
            };
            if now >= check {
                check = now + Duration::from_secs(60);
                match preferences(&login, &before, &mut post) {
                    Ok(v) => linked = v,
                    Err(e) if e.to_string() == "HTTP 409" => {
                        check = now + Duration::from_secs(2);
                        linked = false;
                    }
                    Err(_) => linked = false,
                }
            }
            if linked && s.upload {
                if now >= live {
                    live = now + Duration::from_secs(10);
                    let view = desktop::grind_live();
                    let data = view
                        .as_deref()
                        .filter(|v| {
                            (0.0..=15.).contains(
                                &(crate::now() - v["alive_at"].as_f64().unwrap_or_default()),
                            )
                        })
                        .unwrap_or(&Value::Null);
                    let _ = feed.send(&login, data, now, &mut post);
                }
                if now >= history {
                    history = now + Duration::from_secs(60);
                    let _ = drain(&login.dir, &mut post);
                }
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Value {
        json!({"id":"a".repeat(32),"started_at":15.0,"active_seconds":60.0,
         "status":"active","character":{"name":"示例","key":"private"},
         "pets":[{"name":"private"}],"recent":["private"],"bytes":"private","net":5.0,
         "loot":[{"item_id":123,"owner":"private"}]})
    }
    #[test]
    fn shared_fields_have_three_way_merge_and_no_input_controls() -> Result<()> {
        let mut local = Settings::default();
        local.overlay.x = Some(123);
        local.record_frames = false;
        let mut reply = json!({"linked":true,"version":5,"value":{
            "start_events":7,"performance":{"per_hour":12.0,"future":99},
            "overlay":{"theme":"cute","x":456,"mouse_through":true},
            "auto_buff":true,"auto_potion":true,"record_frames":true,"future":"ignore",
            "sweep":{"allow_web_start":true},"hp_warn":"malformed"
        }});
        let (mut first, remote) = merge(&local, &Value::Null, &reply)?;
        assert_eq!(first.start_events, 7);
        assert!(first.hp_warn);
        assert_eq!(first.overlay.x, Some(123));
        assert_eq!(first.overlay.theme, "cute");
        assert_eq!(first.overlay.mouse_through, local.overlay.mouse_through);
        assert!(!first.auto_buff && !first.auto_potion && !first.record_frames);
        assert_eq!(first.sweep, local.sweep);
        assert_eq!(remote["performance"]["future"], 99);
        let agreed = shared(&first)?;
        assert!(
            agreed.get("sweep").is_none()
                && agreed.get("hotkeys").is_none()
                && agreed.get("upload").is_none()
        );
        assert!(agreed["overlay"].get("x").is_none());
        let saved = json!({"version":5,"base":agreed});
        first.start_events = 10;
        first.overlay.theme = "market".into();
        reply["value"]["overlay"]["theme"] = json!("maple");
        let (merged, upload) = merge(&first, &saved, &reply)?;
        assert_eq!(merged.start_events, 10);
        assert_eq!(upload["start_events"], 10);
        assert_eq!(merged.overlay.theme, "maple");
        reply["version"] = json!(1);
        assert_eq!(merge(&first, &saved, &reply)?.0.start_events, 7);
        Ok(())
    }
    #[test]
    fn live_rate_limit_clear_and_stale_identity() -> Result<()> {
        let mut feed = Feed::default();
        let login = Login {
            account: "fake".into(),
            dir: PathBuf::new(),
            since: 10.,
            recent: Default::default(),
        };
        let mut sent = vec![];
        let start = Instant::now();
        let data = json!({"runs":vec![sample();5]});
        for t in [0, 10, 45, 55, 65] {
            let state = if t >= 55 { &Value::Null } else { &data };
            feed.send(
                &login,
                state,
                start + Duration::from_secs(t),
                &mut |path, v| {
                    assert_eq!(path, LIVE);
                    assert!(!v.to_string().contains("private"));
                    sent.push(v["runs"].as_array().unwrap().len());
                    Ok(json!({"ok":true}))
                },
            )?;
        }
        assert_eq!(sent, [4, 4, 0]);
        assert!(clean(&sample(), 16.).is_none());
        Ok(())
    }
    #[test]
    fn offline_queue_retries_once_and_skips_rejected() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "onebanana-grind-{}-{}",
            std::process::id(),
            crate::now()
        ));
        fs::create_dir(&dir)?;
        let mut row = sample();
        row["status"] = json!("ended");
        row["ended_at"] = json!(75.);
        let clean = clean(&row, 10.).unwrap();
        queue(&dir, &clean)?;
        queue(&dir, &clean)?;
        assert!(drain(&dir, &mut |_, _| Err("HTTP 503".into())).is_err());
        let mut sent = 0;
        for _ in 0..2 {
            drain(&dir, &mut |route, v| {
                assert_eq!(route, RUN);
                assert_eq!(v["run"], clean);
                assert!(!v.to_string().contains("private"));
                sent += 1;
                Ok(json!({"ok":true}))
            })?;
        }
        assert_eq!(sent, 1);
        queue(&dir, &clean)?;
        drain(&dir, &mut |_, _| Err("HTTP 400".into()))?;
        drain(&dir, &mut |_, _| panic!("rejected item retried"))?;
        let hash = hex::encode(Sha256::digest(serde_json::to_vec(&clean)?));
        fs::remove_file(dir.join("outbox").join(format!("{hash}.rejected")))?;
        fs::remove_dir(dir.join("outbox"))?;
        fs::remove_dir(dir)?;
        Ok(())
    }
    #[test]
    fn stale_responses_cannot_apply_after_logout() {
        let login = Arc::new(Login {
            account: "offline".into(),
            dir: PathBuf::new(),
            since: 0.,
            recent: Default::default(),
        });
        let mut worker = Worker {
            login: Some(login.clone()),
            task: None,
        };
        *OWNER.lock().unwrap() = Some(login.clone());
        assert!(current(&login));
        worker.tick(None);
        assert!(!current(&login));
    }
    #[test]
    fn protocol_routes_post_only() {
        for path in [LIVE, RUN, SETTINGS] {
            assert!(cloud::route(path, true));
            assert!(!cloud::route(path, false));
        }
    }
}
