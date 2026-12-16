//! Windows foreground scanner input. Store the window identity, never its screen origin.
use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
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
    pub(super) fn focused(&self) -> bool {
        unsafe { GetForegroundWindow() as usize == self.hwnd && IsIconic(self.hwnd as HWND) == 0 }
    }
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
    fn guard(&self) -> Result<u32> {
        if self
            .target
            .as_ref()
            .is_some_and(|t| t.stop.load(Ordering::Acquire))
        {
            return Err("扫描已停止".into());
        }
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(self.hwnd, &mut pid) };
        if thread == 0
            || pid != self.pid
            || unsafe { GetForegroundWindow() != self.hwnd || IsIconic(self.hwnd) != 0 }
        {
            return Err("已切出游戏，扫描停止".into());
        }
        if unsafe { GetAsyncKeyState(VK_F12.into()) < 0 || GetAsyncKeyState(VK_F9.into()) < 0 } {
            return Err("已按停止键结束扫描".into());
        }
        if client_size(self.hwnd)? != self.size {
            return Err("游戏窗口尺寸已改变，请重新开始扫描".into());
        }
        Ok(thread)
    }
    pub(super) fn wait_for_drag(&self) -> Result<Duration> {
        let start = Instant::now();
        let mut moved = false;
        loop {
            let id = self.guard()?;
            let mut info: GUITHREADINFO = unsafe { std::mem::zeroed() };
            info.cbSize = size_of::<GUITHREADINFO>() as u32;
            let moving =
                unsafe { GetGUIThreadInfo(id, &mut info) != 0 && info.flags & GUI_INMOVESIZE != 0 };
            if !moving {
                if moved {
                    sleep(Duration::from_millis(90));
                    self.guard()?;
                    return Ok(start.elapsed());
                }
                return Ok(Duration::ZERO);
            }
            moved = true;
            sleep(Duration::from_millis(30))
        }
    }
    pub(super) fn check(&self) -> Result<()> {
        self.wait_for_drag().map(|_| ())
    }
    pub(super) fn point(&self, x: i32, y: i32) -> Result<POINT> {
        self.check()?;
        let pt = point_on_screen(self.hwnd, x, y)?;
        if unsafe { WindowFromPoint(pt) } != self.hwnd {
            return Err("目标被遮挡".into());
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
                    return Err("鼠标位置已改变，已停止点击".into());
                }
                stable = true;
                break;
            }
            if !stable {
                return Err("游戏窗口尚未稳定".into());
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
}
#[cfg(test)]
mod tests {
    use super::*;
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
