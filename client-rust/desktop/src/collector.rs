//! The desktop owns the lifetime of native capture. A scan borrows only the
//! observations of its selected game process and never restarts a TCP decoder.
use crate::{route::Feed, Result};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{sync_channel, Receiver, SyncSender},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Feeds {
    routes: Mutex<HashMap<u32, Arc<Feed>>>,
    available: AtomicBool,
    health: Mutex<Option<(&'static str, Instant)>>,
    pub(crate) handoff: AtomicBool,
}
impl Feeds {
    pub fn health(
        &self,
        connected: bool,
        inbound: bool,
        elapsed: Duration,
        decoding: bool,
        shops: bool,
    ) {
        let status = if decoding {
            if shops {
                "capturing"
            } else {
                "connected"
            }
        } else if !connected {
            "no_game"
        } else if inbound {
            "handshake"
        } else if elapsed >= Duration::from_secs(15) {
            "no_inbound"
        } else {
            "waiting"
        };
        *self.health.lock().unwrap() = Some((status, Instant::now()));
    }
    fn status(&self, now: Instant) -> &'static str {
        match *self.health.lock().unwrap() {
            Some((_, t)) if now.saturating_duration_since(t) >= Duration::from_secs(10) => {
                "offline"
            }
            Some((status, _)) => status,
            None => "connecting",
        }
    }
    pub fn get(&self, pid: u32) -> Arc<Feed> {
        self.routes.lock().unwrap().entry(pid).or_default().clone()
    }
    pub fn refresh(&self, games: &HashSet<u32>, connected: &HashSet<u32>) {
        let mut feeds = self.routes.lock().unwrap();
        feeds.retain(|pid, feed| games.contains(pid) || Arc::strong_count(feed) > 1);
        for pid in games {
            feeds.entry(*pid).or_default();
        }
        for (pid, feed) in feeds.iter() {
            let mut track = feed.lock().unwrap();
            track.listening = games.contains(pid);
            track.connected = connected.contains(pid);
        }
    }
    pub fn source(&self, available: bool) {
        if available {
            self.available.store(true, Ordering::Release);
        } else if self.available.load(Ordering::Acquire) {
            self.fault();
        }
    }
    fn fault(&self) {
        self.available.store(false, Ordering::Release);
        *self.health.lock().unwrap() = None;
        // Existing borrowers see the fault. A later recovery must start with
        // a fresh position and no inherited route, key state or shop.
        for (_, feed) in self.routes.lock().unwrap().drain() {
            let mut track = feed.lock().unwrap_or_else(|e| e.into_inner());
            track.listening = false;
            track.connected = false;
            track.fault = true;
        }
    }
}

struct Worker {
    feeds: Arc<Feeds>,
    control: SyncSender<&'static str>,
    stop: Arc<AtomicBool>,
    alerts: Receiver<&'static str>,
    handle: JoinHandle<bool>,
}
impl Worker {
    fn active(&self) -> bool {
        self.feeds.available.load(Ordering::Acquire) && !self.handle.is_finished()
    }
    fn start() -> Result<Self> {
        let feeds = Arc::new(Feeds::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (control, rx) = sync_channel(16);
        let (tx, alerts) = sync_channel(4);
        let exit = stop.clone();
        let data = feeds.clone();
        let handle = std::thread::Builder::new()
            .name("desktop-capture".into())
            .spawn(move || {
                let mut last = None;
                let result = crate::sync::outbox().and_then(|dir| {
                    crate::live::capture(
                        u64::MAX,
                        &dir,
                        |text| {
                            let msg = if text.contains("本机录像已停止") {
                                Some("本机录像已停止，请检查磁盘空间")
                            } else {
                                None
                            };
                            if let Some(value) = msg.filter(|_| msg != last) {
                                let _ = tx.try_send(value);
                            }
                            last = msg;
                            !exit.load(Ordering::Acquire)
                        },
                        Some(rx),
                        Some(&data),
                    )
                });
                data.fault();
                result.is_ok()
            })?;
        Ok(Self {
            feeds,
            control,
            stop,
            alerts,
            handle,
        })
    }
    fn finish(self) -> bool {
        self.stop.store(true, Ordering::Release);
        let ok = self.handle.join().unwrap_or(false);
        if !ok {
            self.feeds.fault()
        }
        ok
    }
}
#[derive(Default)]
struct Desktop {
    worker: Option<Worker>,
    retry: Option<Instant>,
    warning: Option<&'static str>,
    was_ready: bool,
    last_status: Option<Instant>,
}
thread_local! {static CAPTURE:RefCell<Desktop>=RefCell::new(Desktop::default());}
pub fn active() -> bool {
    CAPTURE.with_borrow(|c| c.worker.as_ref().is_some_and(Worker::active))
}
pub fn status() -> Option<&'static str> {
    CAPTURE.with_borrow(|c| {
        c.worker
            .as_ref()
            .filter(|w| w.active())
            .map(|w| w.feeds.status(Instant::now()))
    })
}
pub fn control(action: &'static str) -> bool {
    CAPTURE.with_borrow(|c| {
        c.worker
            .as_ref()
            .is_some_and(|w| w.control.try_send(action).is_ok())
    })
}
pub fn route(pid: u32) -> Option<Arc<Feed>> {
    CAPTURE.with_borrow(|c| {
        c.worker
            .as_ref()
            .filter(|w| pid != 0 && w.active())
            .map(|w| w.feeds.get(pid))
    })
}
pub fn stop(updating: bool) {
    let desktop = CAPTURE.take();
    if let Some(message) = desktop.warning {
        crate::desktop::dismiss_notice(message);
    }
    let worker = desktop.worker;
    if let Some(w) = worker {
        w.feeds.handoff.store(updating, Ordering::Release);
        w.finish();
    }
}
// The UI timer is also the restart supervisor. Only a bounded status change
// crosses to the UI. Normal packet counts never enter the activity log.
pub fn tick() -> bool {
    let now = Instant::now();
    CAPTURE.with_borrow_mut(|c| {
        let mut changed = false;
        if c.worker.as_ref().is_some_and(|w| w.handle.is_finished()) {
            c.worker.take().unwrap().finish();
            c.retry = Some(now + Duration::from_secs(10));
            changed = true;
        }
        if c.worker.is_none() && c.retry.is_none_or(|end| now >= end) {
            c.worker = Worker::start().ok();
            c.retry = c.worker.is_none().then_some(now + Duration::from_secs(10));
            changed = true;
        }
        if let Some(w) = &c.worker {
            for msg in w.alerts.try_iter() {
                crate::desktop::notice(msg);
                changed = true;
            }
        }
        let ready = c.worker.as_ref().is_some_and(Worker::active);
        if ready {
            if let Some(message) = c.warning.take() {
                crate::desktop::dismiss_notice(message);
            }
        } else if c.warning.is_none() && (c.worker.is_none() || c.was_ready) {
            // SAFETY: query the token only. Never elevate or change policy.
            let admin = unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 };
            let message = offline_message(admin);
            crate::desktop::notice(message);
            c.warning = Some(message);
        }
        changed |= ready != c.was_ready;
        c.was_ready = ready;
        if c.last_status
            .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1))
        {
            c.last_status = Some(now);
            changed = true;
        }
        changed
    })
}

