//! Short-lived, explicitly authorized application diagnostics.
//! These are exact request names. No interpreter, files, subprocesses or arguments.
use crate::{account::identifier, cloud, now, Result};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{Foundation::HWND, UI::Input::KeyboardAndMouse::*};
struct Session {
    expires: Instant,
    wall: f64,
    stop: AtomicBool,
    status: Mutex<Value>,
}
impl Session {
    fn new() -> Self {
        let wall = now() + 900.;
        Self {
            expires: Instant::now() + Duration::from_secs(900),
            wall,
            stop: AtomicBool::new(false),
            status: Mutex::new(
                json!({"active":true,"expires_at":wall,"session":"","message":"正在建立只读诊断会话","command":""}),
            ),
        }
    }
    fn active(&self) -> bool {
        !self.stop.load(Ordering::Acquire) && Instant::now() < self.expires && now() < self.wall
    }
    fn end(&self) {
        self.stop.store(true, Ordering::Release)
    }
    fn run(&self, mut request: impl FnMut(Value) -> Result<Value>, wait: impl Fn()) -> Result<()> {
        if !self.active() {
            return Ok(());
        }
        let a = request(json!({"action":"open"}))?;
        let id = a["session"]
            .as_str()
            .filter(|s| identifier(s))
            .ok_or("无效会话")?;
        let expires = a["expires_at"].as_f64().unwrap_or(self.wall).min(self.wall);
        let current = || self.active() && now() < expires;
        let result = (|| -> Result<()> {
            let mut seen = HashSet::new();
            while current() {
                *self.status.lock().unwrap() = json!({"active":true,"expires_at":expires,"session":id,"message":"仅允许 OneBanana 只读诊断，按 F9 停止","command":""});
                let p = request(json!({"action":"poll","session":id}))?;
                if !current() || p["active"] != true {
                    break;
                }
                let c = &p["command"];
                if !c.is_null() {
                    let key = c["id"]
                        .as_str()
                        .filter(|s| identifier(s))
                        .ok_or("无效请求编号")?;
                    if seen.len() >= 32 || !seen.insert(key.to_owned()) {
                        return Err("重复或超量请求".into());
                    }
                    // Match collector_remote_debug.py's byte limit before
                    // resolving the local read-only operation. Never dispatch
                    // untyped, oversized or arbitrary commands.
                    let operation = c["script"]
                        .as_str()
                        .filter(|s| s.len() <= 8192)
                        .ok_or("无效调试请求")?;
                    let (label, code, output) = response(operation);
                    self.status.lock().unwrap()["command"] = label.into();
                    if !current() {
                        break;
                    }
                    let a = request(
                        json!({"action":"result","session":id,"command":key,"exit_code":code,"output":output}),
                    )?;
                    if a["active"] != true || a["ack"] != key {
                        break;
                    }
                }
                if current() {
                    wait()
                }
            }
            Ok(())
        })();
        self.end();
        let _ = request(json!({"action":"close","session":id}));
        result
    }
}
fn response(name: &str) -> (&'static str, i32, String) {
    match name{
   "OneBanana.Version"=>("OneBanana.Version",0,env!("CARGO_PKG_VERSION").into()),
   "OneBanana.Health"=>("OneBanana.Health",0,json!({"version":env!("CARGO_PKG_VERSION"),"replay":crate::REPLAY_VERSION,"runtime":"Rust","mode":"read-only"}).to_string()),
   "OneBanana.Capture"=>("OneBanana.Capture",0,crate::desktop::counters().to_string()),
   _=>("已拒绝不支持的操作",1,"Read-only diagnostics: OneBanana.Version, OneBanana.Health, OneBanana.Capture".into())
 }
}
struct Local {
    session: Arc<Session>,
    last: Value,
    started: bool,
}
thread_local! {static LOCAL:RefCell<Option<Local>>=const{RefCell::new(None)};}
pub fn active() -> bool {
    LOCAL.with_borrow(|s| s.is_some())
}
pub fn status() -> Value {
    LOCAL.with_borrow(|s| {
        s.as_ref()
            .map(|l| l.session.status.lock().unwrap().clone())
            .unwrap_or_else(
                || json!({"active":false,"expires_at":0,"message":"","session":"","command":""}),
            )
    })
}
pub unsafe fn start(h: HWND, v: &Value) -> Result<()> {
    if v != "allow-readonly-diagnostics-15-minutes" || active() {
        return Err("请确认本次调试授权".into());
    }
    if let Some(job) = crate::ui::job() {
        if !matches!(job, 1 | 9 | 10 | 14) {
            return Err("请先结束当前任务".into());
        }
        crate::ui::action(h, 7);
    }
    LOCAL.set(Some(Local {
        session: Arc::new(Session::new()),
        last: Value::Null,
        started: false,
    }));
    Ok(())
}
pub unsafe fn stop(h: HWND) {
    if let Some(l) = LOCAL.take() {
        l.session.end();
        if l.started {
            UnregisterHotKey(h, 25);
        }
    }
}
pub unsafe fn tick(h: HWND) -> bool {
    let mut done = false;
    let changed = LOCAL.with_borrow_mut(|slot| {
        let Some(l) = slot else { return false };
        if !l.session.active() {
            done = true;
            return true;
        }
        if !l.started && crate::ui::job().is_none() {
            if RegisterHotKey(h, 25, MOD_NOREPEAT, VK_F9.into()) == 0 {
                crate::desktop::notice("F9 已被占用，未开启远程诊断");
                done = true;
                return true;
            }
            l.started = true;
            let s = l.session.clone();
            if std::thread::Builder::new()
                .name("diagnostics".into())
                .spawn(move || {
                    let _ = diagnose(&s);
                    s.end()
                })
                .is_err()
            {
                done = true;
                return true;
            }
        }
        let state = l.session.status.lock().unwrap().clone();
        if l.last == state {
            return false;
        }
        l.last = state;
        true
    });
    if done {
        stop(h);
        crate::desktop::notice("只读诊断已结束")
    }
    changed
}
fn diagnose(s: &Session) -> Result<()> {
    if !s.active() {
        return Ok(());
    }
    let path = crate::home()?.join("member.json");
    if !path.exists() {
        crate::identity::register()?;
    }
    let member = crate::identity::load(&path)?;
    s.run(
        |body| cloud::api(cloud::DEBUG, Some(&member), Some(body)),
        || {
            for _ in 0..20 {
                if !s.active() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100))
            }
        },
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scoped_and_one_shot() {
        let s = Session::new();
        let mut replies = 0;
        let mut closed = false;
        let r = s.run(
            |b| {
                Ok(match b["action"].as_str().unwrap() {
                    "open" => json!({"session":"s"}),
                    "poll" => {
                        json!({"active":true,"command":{"id":"test","script":"OneBanana.Health"}})
                    }
                    "result" => {
                        replies += 1;
                        assert_eq!(b["exit_code"], 0);
                        json!({"active":true,"ack":"test"})
                    }
                    "close" => {
                        closed = true;
                        Value::Null
                    }
                    _ => panic!(),
                })
            },
            || {},
        );
        assert!(r.is_err());
        assert!(closed);
        assert_eq!(replies, 1);
        assert!(!s.active());
        assert_eq!(response("OneBanana.Health\nother").1, 1);
        assert_eq!(response("OneBanana.Version").1, 0);
    }
    #[test]
    fn malformed_requests_and_lost_connections_revoke_without_sending_a_result() {
        for command in [Value::Null, json!(123), json!("项".repeat(3000))] {
            let s = Session::new();
            let mut calls = vec![];
            let result = s.run(
                |body| {
                    let action = body["action"].as_str().unwrap();
                    calls.push(action.to_owned());
                    match action {
                        "open" => Ok(json!({"session":"s"})),
                        "poll" if command.is_null() => Err("offline".into()),
                        "poll" => Ok(json!({"active":true,"command":{"id":"a","script":command}})),
                        "close" => Ok(Value::Null),
                        _ => panic!(),
                    }
                },
                || panic!(),
            );
            assert!(result.is_err());
            assert!(!s.active());
            assert_eq!(calls, ["open", "poll", "close"]);
        }
    }
    #[test]
    fn stop_in_flight_blocks_result() -> Result<()> {
        let s = Session::new();
        s.run(
            |b| {
                Ok(match b["action"].as_str().unwrap() {
                    "open" => json!({"session":"s"}),
                    "poll" => {
                        s.end();
                        json!({"active":true,"command":{"id":"test","script":"OneBanana.Version"}})
                    }
                    "close" => Value::Null,
                    _ => panic!(),
                })
            },
            || panic!(),
        )?;
        s.run(|_| panic!(), || panic!())
    }
}
