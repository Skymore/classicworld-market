//! Supervise only the GUI child launched by this copy of the client.
//! A scan permit lives in the launcher's private pipe. A normal close, pause,
//! stop, finished route or purchase never carries permission into another launch.
use crate::Result;
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::VecDeque,
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Selection {
    hwnd: usize,
    pid: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
enum State {
    #[default]
    Off,
    Scan(Selection),
    Stuck(Selection),
    Failed,
}
thread_local! {
    static RETRIES:std::cell::RefCell<VecDeque<Instant>>=const{std::cell::RefCell::new(VecDeque::new())};
    static MANAGED:Cell<bool>=const{Cell::new(false)};
    static PERMIT:Cell<Option<Selection>>=const{Cell::new(None)};
    static RESTART:Cell<State>=const{Cell::new(State::Off)};
    static BEAT:Cell<Option<Instant>>=const{Cell::new(None)};
}
fn report(state: State) {
    if MANAGED.get() {
        let _ = writeln!(
            std::io::stdout().lock(),
            "{}",
            serde_json::to_string(&state).unwrap()
        );
    }
}
// The WebView can still pump timers while a scanner blocks in an OS
// call. Measure actual step progress independently from the GUI heartbeat.
struct Step {
    at: Instant,
    abort: Option<Instant>,
    stop: Arc<AtomicBool>,
}
#[derive(PartialEq, Debug)]
enum Health {
    Running,
    Abort,
    Grace,
    Stuck,
}
impl Step {
    fn advance(&mut self, now: Instant) {
        if self.abort.is_none() {
            self.at = now;
        }
    }
    fn check(&mut self, now: Instant) -> Health {
        if let Some(start) = self.abort {
            return if now.saturating_duration_since(start) < Duration::from_secs(8) {
                Health::Grace
            } else {
                Health::Stuck
            };
        }
        if now.saturating_duration_since(self.at) < Duration::from_secs(120)
            || self.stop.swap(true, Ordering::AcqRel)
        {
            return Health::Running;
        }
        self.abort = Some(now);
        Health::Abort
    }
}
static STEP: Mutex<Option<Step>> = Mutex::new(None);
pub fn progress() {
    if let Some(step) = STEP.lock().unwrap().as_mut() {
        step.advance(Instant::now());
    }
}
pub fn begin(hwnd: usize, pid: u32, stop: Arc<AtomicBool>) {
    if pid == 0 || hwnd == 0 {
        return;
    }
    let selected = Selection { hwnd, pid };
    *STEP.lock().unwrap() = Some(Step {
        at: Instant::now(),
        abort: None,
        stop,
    });
    PERMIT.set(Some(selected));
    report(State::Scan(selected));
    BEAT.set(Some(Instant::now()));
}
pub fn cancel() {
    RESTART.set(State::Off);
    if PERMIT.take().is_some() {
        *STEP.lock().unwrap() = None;
        report(State::Off);
    }
}
pub fn finished(worker_failed: bool) {
    let selected = PERMIT.get();
    let expired = STEP
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|s| s.abort.is_some());
    cancel();
    if let Some(s) = selected.filter(|_| worker_failed || expired) {
        // Only after the old worker has exited. A Stop always clears
        // PERMIT first, including during the eight-second grace period.
        if !crate::sweep::Target::emergency_stop() {
            RESTART.set(RETRIES.with_borrow_mut(|v| retry(s, Instant::now(), v)));
        }
    }
}
pub fn tick() -> Option<(usize, u32)> {
    if let Some(s) = PERMIT.get() {
        if BEAT
            .get()
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
        {
            if crate::sweep::Target::emergency_stop() {
                if let Some(step) = STEP.lock().unwrap().as_ref() {
                    step.stop.store(true, Ordering::Release);
                }
                cancel();
                return None;
            }
            let health = STEP
                .lock()
                .unwrap()
                .as_mut()
                .map(|p| p.check(Instant::now()));
            if health == Some(Health::Abort) {
                crate::desktop::notice("扫描步骤超时，正在重建任务。");
            }
            report(if health == Some(Health::Stuck) {
                State::Stuck(s)
            } else {
                State::Scan(s)
            });
            BEAT.set(Some(Instant::now()));
        }
    }
    if crate::collector::active() && crate::ui::job().is_none() {
        match RESTART.take() {
            State::Scan(s) if !crate::sweep::Target::emergency_stop() => {
                return Some((s.hwnd, s.pid))
            }
            State::Failed => crate::desktop::notice("扫描连续异常，已停止自动扫描"),
            _ => (),
        }
    }
    None
}
pub fn managed() -> Result<()> {
    let mut line = String::new();
    let state = std::io::stdin()
        .lock()
        .take(512)
        .read_line(&mut line)
        .ok()
        .and_then(|_| serde_json::from_str(&line).ok())
        .unwrap_or_default();
    MANAGED.set(true);
    RESTART.set(state);
    crate::ui::run(false)
}
#[derive(Default)]
struct Monitor {
    scan: Option<Selection>,
    beat: Option<Instant>,
    suspect: Option<Instant>,
    cancelled: bool,
    stuck: bool,
}
impl Monitor {
    fn update(&mut self, state: State, now: Instant) {
        match state {
            State::Scan(s) if !self.cancelled => {
                self.scan = Some(s);
                self.beat = Some(now);
                self.suspect = None;
                self.stuck = false;
            }
            State::Stuck(s) if self.scan == Some(s) && !self.cancelled => self.stuck = true,
            State::Stuck(_) | State::Scan(_) => {}
            _ => *self = Self::default(),
        }
    }
    fn stale(&mut self, now: Instant) -> bool {
        if self.stuck && !self.cancelled {
            return true;
        }
        let Some(beat) = self.beat else { return false };
        if now.duration_since(beat) <= Duration::from_secs(20) {
            return false;
        }
        now.duration_since(*self.suspect.get_or_insert(now)) >= Duration::from_secs(2)
    }
    fn restart(&self, ok: bool, now: Instant, crashes: &mut VecDeque<Instant>) -> Option<State> {
        let s = self.scan?;
        if ok {
            return None;
        }
        if self.cancelled {
            return Some(State::Off);
        }
        Some(retry(s, now, crashes))
    }
}
fn retry(s: Selection, now: Instant, crashes: &mut VecDeque<Instant>) -> State {
    crashes.retain(|t| now.duration_since(*t) <= Duration::from_secs(180));
    crashes.push_back(now);
    if crashes.len() >= 3 {
        State::Failed
    } else {
        State::Scan(s)
    }
}
pub fn supervise() -> Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    command.arg("--managed-desktop");
    supervise_with(&mut command, crate::sweep::Target::emergency_stop)
}
fn supervise_with(command: &mut Command, emergency: impl Fn() -> bool) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let mut next = State::Off;
    let mut crashes = VecDeque::new();
    loop {
        let mut child = command
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(mut input) = child.stdin.take() {
            let _ = writeln!(input, "{}", serde_json::to_string(&next)?);
        }
        let out = child.stdout.take().ok_or("无法获得子窗口状态")?;
        let (tx, rx) = mpsc::sync_channel(8);
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(out)
                .lines()
                .map_while(std::result::Result::ok)
            {
                if let Ok(state) = serde_json::from_str::<State>(&line) {
                    if tx.send(state).is_err() {
                        break;
                    }
                }
            }
        });
        let mut monitor = Monitor::default();
        let status = loop {
            let now = Instant::now();
            for state in rx.try_iter() {
                monitor.update(state, now);
            }
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if monitor.scan.is_some() && emergency() {
                monitor.cancelled = true;
            }
            if monitor.stale(now) {
                // The child handle is ours. Never look up or terminate a PID
                // recorded in a file, and never act on a game window here.
                let _ = child.kill();
                break child.wait()?;
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        // A Stop can arrive just before process exit. Drain it before deciding.
        while let Ok(state) = rx.recv_timeout(Duration::from_millis(250)) {
            monitor.update(state, Instant::now());
        }
        if reader.is_finished() {
            let _ = reader.join();
        }
        let Some(state) = monitor.restart(status.success(), Instant::now(), &mut crashes) else {
            return Ok(());
        };
        next = state;
        if matches!(next, State::Scan(_)) {
            for _ in 0..10 * crashes.len().min(5) {
                if emergency() {
                    next = State::Off;
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const SCAN: State = State::Scan(Selection { hwnd: 5, pid: 7 });
    #[test]
    fn supervised_pipe_fixture() -> Result<()> {
        let Some(dir) = std::env::var_os("ONEBANANA_SUPERVISOR_FIXTURE") else {
            return Ok(());
        };
        let log = std::path::PathBuf::from(dir).join("sequence");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        let state: State = serde_json::from_str(&line)?;
        let mut out = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(log)?;
        writeln!(out, "{state:?}")?;
        out.sync_all()?;
        MANAGED.set(true);
        begin(5, 7, Arc::new(AtomicBool::new(false)));
        if state == SCAN {
            cancel();
        }
        std::process::exit(17)
    }
    #[test]
    fn real_child_crash_restarts_once_and_stop_wins() -> Result<()> {
        let dir = std::env::temp_dir().join(crate::account::random()?);
        std::fs::create_dir(&dir)?;
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.args([
            "--exact",
            "scan_guard::tests::supervised_pipe_fixture",
            "--nocapture",
            "--quiet",
        ])
        .env("ONEBANANA_SUPERVISOR_FIXTURE", &dir);
        supervise_with(&mut cmd, || false)?;
        let rows = std::fs::read_to_string(dir.join("sequence"))?;
        std::fs::remove_dir_all(dir)?;
        assert_eq!(
            rows.lines().collect::<Vec<_>>(),
            ["Off", format!("{SCAN:?}").as_str()]
        );
        Ok(())
    }
    #[test]
    fn pause_stop_emergency_close_and_bounded_restarts() {
        let mut m = Monitor::default();
        let mut crashes = VecDeque::new();
        let now = Instant::now();
        assert!(m.restart(false, now, &mut crashes).is_none());
        m.update(SCAN, now);
        assert!(m.restart(true, now, &mut crashes).is_none());
        m.cancelled = true;
        m.update(SCAN, now);
        assert_eq!(m.restart(false, now, &mut crashes), Some(State::Off));
        m.update(State::Off, now);
        assert!(m.restart(false, now, &mut crashes).is_none());
        m.update(SCAN, now);
        for expected in [SCAN, SCAN, State::Failed] {
            assert_eq!(m.restart(false, now, &mut crashes), Some(expected));
        }
        assert_eq!(
            m.restart(false, now + Duration::from_secs(181), &mut crashes),
            Some(SCAN)
        );
    }
    #[test]
    fn scan_progress_controls_timeout_even_when_ui_is_responsive() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let stop = Arc::new(AtomicBool::new(false));
        let mut step = Step {
            at: start,
            abort: None,
            stop: stop.clone(),
        };
        step.advance(at(119));
        assert_eq!(step.check(at(238)), Health::Running);
        assert!(!stop.load(Ordering::Acquire));
        assert_eq!(step.check(at(239)), Health::Abort);
        assert!(stop.load(Ordering::Acquire));
        step.advance(at(244));
        assert_eq!(step.check(at(246)), Health::Grace);
        assert_eq!(step.check(at(247)), Health::Stuck);
        let mut monitor = Monitor::default();
        monitor.update(SCAN, at(246));
        monitor.update(State::Stuck(Selection { hwnd: 5, pid: 8 }), at(247));
        assert!(!monitor.stale(at(247)));
        monitor.update(State::Stuck(Selection { hwnd: 5, pid: 7 }), at(248));
        assert!(monitor.stale(at(248)));
        monitor.update(State::Off, at(248));
        assert!(!monitor.stale(at(249)));
    }
    #[test]
    fn late_heartbeat_clears_suspicion() {
        let mut m = Monitor::default();
        let at = |n| Instant::now() + Duration::from_secs(n);
        m.update(SCAN, at(0));
        assert!(!m.stale(at(21)));
        m.update(SCAN, at(22));
        assert!(!m.stale(at(24)));
        assert!(!m.stale(at(43)));
        assert!(m.stale(at(46)));
        m.update(State::Off, at(47));
        assert!(!m.stale(at(500)));
    }
}
