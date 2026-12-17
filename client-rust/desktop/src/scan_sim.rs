//! Opt-in offline replay for the public tour entry point. Only the geometry
//! of a hidden process-owned test window is real. No input, game, account,
//! socket or app data is used. Build this module only in the test binary.
#![allow(non_snake_case)]
use super::*;
use crate::{
    assignment::{BEAT, CLAIM, RELEASE},
    channels::Tour,
    route::Feed,
};
use serde_json::{json, Value};
use std::{cell::RefCell, fs, path::PathBuf, sync::Arc};

thread_local! {static DRIVER: RefCell<Option<Driver>> = const {RefCell::new(None)};}
pub(crate) fn active() -> bool {
    DRIVER.with_borrow(Option::is_some)
}
fn drive<T>(f: impl FnOnce(&mut Driver) -> T) -> T {
    DRIVER.with_borrow_mut(|d| f(d.as_mut().expect("no scanner fixture")))
}
pub(crate) fn checkpoint() -> Option<PathBuf> {
    DRIVER.with_borrow(|d| d.as_ref().map(|d| d.file.clone()))
}
pub(crate) fn assignment(path: &str, token: Option<&str>, body: Option<Value>) -> Result<Value> {
    assert_eq!(token, Some("fixture"));
    let b = body.unwrap();
    assert_eq!(b["session_id"], "local");
    match path {
        CLAIM => drive(|d| {
            assert_eq!(b["resume_room"], d.room);
            assert_eq!(b["resume_round"], "27");
            d.claims += 1;
            Ok(
                json!({"assignment":{"room":d.room,"round_id":"27","lease_id":"local","ttl_seconds":30}}),
            )
        }),
        BEAT | RELEASE => {
            assert_eq!(b["lease_id"], "local");
            if path == RELEASE {
                drive(|d| d.releases += 1);
            }
            Ok(json!({"ok":true,"ttl_seconds":30}))
        }
        _ => panic!("unexpected API in tour test"),
    }
}

#[derive(Debug, PartialEq)]
enum Scene {
    Field,
    Menu,
    Grid,
    Picked,
    Shop,
}
struct Driver {
    hwnd: HWND,
    file: PathBuf,
    feed: Arc<Feed>,
    scene: Scene,
    field: Vec<u8>,
    menu: Vec<u8>,
    selector: Vec<u8>,
    channel: u8,
    room: u8,
    claims: usize,
    releases: usize,
    cursor: Point,
    moved: bool,
    moving: u8,
    hidden_at: Option<Instant>,
    reconnect_at: Option<Instant>,
    interrupt_before_return: bool,
    interrupted: bool,
    read_attempts: u32,
    clicks: Vec<Point>,
    key: Option<u16>,
    keys: Vec<u16>,
}
impl Driver {
    fn frame(&self) -> Result<Vec<u8>> {
        match self.scene {
            Scene::Field | Scene::Shop => Ok(self.field.clone()),
            Scene::Menu => Ok(self.menu.clone()),
            Scene::Grid if self.channel == 36 => Ok(self.selector.clone()),
            Scene::Grid | Scene::Picked => {
                // The private sample is CH36, uncropped. Model just the
                // button state changes produced by the Right/Return pair.
                let mut data = self.selector.clone();
                let picked = self.scene == Scene::Picked;
                for ch in 36..=38 {
                    let rgb = if ch == self.channel + u8::from(picked) {
                        [32, 138, 225]
                    } else if ch == self.channel {
                        [78; 3]
                    } else {
                        [174; 3]
                    };
                    let left = 616 + 70 * usize::from(ch - 36);
                    for y in 432..451 {
                        for x in left..left + 66 {
                            let i = 4 * (y * 1366 + x);
                            data[i..i + 3].copy_from_slice(&rgb);
                        }
                    }
                }
                Ok(data)
            }
        }
    }
    fn key_down(&mut self, scan: u16) {
        assert!(self.key.replace(scan).is_none());
        self.keys.push(scan);
        self.scene = match (&self.scene, scan) {
            (Scene::Field, 1) => Scene::Menu,
            (Scene::Menu, 28) => Scene::Grid,
            (Scene::Grid, 77) => Scene::Picked,
            (Scene::Picked, 1) if self.interrupted => Scene::Field,
            (Scene::Picked, 28) => {
                self.channel += 1;
                assert!(self.channel <= 38);
                let mut t = self.feed.lock().unwrap();
                if self.channel == 38 {
                    // A second interruption after key-down: the old
                    // connection ends before the key has been released.
                    t.invalidate("37");
                    t.connected = false;
                    self.reconnect_at = Some(Instant::now());
                } else {
                    t.enter(
                        &self.channel.to_string(),
                        Some((self.channel, 80002000 + u32::from(self.room))),
                        true,
                    );
                }
                Scene::Field
            }
            (Scene::Shop, 1) => {
                self.feed
                    .lock()
                    .unwrap()
                    .shop_signal(&[0x7a, 5, 3, 0, 0, 0, 0, 0, 0, 0]);
                Scene::Field
            }
            _ => panic!("unexpected scan code {scan} in {:?}", self.scene),
        };
    }
    fn click(&mut self) {
        assert!(self.moved && self.moving == 0 && self.hidden_at.is_none());
        assert_eq!(self.channel, 38);
        assert_eq!(self.scene, Scene::Field);
        self.clicks.push((self.cursor.0 - 220, self.cursor.1 - 120));
        if self.clicks.len() == 2 {
            self.scene = Scene::Shop;
            let mut t = self.feed.lock().unwrap();
            let mut open = [0; 21];
            open[..3].copy_from_slice(&[0x7a, 5, 2]);
            open[18] = 1;
            open[20] = 65;
            t.shop_signal(&open);
            t.shops += 1;
            t.listing = json!({"complete":true,"items":[]});
            t.shop_signal(&[0x7b, 5, 0, 0, 0, 0, 0, 0]);
        }
    }
}

