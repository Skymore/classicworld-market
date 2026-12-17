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
            if d.from_entrance && d.claims == 0 {
                assert!(b.get("resume_room").is_none() && b.get("resume_round").is_none());
            } else {
                assert_eq!(b["resume_room"], d.room);
                assert_eq!(b["resume_round"], "27");
            }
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
    Picked(u8),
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
    from_entrance: bool,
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
// Exercise the real movement decoder, including the discontinuity at
// the local portal. Only the mock game supplies these positions.
fn position(t: &mut crate::route::Track, start: (i16, i16), end: (i16, i16)) {
    let mut d = [0; 57];
    d[24] = 1;
    d[35] = 1;
    d[47] = 17;
    for (p, n) in [(16, start.0), (18, start.1), (27, end.0), (29, end.1)] {
        d[p..p + 2].copy_from_slice(&n.to_le_bytes());
    }
    t.position("37", &d);
    assert_eq!(t.pos.unwrap().0, (i32::from(end.0), i32::from(end.1)));
    assert!(t.grounded);
}
impl Driver {
    fn goal(&self) -> u8 {
        if self.from_entrance {
            1
        } else {
            38
        }
    }
    fn key_up(&mut self, scan: u16) {
        assert_eq!(self.key.take(), Some(scan));
        if !self.from_entrance || self.scene != Scene::Field || !matches!(scan, 72 | 75 | 77) {
            return;
        }
        let mut t = self.feed.lock().unwrap();
        assert_eq!(t.place, Some((37, 0)));
        match (t.pos.unwrap().0, scan) {
            ((524, 4), 75) => position(&mut t, (524, 4), (411, 4)),
            ((411, 4), 72) => position(&mut t, (416, -236), (416, -236)),
            ((416, -236), 77) => position(&mut t, (416, -236), (822, -236)),
            ((822, -236), 72) => t.enter("37", Some((37, 80002009)), false),
            other => panic!("unexpected entrance step {other:?}"),
        }
    }
    fn frame(&self) -> Result<Vec<u8>> {
        match self.scene {
            Scene::Field | Scene::Shop => Ok(self.field.clone()),
            Scene::Menu => Ok(self.menu.clone()),
            Scene::Grid if self.channel == 36 => Ok(self.selector.clone()),
            Scene::Grid | Scene::Picked(_) => {
                // Keep the uncropped CH36 screenshot. Change only button
                // colours so the real recognizer has to read each new focus.
                let mut data = self.selector.clone();
                let selected = if let Scene::Picked(ch) = self.scene {
                    ch
                } else {
                    self.channel
                };
                for ch in 1..=40 {
                    let rgb = if ch == selected {
                        [32, 138, 225]
                    } else if ch == self.channel {
                        [78; 3]
                    } else {
                        [174; 3]
                    };
                    let left = 406 + 70 * usize::from((ch - 1) % 8);
                    let top = 344 + 22 * usize::from((ch - 1) / 8);
                    for y in top..top + 19 {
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
            (Scene::Field, 72 | 75 | 77) if self.from_entrance => Scene::Field,
            (Scene::Menu, 28) => Scene::Grid,
            (Scene::Grid, 77) => Scene::Picked(self.channel + 1),
            (Scene::Grid, 75) => Scene::Picked(self.channel - 1),
            (Scene::Picked(n), 75) if *n > 1 => Scene::Picked(n - 1),
            (Scene::Picked(_), 1) if self.interrupted => Scene::Field,
            (Scene::Picked(n), 28) => {
                assert_eq!(*n, if self.channel == 36 { 37 } else { self.goal() });
                self.channel = *n;
                let mut t = self.feed.lock().unwrap();
                if self.channel == self.goal() {
                    // A second interruption after key-down: the old
                    // connection ends before the key has been released.
                    t.invalidate("37");
                    t.connected = false;
                    self.reconnect_at = Some(Instant::now());
                } else if self.from_entrance {
                    assert_eq!(self.room, 9);
                    t.enter("37", Some((37, 80002000)), true);
                    t.keys.server(&[0xf5, 5, 1, 1, 1, 1, 0]);
                    t.keys.edit(&[0, 0, 3, 1]);
                    position(&mut t, (524, 4), (524, 4));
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
        assert_eq!(self.channel, self.goal());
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
            track.enter(
                &d.channel.to_string(),
                Some((d.channel, 80002000 + u32::from(d.room))),
                true,
            );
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
            assert_eq!(d.channel, d.goal());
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
                d.key_up(k.wScan);
                // Interrupt on the first arrow release, including inside a
                // batch with no screenshots or UI callbacks between keys.
                if !d.interrupted && d.channel == 37 && matches!(d.scene, Scene::Picked(_)) {
                    d.interrupt_before_return = true;
                }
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
        let mut data = d.frame()?;
        // The menu fixture came from room 17. Keep a last view of that
        // room until the portal, then use room 9's minimap consistently
        // across the field and both menus.
        let in_lobby = d.from_entrance && d.feed.lock().unwrap().place.is_none_or(|(_, r)| r == 0);
        let minimap = if in_lobby { &d.selector } else { &d.field };
        for y in 0..260 {
            let start = 4 * y * 1366;
            let area = start..start + 4 * 370;
            data[area.clone()].copy_from_slice(&minimap[area]);
        }
        Ok((data, 1366, 768))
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
    run_tour(false)
}

#[test]
#[ignore = "requires private local room 9 and channel selector fixtures"]
fn tour_from_entrance_through_local_portal_to_first_shop() -> Result<()> {
    run_tour(true)
}

fn run_tour(from_entrance: bool) -> Result<()> {
    let root =
        PathBuf::from(std::env::var_os("ONEBANANA_SCAN_FIXTURE").ok_or("missing private fixture")?);
    let (field, w, h) = crate::scanner::decode_png(&root.join("field.png"))?;
    assert_eq!((w, h), (1366, 768));
    let view = Rgba::new(&field, w, h)?;
    let targets = scan_stalls::Detector::for_client(NATIVE)?.inspect(&view, true)?;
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
        from_entrance,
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
    if !from_entrance {
        let mut saved = Tour::default();
        saved.room = room;
        saved.channel = 38;
        saved.round_id = Some("27".into());
        saved.save()?;
    }
    let mut status = Vec::new();
    let start = Instant::now();
    let result = tour(
        |s| {
            if status.last() != Some(&s) {
                eprintln!("{s}");
                status.push(s);
            }
            start.elapsed() < Duration::from_secs(90)
                && Tour::load()
                    .unwrap()
                    .is_none_or(|t| t.visited(NATIVE).is_empty())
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
        let mut expected = vec![1, 28, 77, 28];
        if from_entrance {
            expected.extend([75, 72, 77, 72]); // walk, go upstairs, walk, enter room 9
            expected.extend([1, 28, 75, 1, 1, 28]);
            expected.extend([75; 36]); // CH37 to CH1 crosses four row boundaries.
            expected.extend([28, 1]);
        } else {
            expected.extend([1, 28, 77, 1, 1, 28, 77, 28, 1]);
        }
        assert_eq!(progress.channel, d.goal());
        assert_eq!(d.keys, expected);
        assert!(d.read_attempts > 2);
        assert!(d.key.is_none());
        let clicked = progress.visited(NATIVE)[0];
        let [l, t, r, b] = targets.iter().find(|s| s.click == clicked).unwrap().region;
        assert_eq!(d.clicks.len(), 2);
        assert_eq!(d.clicks[0], d.clicks[1]);
        let (x, y) = d.clicks[0];
        assert!((l..r).contains(&x) && (t..b).contains(&y));
    });
    Ok(())
}
