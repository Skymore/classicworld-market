//! Windows foreground scanner input. Store the window identity, never its screen origin.
use super::*;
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
impl Target {
    // Called on the UI thread as a direct result of the user's Start/Resume.
    pub fn activate(hwnd: usize, stop: Arc<AtomicBool>) -> Self {
        let mut pid = 0;
        unsafe {
            let h = hwnd as HWND;
            GetWindowThreadProcessId(h, &mut pid);
            if pid != 0
                && crate::live::game_pids().is_ok_and(|p| p.len() == 1 && p.contains(&pid))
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
    pub(super) fn same(&self, hwnd: HWND, pid: u32) -> bool {
        pid != 0 && self.pid == pid && self.hwnd == hwnd as usize
    }
    pub(super) fn identity(&self) -> Result<(HWND, u32)> {
        if self.stop.load(Ordering::Acquire) {
            return Err("扫描已停止".into());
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
fn dragging(id: u32) -> bool {
    let mut info: GUITHREADINFO = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<GUITHREADINFO>() as u32;
    unsafe { GetGUIThreadInfo(id, &mut info) != 0 && info.flags & GUI_INMOVESIZE != 0 }
}

// Use the same route calculation for braking as for selecting the next key.
// A long hold is allowed only if the action is still identical 60 px ahead.
fn long_step(room: u8, target: u8, (x, y): Point, step: crate::route::Step) -> bool {
    use crate::route::Step;
    let ahead = match step {
        Step::Left => (x - 60, y),
        Step::Right => (x + 60, y),
        _ => return false,
    };
    crate::route::next(room, target, (x, y)) == Some(step)
        && crate::route::next(room, target, ahead) == Some(step)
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
    fn identity(&self) -> Result<u32> {
        crate::assignment::check()?;
        if self
            .target
            .as_ref()
            .is_some_and(|t| t.stop.load(Ordering::Acquire))
        {
            return Err("扫描已停止".into());
        }
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(self.hwnd, &mut pid) };
        if thread == 0 || pid != self.pid {
            return Err("选中的游戏窗口已关闭，请重新选择".into());
        }
        if unsafe { GetAsyncKeyState(VK_F12.into()) < 0 || GetAsyncKeyState(VK_F9.into()) < 0 } {
            return Err("已按停止键结束扫描".into());
        }
        Ok(thread)
    }
    fn guard(&self) -> Result<u32> {
        let thread = self.identity()?;
        if unsafe { GetForegroundWindow() != self.hwnd || IsIconic(self.hwnd) != 0 }
            || client_size(self.hwnd)? != self.size
            || dragging(thread)
        {
            return Err(Interrupted.into());
        }
        Ok(thread)
    }
    /// Called only outside input sequences. The same process and window must
    /// remain selected. Report waiting once per state, not once per poll.
    pub(super) fn ready(&mut self, send: &mut impl FnMut(String) -> bool) -> Result<bool> {
        let mut last = None;
        let mut stable = None;
        loop {
            let thread = self.identity()?;
            let focused = unsafe { GetForegroundWindow() == self.hwnd && IsIconic(self.hwnd) == 0 };
            let size = client_size(self.hwnd)?;
            let current = state(focused, dragging(thread), size);
            if current == Screen::Ready {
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
                if last != Some(current)
                    && !send(match current {
                        Screen::Hidden => "已暂停，切回选中的游戏窗口后继续".into(),
                        Screen::Moving => "等待游戏窗口停稳".into(),
                        _ => format!(
                            "游戏窗口为 {} × {}，恢复至 1366 × 768 或 1920 × 1080 后继续",
                            size.0, size.1
                        ),
                    })
                {
                    return Err("扫描已停止".into());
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
    pub(super) fn press(&self, scans: &[u8], ms: u64) -> Result<()> {
        let mut held = Held(Vec::with_capacity(scans.len()));
        for &scan in scans {
            self.check()?;
            if scan == 0 {
                return Err("按键未识别".into());
            }
            emit(keyboard(scan, false))?;
            held.0.push(keyboard(scan, true));
            if scans.len() > 1 {
                sleep(Duration::from_millis(32));
            }
        }
        sleep(Duration::from_millis(ms));
        drop(held);
        Ok(())
    }
    pub(super) fn menu_key(&self, v: u16) -> Result<()> {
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
                let x = (p.x - o.x) as f64 / self.size.0 as f64;
                let y = (p.y - o.y) as f64 / self.size.1 as f64;
                if (0.27..0.84).contains(&x) && (0.35..0.98).contains(&y) {
                    let safe = self.point(self.size.0 / 5, self.size.1 / 3)?;
                    unsafe {
                        SetCursorPos(safe.x, safe.y);
                    }
                }
            }
        }
        self.press(&[scan], 50)?;
        sleep(Duration::from_millis(50));
        Ok(())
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
            sleep(Duration::from_millis(48));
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
        step: crate::route::Step,
        keys: [u8; 5],
        origin: (Point, Instant),
    ) -> Result<()> {
        use crate::route::Step;
        let valid = |track: &crate::route::Track| {
            !track.fault && track.epoch == epoch && track.keys.motion() == Some(keys)
        };
        let room = {
            let track = feed.lock().unwrap();
            if !valid(&track) || track.pos != Some(origin) {
                return Ok(());
            }
            track.place.ok_or("未确认移动地图")?.1
        };
        if !long_step(room, target, origin.0, step) {
            return self.motion(step, keys);
        }
        let scan = keys[if step == Step::Left { 1 } else { 2 }];
        if scan == 0 {
            return Err("未识别方向键".into());
        }
        self.check()?;
        let start = Instant::now();
        let mut previous = origin;
        let mut last_feedback = start;
        let mut last_gain = start;
        emit(keyboard(scan, false))?;
        let _held = Held(vec![keyboard(scan, true)]);
        let gap = Duration::from_millis(650);
        while start.elapsed() < Duration::from_secs(12) && last_feedback.elapsed() < gap {
            sleep(Duration::from_millis(15));
            self.check()?;
            let current = {
                let track = feed.lock().unwrap();
                if !valid(&track) || !track.grounded || track.place.map(|p| p.1) != Some(room) {
                    break;
                }
                let Some(value) = track.pos else { break };
                value
            };
            if current.1 <= previous.1 {
                continue;
            }
            if current.1.elapsed() > gap || !long_step(room, target, current.0, step) {
                break;
            }
            let delta = (current.0).0 - (previous.0).0;
            let gain = if step == Step::Left { -delta } else { delta };
            if gain < -1 {
                break;
            }
            if gain > 1 {
                last_gain = Instant::now();
            } else if last_gain.elapsed() >= Duration::from_millis(1200) {
                return Err("移动受阻，已保留进度".into());
            }
            last_feedback = Instant::now();
            previous = current;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hold_never_crosses_a_portal_or_changes_floor() {
        use crate::route::Step::*;
        assert!(long_step(0, 1, (280, 3), Right));
        assert!(long_step(0, 1, (790, 3), Left));
        assert!(!long_step(0, 1, (495, 3), Right));
        assert!(!long_step(0, 1, (552, 3), Left));
        assert!(!long_step(0, 1, (524, 3), Portal));
        assert!(!long_step(0, 1, (250, -135), Right));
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
