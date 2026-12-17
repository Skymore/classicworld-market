//! Windows foreground scanner input. Store the window identity, never its screen origin.
use super::*;
// Unit-test builds can never inject system input. The in-memory adapter
// exercises the same scan-code, press/release, focus and click paths.
#[cfg(test)]
use super::simulation::{
    pixels, GetAsyncKeyState, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, SendInput,
    SetCursorPos, WindowFromPoint,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
#[derive(Clone)]
pub struct Target {
    hwnd: usize,
    pid: u32,
    stop: Arc<AtomicBool>,
}
fn allowed_pid(pids: &std::collections::HashSet<u32>, pid: u32, buying: bool) -> bool {
    pid != 0 && pids.contains(&pid) && (!buying || pids.len() == 1)
}
fn emergency(keys: impl Fn(u16) -> bool, point: Option<Point>) -> bool {
    point == Some((0, 0))
        || keys(VK_F9)
        || keys(VK_F12)
        || (keys(VK_CONTROL) && keys(VK_MENU) && keys(VK_F11))
}
impl Target {
    #[cfg(test)]
    pub(super) fn fixture(hwnd: HWND) -> Self {
        let mut pid = 0;
        unsafe {
            assert_ne!(GetWindowThreadProcessId(hwnd, &mut pid), 0);
            assert_eq!(IsWindowVisible(hwnd), 0);
        }
        assert_eq!(pid, std::process::id());
        Self {
            hwnd: hwnd as usize,
            pid,
            stop: Arc::new(AtomicBool::new(false)),
        }
    }
    pub(crate) fn emergency_stop() -> bool {
        let mut point = POINT { x: 0, y: 0 };
        let cursor = (unsafe { GetCursorPos(&mut point) } != 0).then_some((point.x, point.y));
        emergency(|v| unsafe { GetAsyncKeyState(v.into()) < 0 }, cursor)
    }
    // Called on the UI thread as a direct result of the user's Start/Resume.
    pub fn activate(hwnd: usize, stop: Arc<AtomicBool>) -> Self {
        let mut pid = 0;
        unsafe {
            let h = hwnd as HWND;
            GetWindowThreadProcessId(h, &mut pid);
            if pid != 0
                && crate::live::game_pids().is_ok_and(|p| allowed_pid(&p, pid, false))
                && IsWindowVisible(h) != 0
                && !stop.load(Ordering::Acquire)
            {
                if IsIconic(h) != 0 {
                    ShowWindowAsync(h, SW_RESTORE);
                }
                SetForegroundWindow(h);
            } else {
                pid = 0;
            }
        }
        Self { hwnd, pid, stop }
    }
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }
    pub(super) fn same(&self, hwnd: HWND, pid: u32) -> bool {
        pid != 0 && self.pid == pid && self.hwnd == hwnd as usize
    }
    pub(super) fn identity(&self) -> Result<(HWND, u32)> {
        if self.stop.load(Ordering::Acquire) {
            return Err("已停止扫描".into());
        }
        let mut pid = 0;
        let hwnd = self.hwnd as HWND;
        if unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == 0 || !self.same(hwnd, pid) {
            return Err("选中的游戏窗口已关闭，请重新选择".into());
        }
        Ok((hwnd, pid))
    }
}

// Transient failures force the outer loop to discard its last input decision.
// Never wait for focus inside a key sequence, or replay an old click on resume.
#[derive(Debug)]
pub(super) struct Interrupted;
impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("游戏画面已改变")
    }
}
impl std::error::Error for Interrupted {}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Screen {
    Hidden,
    Moving,
    Resize,
    Disconnected,
    Ready,
}
fn state(focused: bool, moving: bool, size: Point) -> Screen {
    if !focused {
        Screen::Hidden
    } else if moving {
        Screen::Moving
    } else if size != FULL && size != NATIVE {
        Screen::Resize
    } else {
        Screen::Ready
    }
}
fn yield_room(screen: Screen, elapsed: Duration) -> bool {
    matches!(screen, Screen::Hidden | Screen::Disconnected) && elapsed >= Duration::from_secs(5)
}
fn dragging(id: u32) -> bool {
    let mut info: GUITHREADINFO = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<GUITHREADINFO>() as u32;
    unsafe { GetGUIThreadInfo(id, &mut info) != 0 && info.flags & GUI_INMOVESIZE != 0 }
}

