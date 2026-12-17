//! A lease applies only to its scanner thread. A stalled heartbeat cannot
//! extend local permission to emit input.
use crate::{channels::Tour, Result};
use serde_json::{json, Value};
use sha2::Digest;
use std::{
    cell::RefCell,
    sync::{
        atomic::{AtomicU8, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
pub const CLAIM: &str = "/api/v1/scanner/claim";
pub const BEAT: &str = "/api/v1/scanner/heartbeat";
pub const DONE: &str = "/api/v1/scanner/complete";
pub const RELEASE: &str = "/api/v1/scanner/release";
type Api = fn(&str, Option<&str>, Option<Value>) -> Result<Value>;
type Deadline = Arc<Mutex<Option<Instant>>>;
thread_local! {static GATE: RefCell<Option<Deadline>>=const{RefCell::new(None)};}
#[derive(Debug)]
pub struct Lost;
impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("房间任务已过期")
    }
}
impl std::error::Error for Lost {}
pub fn check() -> Result<()> {
    if GATE.with_borrow(|g| {
        g.as_ref()
            .is_some_and(|d| d.lock().unwrap().is_none_or(|end| end <= Instant::now()))
    }) {
        return Err(Lost.into());
    }
    Ok(())
}
fn deadline(start: Instant, a: &Value) -> Result<Instant> {
    let ttl = a["ttl_seconds"]
        .as_u64()
        .filter(|t| *t >= 20)
        .ok_or("任务有效期异常")?;
    let end = start + Duration::from_secs(15.min(ttl - 10));
    if end <= Instant::now() {
        return Err("房间任务已过期".into());
    }
    Ok(end)
}
fn round(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}
fn bind(a: &Value, saved: Option<Tour>) -> Result<Tour> {
    let room = a["room"]
        .as_u64()
        .filter(|n| (1..=20).contains(n))
        .ok_or("分配的洞号无效")? as u8;
    let id = a["round_id"]
        .as_str()
        .filter(|s| round(s))
        .ok_or("房间轮次无效")?;
    let mut t = saved
        .filter(|t| t.room == room && !t.complete && t.round_id.as_deref() == Some(id))
        .unwrap_or_default();
    t.room = room;
    t.round_id = Some(id.into());
    Ok(t)
}
struct Lease {
    body: Value,
    channel: Arc<AtomicU8>,
    cancel: mpsc::Sender<()>,
    worker: thread::JoinHandle<()>,
}
pub struct Session {
    token: Arc<String>,
    id: String,
    api: Api,
    active: Option<Lease>,
}
impl Session {
    pub fn open() -> Result<Self> {
        #[cfg(test)]
        if crate::sweep::simulation::active() {
            return Ok(Self {
                token: Arc::new("fixture".into()),
                id: "local".into(),
                api: crate::sweep::simulation::assignment,
                active: None,
            });
        }
        let p = crate::home()?.join("member.json");
        if !p.try_exists()? {
            crate::identity::register()?;
        }
        let id = hex::encode(sha2::Sha256::digest(crate::account::random()?.as_bytes()));
        Ok(Self {
            token: Arc::new(crate::identity::load(&p)?),
            id,
            api: crate::cloud::api,
            active: None,
        })
    }
    pub fn channel(&self, n: u8) {
        if let Some(l) = &self.active {
            l.channel.store(n, Ordering::Relaxed)
        }
    }
    pub fn claim(
        &mut self,
        saved: Option<Tour>,
        send: &mut impl FnMut(String) -> bool,
    ) -> Result<Tour> {
        if self.active.is_some() {
            return Err("已有房间任务".into());
        }
        let mut body = json!({"session_id":self.id});
        if let Some(t) = &saved {
            if let Some(r) = t.round_id.as_deref().filter(|v| round(v)) {
                body["resume_room"] = t.room.into();
                body["resume_round"] = r.into();
            }
        }
        let api = self.api;
        let mut failures = 0;
        loop {
            if !send("正在领取扫描房间".into()) {
                return Err("已停止".into());
            }
            let start = Instant::now();
            let response = match api(CLAIM, Some(&self.token), Some(body.clone())) {
                Ok(v) => {
                    failures = 0;
                    v
                }
                Err(e) if failures < 6 && transient(&e.to_string()) => {
                    failures += 1;
                    wait(
                        send,
                        if e.to_string() == "HTTP 409" {
                            5
                        } else {
                            failures.min(4)
                        },
                    )?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let a = response.get("assignment").ok_or("无效的任务响应")?;
            if a.is_null() {
                wait(
                    send,
                    response["retry_after_seconds"]
                        .as_u64()
                        .unwrap_or(5)
                        .clamp(1, 15),
                )?;
                continue;
            }
            let lease = a["lease_id"]
                .as_str()
                .filter(|s| (1..=64).contains(&s.len()))
                .ok_or("无效的任务编号")?;
            let b = json!({"session_id":self.id,"lease_id":lease});
            let result = (|| -> Result<Tour> {
                let tour = bind(a, saved)?;
                let end = Arc::new(Mutex::new(Some(deadline(start, a)?)));
                let channel = Arc::new(AtomicU8::new(tour.channel));
                let (tx, rx) = mpsc::channel();
                let (gate, token, ch, mut req) =
                    (end.clone(), self.token.clone(), channel.clone(), b.clone());
                let worker = thread::Builder::new()
                    .name("room-lease".into())
                    .spawn(move || {
                        let mut delay = Duration::from_secs(5);
                        let mut retries = 0;
                        while rx.recv_timeout(delay) == Err(mpsc::RecvTimeoutError::Timeout) {
                            let start = Instant::now();
                            if gate.lock().unwrap().is_none_or(|d| d <= start) {
                                break;
                            }
                            req["channel"] = ch.load(Ordering::Relaxed).into();
                            let result = api(BEAT, Some(&token), Some(req.clone()));
                            let mut until = gate.lock().unwrap();
                            if until.is_none_or(|d| d <= Instant::now()) {
                                break;
                            }
                            match result {
                                Ok(v) if v["ok"] == true => {
                                    *until = deadline(start, &v).ok();
                                    if until.is_none() {
                                        break;
                                    }
                                    delay = Duration::from_secs(5);
                                    retries = 0;
                                }
                                Err(e) if retries < 2 && !e.to_string().starts_with("HTTP ") => {
                                    retries += 1;
                                    delay = Duration::from_millis(250 * retries);
                                }
                                _ => {
                                    *until = None;
                                    break;
                                }
                            }
                        }
                    })?;
                self.active = Some(Lease {
                    body: b.clone(),
                    channel,
                    cancel: tx,
                    worker,
                });
                GATE.set(Some(end));
                Ok(tour)
            })();
            if result.is_err() {
                let _ = api(RELEASE, Some(&self.token), Some(b));
            }
            let tour = result?;
            if !send(format!("已领取 {} 洞", tour.room)) {
                return Err("已停止".into());
            }
            check()?;
            return Ok(tour);
        }
    }
    pub fn finish(&mut self, complete: bool) -> Result<()> {
        let Some(mut l) = self.active.take() else {
            return Ok(());
        };
        let _ = l.cancel.send(());
        let valid = l.worker.join().is_ok() && check().is_ok();
        GATE.set(None);
        l.body["channel"] = l.channel.load(Ordering::Relaxed).into();
        let path = if complete && valid { DONE } else { RELEASE };
        let result = (self.api)(path, Some(&self.token), Some(l.body));
        if complete && (!valid || result.as_ref().is_err_and(|e| e.to_string() == "HTTP 409")) {
            return Err(Lost.into());
        }
        let v = result?;
        if v["ok"] != true || complete && !valid {
            return Err("房间任务未确认完成".into());
        }
        Ok(())
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.finish(false);
    }
}
fn transient(e: &str) -> bool {
    !e.starts_with("HTTP ") || e == "HTTP 409" || e == "HTTP 429" || e.starts_with("HTTP 5")
}
fn wait(send: &mut impl FnMut(String) -> bool, secs: u64) -> Result<()> {
    for _ in 0..secs * 4 {
        if !send("正在等待可用房间".into()) {
            return Err("已停止".into());
        }
        thread::sleep(Duration::from_millis(250))
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    thread_local! {static EXPECTED:RefCell<&'static str>=const{RefCell::new(RELEASE)};}
    fn fake(path: &str, _: Option<&str>, body: Option<Value>) -> Result<Value> {
        let b = body.unwrap();
        assert_eq!(b["session_id"], "session");
        if path == CLAIM {
            return Ok(
                json!({"assignment":{"room":4,"round_id":"27","lease_id":"lease","ttl_seconds":30}}),
            );
        }
        assert_eq!(b["lease_id"], "lease");
        assert_eq!(b["channel"], 7);
        assert_eq!(path, EXPECTED.with_borrow(|s| *s));
        Ok(json!({"ok":true}))
    }
    #[test]
    #[ignore = "real-time local lease endurance test, no game or network"]
    fn room_lease_endurance() -> Result<()> {
        use std::sync::atomic::AtomicUsize;
        static HEARTBEATS: AtomicUsize = AtomicUsize::new(0);
        static DROPPED: AtomicUsize = AtomicUsize::new(0);
        static REVOKED: AtomicUsize = AtomicUsize::new(0);
        static COMPLETED: AtomicUsize = AtomicUsize::new(0);
        static RELEASED: AtomicUsize = AtomicUsize::new(0);
        let seconds = std::env::var("ONEBANANA_LEASE_SECONDS")
            .unwrap_or_else(|_| "120".into())
            .parse::<u64>()?;
        assert!((10..=86400).contains(&seconds));
        let started = Instant::now();
        let mut s = Session {
            token: Default::default(),
            id: "test-session".into(),
            active: None,
            api: |path, _, body| {
                let b = body.unwrap();
                assert_eq!(b["session_id"], "test-session");
                if path == CLAIM {
                    let n = COMPLETED.load(Ordering::Acquire);
                    return Ok(
                        json!({"assignment":{"room":1+n%20,"lease_id":"local-only","round_id":n.to_string(),"ttl_seconds":30}}),
                    );
                }
                assert_eq!(b["lease_id"], "local-only");
                assert!((1..=40).contains(&b["channel"].as_u64().unwrap()));
                match path {
                    BEAT => {
                        let n = HEARTBEATS.fetch_add(1, Ordering::AcqRel) + 1;
                        if n.is_multiple_of(37) {
                            REVOKED.fetch_add(1, Ordering::AcqRel);
                            return Err("HTTP 409".into());
                        }
                        if n.is_multiple_of(13) {
                            DROPPED.fetch_add(1, Ordering::AcqRel);
                            return Err("transient".into());
                        }
                    }
                    DONE => {
                        COMPLETED.fetch_add(1, Ordering::AcqRel);
                    }
                    RELEASE => {
                        RELEASED.fetch_add(1, Ordering::AcqRel);
                    }
                    _ => panic!("unexpected API"),
                }
                Ok(json!({"ok":true,"ttl_seconds":30}))
            },
        };
        let mut saved = None;
        let mut pauses = 0;
        let mut lost = 0;
        let mut next = 60;
        let mut phase = 0;
        while started.elapsed().as_secs() < seconds {
            let mut t = s.claim(saved.take(), &mut |_| true)?;
            assert_eq!(
                usize::from(t.room),
                1 + COMPLETED.load(Ordering::Acquire) % 20
            );
            let at = Instant::now();
            loop {
                let elapsed = started.elapsed().as_secs();
                if elapsed >= next || elapsed >= seconds {
                    eprintln!("lease elapsed={elapsed} beats={} dropped={} lost={lost} pauses={pauses} completed={} released={}",HEARTBEATS.load(Ordering::Acquire),DROPPED.load(Ordering::Acquire),COMPLETED.load(Ordering::Acquire),RELEASED.load(Ordering::Acquire));
                    next += 60;
                }
                if check().is_err() {
                    assert!(s.finish(true).is_err());
                    lost += 1;
                    saved = Some(t);
                    break;
                }
                if elapsed >= seconds || at.elapsed().as_secs() >= 65 {
                    let complete = phase % 3 != 0 && elapsed < seconds;
                    s.finish(complete)?;
                    if !complete {
                        pauses += 1;
                        saved = Some(t);
                    }
                    phase += 1;
                    break;
                }
                t.channel = 1 + ((elapsed / 3) % 40) as u8;
                s.channel(t.channel);
                thread::sleep(Duration::from_millis(250));
            }
        }
        assert_eq!(lost, REVOKED.load(Ordering::Acquire));
        assert_eq!(lost + pauses, RELEASED.load(Ordering::Acquire));
        assert!(HEARTBEATS.load(Ordering::Acquire) > 0);
        check()
    }
    #[test]
    fn round_and_room_must_both_match() -> Result<()> {
        let a = json!({"room":4,"round_id":"27"});
        let mut t = bind(&a, None)?;
        t.channel = 23;
        assert_eq!(bind(&a, Some(t.clone()))?.channel, 23);
        for (r, id) in [(4, "28"), (5, "27")] {
            assert_eq!(
                bind(&json!({"room":r,"round_id":id}), Some(t.clone()))?.channel,
                1
            );
        }
        assert!(bind(&json!({"room":21,"round_id":"28"}), None).is_err());
        Ok(())
    }
    #[test]
    fn heartbeat_conflict_stops_input_before_release() -> Result<()> {
        let mut s = Session {
            token: Default::default(),
            id: "session".into(),
            active: None,
            api: |path, t, b| {
                if path == BEAT {
                    assert_eq!(b.unwrap()["channel"], 7);
                    Err("HTTP 409".into())
                } else {
                    fake(path, t, b)
                }
            },
        };
        s.claim(None, &mut |_| true)?;
        s.channel(7);
        let start = Instant::now();
        while check().is_ok() && start.elapsed() < Duration::from_secs(8) {
            thread::sleep(Duration::from_millis(25));
        }
        assert!(check().unwrap_err().is::<Lost>());
        assert!(s.finish(true).unwrap_err().is::<Lost>());
        check()
    }
    #[test]
    fn complete_release_and_expiry() -> Result<()> {
        for mode in 0..3 {
            EXPECTED.set(if mode == 0 { DONE } else { RELEASE });
            let mut s = Session {
                token: Default::default(),
                id: "session".into(),
                api: fake,
                active: None,
            };
            s.claim(None, &mut |_| true)?;
            s.channel(7);
            check()?;
            match mode {
                0 => s.finish(true)?,
                1 => drop(s),
                _ => {
                    GATE.with_borrow(|g| *g.as_ref().unwrap().lock().unwrap() = None);
                    assert!(check().is_err());
                    assert!(s.finish(true).is_err());
                    check()?
                }
            }
        }
        assert!(deadline(
            Instant::now() - Duration::from_secs(16),
            &json!({"ttl_seconds":30})
        )
        .is_err());
        Ok(())
    }
}