pub(super) unsafe fn GetAsyncKeyState(_: i32) -> i16 {
    0
}
pub(super) unsafe fn GetCursorPos(p: &mut POINT) -> i32 {
    if !active() {
        return 0;
    }
    (p.x, p.y) = drive(|d| d.cursor);
    1
}
pub(super) unsafe fn GetForegroundWindow() -> HWND {
    drive(|d| {
        if d.reconnect_at
            .is_some_and(|at| at.elapsed() >= Duration::from_millis(650))
        {
            let mut track = d.feed.lock().unwrap();
            track.connected = true;
            track.enter("38", Some((38, 80002000 + u32::from(d.room))), true);
            d.reconnect_at = None;
        }
        if let Some(at) = d.hidden_at {
            if at.elapsed() < Duration::from_millis(5400) {
                return std::ptr::null_mut();
            }
            d.hidden_at = None;
        }
        d.hwnd
    })
}
pub(super) unsafe fn WindowFromPoint(_: POINT) -> HWND {
    drive(|d| d.hwnd)
}
pub(super) unsafe fn GetGUIThreadInfo(_: u32, info: &mut GUITHREADINFO) -> i32 {
    drive(|d| {
        if d.interrupt_before_return {
            info.flags = GUI_INMOVESIZE;
            d.interrupt_before_return = false;
            d.interrupted = true;
        } else if d.moving > 0 {
            info.flags = GUI_INMOVESIZE;
            d.moving -= 1;
            if d.moving == 0 {
                d.hidden_at = Some(Instant::now());
            }
        }
    });
    1
}
pub(super) unsafe fn SetCursorPos(x: i32, y: i32) -> i32 {
    drive(|d| {
        d.cursor = (x, y);
        // Start a drag exactly between the first cursor placement and
        // the input adapter's final recheck. That click must be abandoned.
        if !d.moved {
            assert_eq!(d.channel, 38);
            assert_eq!(d.scene, Scene::Field);
            unsafe {
                assert_eq!(IsWindowVisible(d.hwnd), 0);
                assert_ne!(
                    SetWindowPos(
                        d.hwnd,
                        std::ptr::null_mut(),
                        220,
                        120,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER
                    ),
                    0
                );
            }
            d.moved = true;
            d.moving = 2;
        }
    });
    1
}
pub(super) unsafe fn SendInput(n: u32, input: &INPUT, _: i32) -> u32 {
    assert_eq!(n, 1);
    drive(|d| match input.r#type {
        INPUT_KEYBOARD => {
            let k = unsafe { input.Anonymous.ki };
            if k.dwFlags & KEYEVENTF_KEYUP == 0 {
                d.key_down(k.wScan);
            } else {
                assert_eq!(d.key.take(), Some(k.wScan));
            }
        }
        INPUT_MOUSE => match unsafe { input.Anonymous.mi.dwFlags } {
            MOUSEEVENTF_LEFTDOWN => d.click(),
            MOUSEEVENTF_LEFTUP => (),
            _ => panic!("unexpected mouse event"),
        },
        _ => panic!("unexpected input"),
    });
    1
}
pub(super) fn pixels(hwnd: HWND) -> Result<(Vec<u8>, usize, usize)> {
    drive(|d| {
        assert_eq!(hwnd, d.hwnd);
        d.read_attempts += 1;
        if d.read_attempts <= 2 {
            return Err(std::io::Error::other("temporary screen read failure").into());
        }
        Ok((d.frame()?, 1366, 768))
    })
}