// Use the same route calculation for braking as for selecting the next key.
// A long hold is allowed only if the action is still identical 60 px ahead.
fn long_step(room: u8, target: u8, at: Point, step: crate::route::Step, speed: f64) -> bool {
    crate::route::distance(room, target, at, step).is_some_and(|d| d > 60_f64.max(speed * 0.25))
}
fn pulse_ms(distance: f64, speed: f64) -> u64 {
    // Middle of the legacy tap range. Short taps still span two frames.
    (((distance - 5.) * 0.885 / speed).clamp(0.04, 0.65) * 1000.).round() as u64
}
fn clear_hover((x, y): Point, (w, h): Point) -> Option<Point> {
    // Exact menu and selector regions used by market_channel_cycle.py.
    let relative = (f64::from(x) / f64::from(w), f64::from(y) / f64::from(h));
    if (0.64..=0.87).contains(&relative.0) && (0.70..=0.83).contains(&relative.1) {
        Some((w * 59 / 100, y))
    } else if (0.28..=0.73).contains(&relative.0) && (0.34..=0.66).contains(&relative.1) {
        Some((w * 7 / 100, h * 48 / 100))
    } else {
        None
    }
}
fn brake(distance: f64, speed: f64, age: f64, measured: Option<f64>) -> bool {
    distance <= (speed * (age + 0.06)).clamp(12., 60.)
        || measured.is_some_and(|v| distance - v * age <= (v * 0.06).max(12.))
}
fn point_on_screen(hwnd: HWND, x: i32, y: i32) -> Result<POINT> {
    let mut pt = POINT { x, y };
    if unsafe { ClientToScreen(hwnd, &mut pt) } == 0 {
        return Err("无法定位游戏窗口".into());
    }
    Ok(pt)
}