fn offline_message(admin: bool) -> &'static str {
    if admin {
        "采集未连接，正在重试"
    } else {
        "采集未连接，请以管理员身份启动 OneBanana"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capture_health_distinguishes_connection_and_verified_decoder() {
        let f = Feeds::default();
        for (conn, seen, secs, decoder, shops, expected) in [
            (false, false, 30, false, false, "no_game"),
            (true, false, 14, false, false, "waiting"),
            (true, false, 15, false, false, "no_inbound"),
            (true, true, 2, false, false, "handshake"),
            (true, true, 30, true, false, "connected"),
            (true, true, 30, true, true, "capturing"),
        ] {
            f.health(conn, seen, Duration::from_secs(secs), decoder, shops);
            assert_eq!(f.status(Instant::now()), expected);
        }
        assert_eq!(
            f.status(Instant::now() + Duration::from_secs(10)),
            "offline"
        );
    }
    #[test]
    fn source_loss_faults_active_route_and_recovery_needs_fresh_state() {
        let feeds = Feeds::default();
        assert!(!feeds.available.load(Ordering::Acquire));
        feeds.source(true);
        let before = feeds.get(123);
        before.lock().unwrap().shops = 12;
        feeds.source(false);
        assert!(before.lock().unwrap().fault);
        assert!(!feeds.available.load(Ordering::Acquire));
        feeds.source(true);
        let after = feeds.get(123);
        assert!(!Arc::ptr_eq(&before, &after));
        assert_eq!(after.lock().unwrap().shops, 0);
        assert!(!after.lock().unwrap().fault);
        assert!(offline_message(false).contains("管理员"));
        assert!(!offline_message(true).contains("管理员"));
    }
    #[test]
    fn scan_borrows_live_feed_for_only_its_game() {
        let f = Feeds::default();
        let af = f.get(20);
        let bf = f.get(21);
        f.refresh(&HashSet::from([20, 21]), &HashSet::from([21]));
        af.lock().unwrap().shops = 8;
        assert!(af.lock().unwrap().listening);
        assert!(!af.lock().unwrap().connected);
        assert!(bf.lock().unwrap().connected);
        assert_eq!(bf.lock().unwrap().shops, 0);
        drop(af);
        f.refresh(&HashSet::from([20]), &HashSet::from([20]));
        assert_eq!(f.get(20).lock().unwrap().shops, 8);
        assert!(!bf.lock().unwrap().listening);
        drop(bf);
        f.refresh(&HashSet::new(), &HashSet::new());
        assert!(f.routes.lock().unwrap().is_empty());
        let a = f.get(20);
        assert_eq!(a.lock().unwrap().shops, 0);
        f.fault();
        assert!(a.lock().unwrap().fault);
        assert!(!active());
    }
}