struct Scope(HWND);
impl Drop for Scope {
    fn drop(&mut self) {
        if let Some(d) = DRIVER.take() {
            let _ = fs::remove_file(d.file);
        }
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

#[test]
#[ignore = "requires private local field.png, menu0.rgba and menu1.rgba fixtures"]
fn tour_claim_connect_switch_drag_resume_and_close() -> Result<()> {
    let root =
        PathBuf::from(std::env::var_os("ONEBANANA_SCAN_FIXTURE").ok_or("missing private fixture")?);
    let (field, w, h) = crate::scanner::decode_png(&root.join("field.png"))?;
    assert_eq!((w, h), (1366, 768));
    let view = Rgba::new(&field, w, h)?;
    let mut reader = Session::default();
    reader.push(&view, 1000.);
    reader.push(&view, 2000.);
    let room = reader
        .push(&view, 3000.)
        .status
        .room
        .ok_or("fixture room not visible")?;
    let feed = Arc::new(Feed::default());
    {
        let mut t = feed.lock().unwrap();
        t.listening = true;
        t.connected = true;
    }
    let hwnd = unsafe {
        CreateWindowExW(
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
        )
    };
    assert!(!hwnd.is_null());
    let _scope = Scope(hwnd);
    let target = Target::fixture(hwnd);
    let file =
        std::env::temp_dir().join(format!("scan-fixture-{}.json", crate::account::random()?));
    DRIVER.set(Some(Driver {
        hwnd,
        file,
        feed: feed.clone(),
        scene: Scene::Field,
        field,
        menu: fs::read(root.join("menu0.rgba"))?,
        selector: fs::read(root.join("menu1.rgba"))?,
        channel: 36,
        room,
        claims: 0,
        releases: 0,
        cursor: (20, 30),
        moved: false,
        moving: 0,
        hidden_at: None,
        reconnect_at: None,
        interrupt_before_return: false,
        interrupted: false,
        read_attempts: 0,
        clicks: Vec::new(),
        key: None,
        keys: Vec::new(),
    }));
    assert!(active());
    let mut saved = Tour::default();
    saved.room = room;
    saved.channel = 38;
    saved.round_id = Some("27".into());
    saved.save()?;
    let mut status = Vec::new();
    let start = Instant::now();
    let result = tour(
        |s| {
            // The foreground check for Return must abort the first
            // selection, clear the stale dialog, and re-read it.
            drive(|d| {
                if !d.interrupted && d.channel == 37 && d.scene == Scene::Picked {
                    d.interrupt_before_return = true;
                }
            });
            if status.last() != Some(&s) {
                eprintln!("{s}");
                status.push(s);
            }
            start.elapsed() < Duration::from_secs(45)
                && Tour::load().unwrap().unwrap().visited(NATIVE).is_empty()
        },
        None,
        Some(target),
        feed,
    )?;
    assert_eq!(result, "已停止");
    assert!(status.iter().any(|s| s.contains("停稳")));
    assert!(status.iter().any(|s| s.contains("已暂停")));
    assert!(status.iter().any(|s| s.contains("连接恢复")));
    assert!(!status.iter().any(|s| s.contains("键位")));
    let progress = Tour::load()?.unwrap();
    assert_eq!(progress.visited(NATIVE).len(), 1);
    drive(|d| {
        assert_eq!((d.claims, d.releases), (2, 2));
        assert_eq!(d.keys, [1, 28, 77, 28, 1, 28, 77, 1, 1, 28, 77, 28, 1]);
        assert!(d.read_attempts > 2);
        assert!(d.key.is_none());
        assert_eq!(d.clicks, [progress.visited(NATIVE)[0]; 2]);
    });
    Ok(())
}
