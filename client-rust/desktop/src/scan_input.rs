//! Windows foreground scanner input. Store the window identity, never its screen origin.
use super::*;
#[path = "mouse_motion.rs"]
mod mouse_motion;
use mouse_motion::{clear_hover, contains, pick_point, plan_motion, travel, Timing};
pub(crate) use mouse_motion::{draw, human_delay, reset_tempo, triangular, uniform};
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
    } else if !scan_size(size) {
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
                            "游戏窗口为 {} × {}，调整至 1024 × 600 至 8192 × 4320 后继续",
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
        check_size(self.size, self.buying)?;
        scan_frame(data, width, height)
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
        self.pause_for(Duration::from_millis(ms))
    }
    fn pause_for(&self, duration: Duration) -> Result<()> {
        let end = Instant::now() + duration;
        while let Some(remaining) = end.checked_duration_since(Instant::now()) {
            self.check()?;
            sleep(remaining.min(Duration::from_millis(10)));
        }
        self.check()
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
    pub(super) fn channel_keys(
        &self,
        feed: &crate::route::Feed,
        epoch: u64,
        key: u16,
        count: u8,
    ) -> Result<()> {
        if !matches!(key, VK_LEFT | VK_RIGHT) || !(1..40).contains(&count) {
            return Err("频道按键范围无效".into());
        }
        let origin = point_on_screen(self.hwnd, 0, 0)?;
        for _ in 0..count {
            self.check()?;
            let now = point_on_screen(self.hwnd, 0, 0)?;
            if (now.x, now.y) != (origin.x, origin.y) {
                return Err(Interrupted.into());
            }
            {
                let t = feed.lock().unwrap();
                if t.epoch != epoch || t.fault || !t.connected || !t.listening {
                    return Err(Interrupted.into());
                }
            }
            self.menu_key(key)?;
        }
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
                    self.move_pointer((x, y), 0.2)?;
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
        timeout: Duration,
    ) -> Result<bool> {
        use crate::route::Visitor;
        let state = || feed.lock().unwrap().visitor(armed);
        // The visitor may already have closed by the time a fresh focus
        // check completes. Re-read the same receipt immediately before ESC.
        for _ in 0..2 {
            self.check()?;
            match state()? {
                Some(Visitor::Closed) => return Ok(true),
                None => return Ok(false),
                Some(Visitor::Open) => (),
            }
        }
        self.press(&[1], 40)?;
        let start = Instant::now();
        while start.elapsed() < timeout {
            self.check()?;
            match state()? {
                Some(Visitor::Closed) => return Ok(true),
                None => return Ok(false),
                Some(Visitor::Open) => sleep(Duration::from_millis(25)),
            }
        }
        self.check()?;
        Ok(state()? == Some(Visitor::Closed))
    }
    fn local_pointer(&self) -> Result<Point> {
        self.check()?;
        let mut p = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut p) } == 0 {
            return Err(Interrupted.into());
        }
        let origin = point_on_screen(self.hwnd, 0, 0)?;
        Ok((p.x - origin.x, p.y - origin.y))
    }
    pub(super) fn verify_pointer(&self, at: Point) -> Result<()> {
        let goal = self.point(at.0, at.1)?;
        let mut cursor = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut cursor) } == 0 || (cursor.x, cursor.y) != (goal.x, goal.y) {
            return Err(Interrupted.into());
        }
        Ok(())
    }
    fn move_pointer(&self, at: Point, scale: f64) -> Result<()> {
        let from = self.local_pointer()?;
        let (w, h) = self.size;
        let path = plan_motion(from, at, [0, 0, w, h], scale)?;
        let started = Instant::now();
        travel(
            path,
            || self.check(),
            |offset| {
                if let Some(delay) = offset.checked_sub(started.elapsed()) {
                    sleep(delay);
                }
            },
            |(x, y)| {
                // Translate every sample from the current client origin.
                // If a drag starts, abandon the entire action before pressing.
                let p = self.point(x, y)?;
                if unsafe { SetCursorPos(p.x, p.y) } == 0 {
                    return Err(Interrupted.into());
                }
                Ok(())
            },
        )?;
        self.verify_pointer(at)
    }
    pub(super) fn approach_shop(&self, region: [i32; 4]) -> Result<Point> {
        let at = pick_point(region)?;
        self.move_pointer(at, 0.2)?;
        Ok(at)
    }
    pub(super) fn landing(&self, region: [i32; 4]) -> Result<Option<Point>> {
        let at = self.local_pointer()?;
        if !contains(region, at) {
            return Ok(None);
        }
        self.verify_pointer(at)?;
        Ok(Some(at))
    }
    fn button_down(&self, at: Point) -> Result<Held> {
        self.verify_pointer(at)?;
        emit(mouse(MOUSEEVENTF_LEFTDOWN, 0))?;
        Ok(Held(vec![mouse(MOUSEEVENTF_LEFTUP, 0)]))
    }
    pub(super) fn open_shop(&self, landed: Point) -> Result<()> {
        // Both presses use the same verified pixel, even on a fast path.
        Timing::random().double_click(|| self.button_down(landed), |t| self.pause_for(t))
    }
    pub(super) fn leave_shop(&self, region: [i32; 4]) -> Result<()> {
        let at = pick_point(region)?;
        self.move_pointer(at, 1.)?;
        drop(self.button_down(at)?);
        // pyautogui.click() in run_live uses the normal 80 ms pause.
        self.pause_for(Duration::from_millis(80) + human_delay(0.04, 0.14, Some(0.065)))
    }
    pub(super) fn click_shop(&self, a: Action, x: i32, y: i32) -> Result<()> {
        let exact = [x, y, x + 1, y + 1];
        match a {
            // A targeted search keeps its stricter item-specific location;
            // entering a shop still uses the shared movement and click timing.
            Action::Open(_) => return self.open_shop(self.approach_shop(exact)?),
            Action::Leave(_) if !self.buying => return self.leave_shop(exact),
            _ => (),
        }
        self.click_shop_checked(a, x, y, || Ok(()))
    }
    // The pointer may have spent up to three attempts settling. Revalidate
    // the transaction after that wait, immediately before the press.
    pub(super) fn click_shop_checked(
        &self,
        a: Action,
        x: i32,
        y: i32,
        before_down: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        {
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
            before_down()?;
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
        let scans: &[u8] = match step {
            Step::Portal | Step::Climb => &[keys[3]],
            Step::Drop => &[keys[4], keys[0]],
            Step::Left => &[keys[1]],
            Step::Right => &[keys[2]],
            Step::Scan => return Err("移动目标已改变".into()),
        };
        if scans.contains(&0) {
            return Err("未识别移动键位".into());
        }
        if let Some(ms) = motion.tap_ms()? {
            // Preserve the pending landing only after the last key is sent.
            self.press_sequence(scans, ms, || motion.submitted())?;
            return Ok(true);
        }
        if matches!(step, Step::Portal | Step::Drop) {
            return Err("未确认传送或下跳按键时长".into());
        }
        self.check()?;
        let scan = scans[0];
        emit(keyboard(scan, false))?;
        let held = Held(vec![keyboard(scan, true)]);
        loop {
            sleep(Duration::from_millis(20));
            self.check()?;
            let track = feed.lock().unwrap();
            if !valid(&track)
                || !track.listening
                || !track.connected
                || track.place.map(|p| p.1) != Some(room)
            {
                return Err(Interrupted.into());
            }
            if !motion.holding(track.pos, track.grounded)? {
                break;
            }
        }
        motion.releasing();
        drop(held);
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
        assert_eq!(state(true, false, (1280, 720)), Screen::Ready);
        assert_eq!(state(true, false, (1024, 599)), Screen::Resize);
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