fn keyboard(scan: u8, up: bool) -> INPUT {
    let ext = matches!(scan,71..=73|75|77|79..=83);
    let flags = KEYEVENTF_SCANCODE
        | if ext { KEYEVENTF_EXTENDEDKEY } else { 0 }
        | if up { KEYEVENTF_KEYUP } else { 0 };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: 0,
                wScan: u16::from(scan),
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}
fn mouse(flags: u32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}
fn emit(input: INPUT) -> Result<()> {
    if unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) } != 1 {
        return Err("未能发送游戏输入，请检查管理员权限".into());
    }
    Ok(())
}
// Release already held keys even if a later check rejects the next press.
struct Held(Vec<INPUT>);
impl Drop for Held {
    fn drop(&mut self) {
        for key in self.0.drain(..).rev() {
            let _ = emit(key);
        }
    }
}
impl Window {
    fn connected(&self) -> Result<bool> {
        let Some(feed) = &self.monitor else {
            return Ok(true);
        };
        let track = feed.lock().map_err(|_| "采集状态不可用")?;
        if track.fault {
            return Err("采集已退出".into());
        }
        Ok(track.listening && track.connected)
    }
    fn identity(&self) -> Result<u32> {
        if Target::emergency_stop() {
            if let Some(target) = &self.target {
                target.stop.store(true, Ordering::Release);
            }
            return Err("已停止扫描".into());
        }
        if self
            .target
            .as_ref()
            .is_some_and(|t| t.stop.load(Ordering::Acquire))
        {
            return Err("已停止扫描".into());
        }
        crate::assignment::check()?;
        if self.buying && !allowed_pid(&crate::live::game_pids()?, self.pid, true) {
            return Err("扫货期间需保持唯一游戏进程".into());
        }
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(self.hwnd, &mut pid) };
        if thread == 0 || pid != self.pid {
            return Err("选中的游戏窗口已关闭，请重新选择".into());
        }
        Ok(thread)
    }
    fn guard(&self) -> Result<u32> {
        let thread = self.identity()?;
        if unsafe { GetForegroundWindow() != self.hwnd || IsIconic(self.hwnd) != 0 }
            || client_size(self.hwnd)? != self.size
            || dragging(thread)
            || !self.connected()?
        {
            return Err(Interrupted.into());
        }
        Ok(thread)
    }
    /// Called only outside input sequences. The same process and window must
    /// remain selected. Report waiting once per state, not once per poll.
    pub(super) fn ready(
        &mut self,
        send: &mut impl FnMut(String) -> bool,
        mut release: impl FnMut() -> Result<()>,
    ) -> Result<bool> {
        let mut last = None;
        let mut stable = None;
        let mut paused_at = None;
        let mut released = false;
        loop {
            crate::scan_guard::progress();
            let thread = self.identity()?;
            let focused = unsafe { GetForegroundWindow() == self.hwnd && IsIconic(self.hwnd) == 0 };
            // Minimized windows can have no client area. Read geometry
            // only when visible again, before rearming the next action.
            let size = if focused {
                client_size(self.hwnd)?
            } else {
                self.size
            };
            let mut current = state(focused, dragging(thread), size);
            if current == Screen::Ready && !self.connected()? {
                current = Screen::Disconnected;
            }
            if current == Screen::Ready {
                paused_at = None;
                if last.is_none() && size == self.size {
                    return Ok(false);
                }
                if stable == Some(size) {
                    self.size = size;
                    return Ok(true);
                }
                stable = Some(size);
            } else {
                stable = None;
                if !matches!(current, Screen::Disconnected | Screen::Hidden) {
                    paused_at = None;
                } else if !released
                    && yield_room(
                        current,
                        paused_at.get_or_insert_with(Instant::now).elapsed(),
                    )
                {
                    // There are no held keys in this outer pause gate. Do
                    // not keep renewing an idle room on a long disconnect.
                    release()?;
                    released = true;
                }
                if last != Some(current)
                    && !send(match current {
                        Screen::Hidden => "已暂停，切回选中的游戏窗口后继续".into(),
                        Screen::Moving => "等待游戏窗口停稳".into(),
                        Screen::Disconnected => "等待游戏连接恢复".into(),
                        _ => format!(
                            "游戏窗口为 {} × {}，恢复至 1366 × 768 或 1920 × 1080 后继续",
                            size.0, size.1
                        ),
                    })
                {
                    return Err("已停止扫描".into());
                }
            }
            last = Some(current);
            sleep(Duration::from_millis(100));
        }
    }
    pub(super) fn check(&self) -> Result<()> {
        self.guard().map(|_| ())
    }
    pub(super) fn capture(&self) -> Result<(Vec<u8>, usize, usize)> {
        self.check()?;
        let capture = pixels(self.hwnd);
        self.check()?;
        let (data, width, height) = capture?;
        if (width as i32, height as i32) != self.size {
            return Err(Interrupted.into());
        }
        Ok((data, width, height))
    }
    pub(super) fn point(&self, x: i32, y: i32) -> Result<POINT> {
        self.check()?;
        let pt = point_on_screen(self.hwnd, x, y)?;
        if unsafe { WindowFromPoint(pt) } != self.hwnd {
            return Err(Interrupted.into());
        }
        Ok(pt)
    }
    fn hold_for(&self, ms: u64) -> Result<()> {
        let end = Instant::now() + Duration::from_millis(ms);
        while let Some(remaining) = end.checked_duration_since(Instant::now()) {
            sleep(remaining.min(Duration::from_millis(16)));
            self.check()?;
        }
        Ok(())
    }
    pub(super) fn press(&self, scans: &[u8], ms: u64) -> Result<()> {
        self.press_sequence(scans, ms, || ())
    }
    fn press_sequence(&self, scans: &[u8], ms: u64, submitted: impl FnOnce()) -> Result<()> {
        let mut held = Held(Vec::with_capacity(scans.len()));
        for (index, &scan) in scans.iter().enumerate() {
            self.check()?;
            if scan == 0 {
                return Err("按键未识别".into());
            }
            emit(keyboard(scan, false))?;
            held.0.push(keyboard(scan, true));
            if self.monitor.is_some() && scans.len() == 2 {
                // Down must settle before Jump. Do not add the same delay
                // after Jump or alter timing for the purchase path.
                if index == 0 {
                    self.hold_for(80)?;
                }
            } else if scans.len() > 1 {
                self.hold_for(32)?;
            }
        }
        submitted();
        self.hold_for(ms)?;
        drop(held);
        Ok(())
    }
    pub(super) fn menu_key(&self, v: u16) -> Result<()> {
        self.selector_key(v, &mut false)
    }
    pub(super) fn selector_key(&self, v: u16, submitted: &mut bool) -> Result<()> {
        *submitted = false;
        self.check()?;
        let scan = match v {
            VK_ESCAPE => 1,
            VK_RETURN => 28,
            VK_LEFT => 75,
            VK_RIGHT => 77,
            _ => return Err("未知频道按键".into()),
        };
        // Hover changes the default menu selection. Move only when the pointer
        // is actually over the menu/selector in the armed foreground window.
        if v == VK_ESCAPE {
            let mut p = POINT { x: 0, y: 0 };
            if unsafe { GetCursorPos(&mut p) } != 0 {
                let o = point_on_screen(self.hwnd, 0, 0)?;
                if let Some((x, y)) = clear_hover((p.x - o.x, p.y - o.y), self.size) {
                    let safe = self.point(x, y)?;
                    if unsafe { SetCursorPos(safe.x, safe.y) } == 0 {
                        return Err(Interrupted.into());
                    }
                }
            }
        }
        // A focus change before key-down cancels the decision. A lost
        // socket during the hold may instead be the requested transition.
        self.press_sequence(&[scan], 50, || *submitted = v == VK_RETURN)?;
        sleep(Duration::from_millis(50));
        Ok(())
    }
    pub(super) fn close_visitor(
        &self,
        feed: &crate::route::Feed,
        armed: crate::route::Ticket,
    ) -> Result<bool> {
        use crate::route::Visitor;
        let state = || feed.lock().unwrap().visitor(armed);
        self.check()?;
        match state()? {
            Some(Visitor::Closed) => return Ok(true),
            None => return Ok(false),
            Some(Visitor::Open) => self.press(&[1], 50)?,
        }
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(1500) {
            self.check()?;
            match state()? {
                Some(Visitor::Closed) => return Ok(true),
                None => return Ok(false),
                Some(Visitor::Open) => sleep(Duration::from_millis(25)),
            }
        }
        Ok(false)
    }
    pub(super) fn click_shop(&self, a: Action, x: i32, y: i32) -> Result<()> {
        let count = if matches!(a, Action::Open(_)) { 2 } else { 1 };
        for _ in 0..count {
            let mut stable = false;
            for _ in 0..3 {
                let pt = self.point(x, y)?;
                if unsafe { SetCursorPos(pt.x, pt.y) } == 0 {
                    return Err("游戏鼠标不可用".into());
                }
                sleep(Duration::from_millis(48));
                let current = self.point(x, y)?;
                if (current.x, current.y) != (pt.x, pt.y) {
                    continue;
                }
                let mut cursor = POINT { x: 0, y: 0 };
                if unsafe { GetCursorPos(&mut cursor) } == 0 || (cursor.x, cursor.y) != (pt.x, pt.y)
                {
                    return Err(Interrupted.into());
                }
                stable = true;
                break;
            }
            if !stable {
                return Err(Interrupted.into());
            }
            self.guard()?;
            if matches!(a, Action::Scroll(_)) {
                return emit(mouse(MOUSEEVENTF_WHEEL, (-120i32) as u32));
            }
            emit(mouse(MOUSEEVENTF_LEFTDOWN, 0))?;
            let release = Held(vec![mouse(MOUSEEVENTF_LEFTUP, 0)]);
            self.hold_for(48)?;
            drop(release);
            sleep(Duration::from_millis(40));
        }
        Ok(())
    }

    /// Release on a lease/foreground change, discontinuity, stale feed, or
    /// approach to the portal. Short corrections still use bounded taps.
    pub(super) fn walk(
        &self,
        feed: &crate::route::Feed,
        target: u8,
        epoch: u64,
        motion: &mut crate::route::Motion,
        keys: [u8; 5],
        origin: (Point, Instant),
    ) -> Result<bool> {
        use crate::route::Step;
        let valid = |track: &crate::route::Track| {
            !track.fault && track.epoch == epoch && track.keys.motion() == Some(keys)
        };
        let room = {
            let track = feed.lock().unwrap();
            if !valid(&track) || track.pos != Some(origin) || !track.listening || !track.connected {
                return Ok(false);
            }
            track.place.ok_or("未确认移动地图")?.1
        };
        let step = crate::route::next(room, target, origin.0).ok_or("未确认移动起点")?;
        if matches!(step, Step::Portal | Step::Drop) {
            // A drag before Jump is sent cancels the attempt. A drag
            // after Jump must retain the outstanding landing receipt.
            let scans: &[u8] = if step == Step::Portal {
                &[keys[3]]
            } else {
                &[keys[4], keys[0]]
            };
            self.press_sequence(scans, 160, || motion.submitted())?;
            return Ok(true);
        }
        let speed = motion.speed();
        let climb = step == Step::Climb;
        let scan = keys[match step {
            Step::Left => 1,
            Step::Right => 2,
            Step::Climb => 3,
            _ => return Err("移动目标已改变".into()),
        }];
        if scan == 0 {
            return Err("未识别方向键".into());
        }
        let distance = |point| crate::route::distance(room, target, point, step);
        let timeout = if climb {
            Duration::from_secs(5)
        } else {
            let d = distance(origin.0).ok_or("未确认移动距离")?;
            if !long_step(room, target, origin.0, step, speed) {
                self.press(&[scan], pulse_ms(d, speed))?;
                return Ok(true);
            }
            Duration::from_secs_f64((d * 0.015).clamp(1., 12.))
        };
        self.check()?;
        let start = Instant::now();
        let mut previous = origin;
        let mut last_feedback = start;
        let mut last_gain = start;
        let mut measured = None;
        let mut walk_speed = speed;
        emit(keyboard(scan, false))?;
        let _held = Held(vec![keyboard(scan, true)]);
        let gap = Duration::from_millis(650);
        while start.elapsed() < timeout && last_feedback.elapsed() < gap {
            sleep(Duration::from_millis(15));
            self.check()?;
            let current = {
                let track = feed.lock().unwrap();
                if !valid(&track)
                    || (!climb && !track.grounded)
                    || track.place.map(|p| p.1) != Some(room)
                {
                    break;
                }
                let Some(value) = track.pos else { break };
                value
            };
            if climb {
                if crate::route::next(room, target, current.0) != Some(Step::Climb) {
                    break;
                }
            } else {
                let Some(d) = distance(current.0) else {
                    break;
                };
                if brake(d, walk_speed, current.1.elapsed().as_secs_f64(), measured) {
                    break;
                }
            }
            if current.1 <= previous.1 {
                continue;
            }
            if current.1.elapsed() > gap {
                break;
            }
            let delta = (current.0).0 - (previous.0).0;
            let gain = if climb {
                (previous.0).1 - (current.0).1
            } else if step == Step::Left {
                -delta
            } else {
                delta
            };
            if gain < -1 {
                break;
            }
            if gain > 1 {
                last_gain = Instant::now();
            } else if last_gain.elapsed() >= Duration::from_millis(1200) {
                return Err("移动受阻，已保留进度".into());
            }
            let dt = current.1.duration_since(previous.1).as_secs_f64();
            measured =
                (!climb && previous.1 != origin.1 && gain > 1 && (0.02..=0.65).contains(&dt))
                    .then(|| (f64::from(gain) / dt).min(500.));
            if let Some(speed) = measured {
                walk_speed = (walk_speed + speed) * 0.5;
            }
            last_feedback = Instant::now();
            previous = current;
        }
        Ok(true)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_move_the_cursor_when_it_can_hide_the_selector_or_menu() {
        let size = (1920, 1080);
        for pt in [(1660, 780), (550, 370), (960, 540)] {
            let safe = clear_hover(pt, size).unwrap();
            assert!(clear_hover(safe, size).is_none());
        }
        assert_eq!(clear_hover((900, 990), size), None);
        assert_eq!(clear_hover((800, 800), size), None);
        assert_eq!(clear_hover((-500, 400), size), None);
    }
    #[test]
    fn emergency_stop_requires_the_corner_or_a_complete_shortcut() {
        assert!(emergency(|_| false, Some((0, 0))));
        for pos in [None, Some((0, -1)), Some((-1, 0)), Some((1, 1))] {
            assert!(!emergency(|_| false, pos));
            assert!(emergency(|k| k == VK_F9, pos));
            assert!(emergency(|k| k == VK_F12, pos));
            assert!(emergency(
                |k| [VK_CONTROL, VK_MENU, VK_F11].contains(&k),
                pos
            ));
            assert!(!emergency(|k| [VK_CONTROL, VK_F11].contains(&k), pos));
        }
    }
    #[test]
    fn selected_pid_is_scoped_and_buying_still_requires_one_game() {
        let ids = [44, 55].into_iter().collect();
        assert!(allowed_pid(&ids, 55, false));
        assert!(!allowed_pid(&ids, 66, false));
        assert!(!allowed_pid(&ids, 55, true));
        assert!(allowed_pid(&[55].into_iter().collect(), 55, true));
        let t = Target {
            pid: 55,
            hwnd: 123,
            stop: Arc::new(AtomicBool::new(false)),
        };
        assert_eq!(t.pid(), 55);
        assert!(t.same(123usize as HWND, 55));
        assert!(!t.same(123usize as HWND, 44));
        assert!(!t.same(124usize as HWND, 55));
    }
    #[test]
    fn hold_never_crosses_a_portal_or_changes_floor() {
        use crate::route::Step::*;
        assert!(long_step(0, 1, (280, 3), Right, 220.));
        assert!(long_step(0, 1, (790, 3), Left, 220.));
        assert!(!long_step(0, 1, (495, 3), Right, 220.));
        assert!(!long_step(0, 1, (552, 3), Left, 220.));
        assert!(!long_step(0, 1, (524, 3), Portal, 220.));
        assert!(!long_step(0, 1, (250, -135), Right, 220.));
        assert_eq!(pulse_ms(11., 500.), 40);
        assert_eq!(pulse_ms(60., 220.), 221);
        assert!(brake(42., 220., 0.06, Some(400.)));
        assert!(!brake(42., 220., 0.06, None));
    }
    #[test]
    fn a_drag_does_not_yield_the_room_and_brief_socket_replacement_is_allowed() {
        assert!(!yield_room(Screen::Moving, Duration::from_secs(12)));
        assert!(!yield_room(
            Screen::Disconnected,
            Duration::from_millis(4999)
        ));
        assert!(yield_room(Screen::Disconnected, Duration::from_secs(5)));
        assert!(yield_room(Screen::Hidden, Duration::from_secs(5)));
    }
    #[test]
    fn recovery_never_arms_a_hidden_moving_or_unsupported_window() {
        assert_eq!(state(false, false, FULL), Screen::Hidden);
        assert_eq!(state(true, true, NATIVE), Screen::Moving);
        assert_eq!(state(true, false, (1280, 720)), Screen::Resize);
        assert_eq!(state(true, false, NATIVE), Screen::Ready);
        assert_eq!(state(true, false, FULL), Screen::Ready);
    }
    #[test]
    fn scan_codes_and_release() {
        for (scan, flags) in [(1, 8), (28, 8), (77, 9), (75, 9)] {
            let down = unsafe { keyboard(scan, false).Anonymous.ki };
            let up = unsafe { keyboard(scan, true).Anonymous.ki };
            assert_eq!(down.dwFlags, flags);
            assert_eq!(down.wScan, u16::from(scan));
            assert_eq!(up.dwFlags, flags | KEYEVENTF_KEYUP);
        }
    }
    #[test]
    fn coordinates_follow_a_real_moving_test_window() -> Result<()> {
        // Never show or activate the fixture. No game process, keyboard, or mouse.
        unsafe {
            let h = CreateWindowExW(
                WS_EX_NOACTIVATE,
                windows_sys::core::w!("STATIC"),
                std::ptr::null(),
                WS_POPUP,
                10,
                20,
                1366,
                768,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            assert!(!h.is_null());
            for (x, y) in [(120, 50), (-150, 180), (50, 0), (800, -20)] {
                assert_ne!(
                    SetWindowPos(
                        h,
                        std::ptr::null_mut(),
                        x,
                        y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER
                    ),
                    0
                );
                let pt = point_on_screen(h, 321, 205)?;
                assert_eq!((pt.x, pt.y), (x + 321, y + 205));
            }
            assert_ne!(DestroyWindow(h), 0);
        }
        Ok(())
    }
}
