//! A device event may invalidate cached data. It never contains a command
//! or an executable URL. Only topic bits cross the worker/UI boundary.
use crate::Result;
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};
const DATA: u8 = 1;
const DEVICES: u8 = 2;
const SWEEP: u8 = 4;
const ALL: u8 = DATA | DEVICES | SWEEP;
static WATCH: AtomicU8 = AtomicU8::new(0);
pub fn take() -> u8 {
    WATCH.swap(0, Ordering::AcqRel)
}
pub fn sse(bits: u8) -> String {
    // The bounded WebView response is one EventSource connection. The
    // unchanged user-data.js resets its reconnect delay only on hello.
    let mut body = String::from("event: hello\ndata: {}\n\n");
    for (bit, name) in [(DATA, "data"), (DEVICES, "devices"), (SWEEP, "sweep")] {
        if bits & bit != 0 {
            body.push_str(&format!("event: {name}\ndata: {{}}\n\n"))
        }
    }
    body
}
#[derive(Default)]
struct Parser {
    line: Vec<u8>,
    next: u8,
}
impl Parser {
    fn feed(&mut self, bytes: &[u8]) -> Result<u8> {
        let mut ready = 0;
        for &b in bytes {
            if b != b'\n' {
                if self.line.len() >= 65536 {
                    return Err("账号通知行过长".into());
                }
                self.line.push(b);
                continue;
            }
            let line = self.line.strip_suffix(b"\r").unwrap_or(&self.line);
            if line.is_empty() {
                ready |= std::mem::take(&mut self.next)
            } else if let Some(name) = line.strip_prefix(b"event:") {
                self.next = match name.trim_ascii() {
                    b"data" => DATA,
                    b"devices" => DEVICES,
                    b"sweep" => SWEEP,
                    b"hello" => ALL,
                    _ => 0,
                };
            }
            self.line.clear();
        }
        Ok(ready)
    }
}
#[derive(Default)]
pub struct Events {
    current: Option<String>,
    close: Option<mpsc::Sender<()>>,
    stop: Arc<AtomicBool>,
    ready: Arc<AtomicU8>,
}
impl Events {
    pub fn poll(&mut self, token: Option<&str>) -> bool {
        if token != self.current.as_deref() {
            self.stop.store(true, Ordering::Release);
            self.close.take();
            self.current = None;
            WATCH.store(0, Ordering::Release);
            let Some(t) = token else { return false };
            self.stop = Arc::default();
            self.ready = Arc::default();
            let (stop, ready, key) = (self.stop.clone(), self.ready.clone(), t.to_string());
            let (tx, rx) = mpsc::channel();
            if std::thread::Builder::new()
                .name("device-events".into())
                .spawn(move || {
                    let mut delay = 1;
                    while !stop.load(Ordering::Acquire) {
                        let mut p = Parser::default();
                        let result = crate::sync::account_stream(&key, |bytes| {
                            if stop.load(Ordering::Acquire) {
                                return Ok(false);
                            }
                            let topics = p.feed(bytes)?;
                            if topics != 0 {
                                ready.fetch_or(topics, Ordering::Release);
                                delay = 1;
                            }
                            Ok(true)
                        });
                        if result.is_err_and(|e| e.to_string() == "HTTP 401") {
                            // The owning client verifies revocation through its normal account API.
                            ready.fetch_or(ALL, Ordering::Release);
                            break;
                        }
                        if rx.recv_timeout(Duration::from_secs(delay))
                            != Err(mpsc::RecvTimeoutError::Timeout)
                        {
                            break;
                        }
                        delay = (delay * 2).min(30);
                    }
                })
                .is_ok()
            {
                self.close = Some(tx);
                self.current = Some(t.to_string());
            }
            return false;
        }
        if token.is_none() {
            return false;
        }
        let bits = self.ready.swap(0, Ordering::AcqRel);
        WATCH.fetch_or(bits, Ordering::Release);
        bits & SWEEP != 0
    }
}
impl Drop for Events {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}
#[test]
fn framed_topics_only() -> Result<()> {
    let mut p = Parser::default();
    assert_eq!(p.feed(b"event: hel")?, 0);
    assert_eq!(p.feed(b"lo\r\ndata: private\r\n\r\n")?, ALL);
    assert_eq!(
        p.feed(b"event: sweep\n\nevent: devices\n\n")?,
        SWEEP | DEVICES
    );
    assert_eq!(p.feed(b"event: other\ndata: {\"path\":\"test\"}\n\n")?, 0);
    assert!(!sse(ALL).contains("private"));
    assert_eq!(sse(0), "event: hello\ndata: {}\n\n");
    assert!(sse(DEVICES).starts_with("event: hello\ndata: {}\n\nevent: devices"));
    assert_eq!(sse(DATA).matches("event: hello").count(), 1);
    assert!(p.feed(&vec![1; 65537]).is_err());
    Ok(())
}
