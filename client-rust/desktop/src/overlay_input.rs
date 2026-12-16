//! Fallback for clicks delivered to the nonactivating overlay host instead
//! of its WebView child. Child clicks keep their ordinary DOM path.
use crate::Result;
use serde::Deserialize;
use serde_json::{json, Value};
use std::cell::RefCell;
use windows_sys::Win32::{
    Foundation::*,
    UI::{HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
#[derive(Deserialize)]
struct Region {
    id: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}
#[derive(Default)]
struct Pointer {
    areas: Vec<Region>,
    pressed: Option<String>,
}
thread_local! {static POINTER:RefCell<Pointer>=RefCell::new(Pointer::default());}
impl Pointer {
    fn hit(&self, x: i32, y: i32, dpi: u32) -> Option<&str> {
        if dpi == 0 {
            return None;
        }
        let (x, y) = ((x as i64) * 96, (y as i64) * 96);
        let s = i64::from(dpi);
        self.areas
            .iter()
            .find(|r| {
                let (left, top) = (i64::from(r.x) * s, i64::from(r.y) * s);
                (left..left + i64::from(r.w) * s).contains(&x)
                    && (top..top + i64::from(r.h) * s).contains(&y)
            })
            .map(|r| r.id.as_str())
    }
    fn release(&mut self, x: i32, y: i32, dpi: u32) -> Option<String> {
        let id = self.pressed.take()?;
        (self.hit(x, y, dpi) == Some(&id)).then_some(id)
    }
}
pub fn regions(v: &Value) -> Result<Value> {
    let items: Vec<Region> = serde_json::from_value(v.clone())?;
    if items.len() > 32
        || items.iter().any(|r| {
            !matches!(r.id.as_str(), "pause" | "end" | "buff_sound" | "update")
                || !(1..=4096).contains(&r.w)
                || !(1..=4096).contains(&r.h)
        })
    {
        return Err("浮窗按钮数据无效".into());
    }
    POINTER.with_borrow_mut(|p| p.areas = items);
    Ok(json!(true))
}
pub unsafe extern "system" fn handler(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as isize,
        WM_CAPTURECHANGED | WM_CANCELMODE | WM_DESTROY => {
            POINTER.with_borrow_mut(|p| p.pressed = None)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP => {
            if crate::settings::current().overlay.mouse_through || IsWindowVisible(h) == 0 {
                return 0;
            }
            let (x, y, dpi) = (l as i16 as i32, (l >> 16) as i16 as i32, GetDpiForWindow(h));
            if msg == WM_LBUTTONDOWN {
                let held = POINTER.with_borrow_mut(|p| {
                    p.pressed = p.hit(x, y, dpi).map(str::to_owned);
                    p.pressed.is_some()
                });
                if held {
                    SetCapture(h);
                } else {
                    let owner = GetWindow(h, GW_OWNER);
                    if !owner.is_null() {
                        let _ = crate::desktop::command(owner, true, "drag", "", &Value::Null);
                    }
                }
            } else {
                let id = POINTER.with_borrow_mut(|p| p.release(x, y, dpi));
                if GetCapture() == h {
                    ReleaseCapture();
                }
                if let Some(id) = id {
                    crate::web::post(true, json!({"press":id}));
                }
            }
            return 0;
        }
        _ => (),
    }
    DefWindowProcW(h, msg, w, l)
}
#[test]
fn hit_is_dpi_scaled_and_release_must_match() -> Result<()> {
    regions(&json!([{"id":"pause","x":10,"y":2,"w":20,"h":10}]))?;
    POINTER.with_borrow_mut(|p| {
        assert_eq!(p.hit(15, 3, 144), Some("pause"));
        assert_eq!(p.hit(45, 3, 144), None);
        p.pressed = Some("pause".into());
        assert!(p.release(45, 3, 144).is_none());
        p.pressed = Some("pause".into());
        assert_eq!(p.release(44, 3, 144).as_deref(), Some("pause"));
        assert!(p.release(44, 3, 144).is_none());
    });
    assert!(regions(&json!([{"id":"unknown","x":1,"y":1,"w":2,"h":2}])).is_err());
    Ok(())
}
