//! The grind tracker's reader for the browser, with a plain C ABI so the
//! page needs no generated bindings (web/grind/reader-worker.js is the glue).
//!
//! One session per module instance:
//! - `frame_buffer(len)`: a buffer of `len` bytes for the next RGBA frame;
//! - `push(width, height, ts_ms)`: reads the frame in that buffer, returns the
//!   length of the JSON result (`GrindStep`, or `{"error": ...}`) at `result()`;
//! - `reset()`: forgets the label's place and the map.

use std::cell::RefCell;

use market_core::reader::grind::GrindSession;
use market_core::reader::Rgba;

#[derive(Default)]
struct State {
    session: GrindSession,
    frame: Vec<u8>,
    out: Vec<u8>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// The JSON of reading `rgba`.
pub fn read(session: &mut GrindSession, rgba: &[u8], width: u32, height: u32, ts_ms: f64) -> String {
    match Rgba::new(rgba, width as usize, height as usize) {
        Ok(img) => serde_json::to_string(&session.push(&img, ts_ms))
            .unwrap_or_else(|e| serde_json::json!({ "error": e.to_string() }).to_string()),
        Err(e) => serde_json::json!({ "error": e.to_string() }).to_string(),
    }
}

#[no_mangle]
pub extern "C" fn frame_buffer(len: usize) -> *mut u8 {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.frame.resize(len, 0);
        s.frame.as_mut_ptr()
    })
}

#[no_mangle]
pub extern "C" fn push(width: u32, height: u32, ts_ms: f64) -> usize {
    STATE.with(|s| {
        let s = &mut *s.borrow_mut();
        s.out = read(&mut s.session, &s.frame, width, height, ts_ms).into_bytes();
        s.out.len()
    })
}

#[no_mangle]
pub extern "C" fn result() -> *const u8 {
    STATE.with(|s| s.borrow().out.as_ptr())
}

#[no_mangle]
pub extern "C" fn reset() {
    STATE.with(|s| s.borrow_mut().session = GrindSession::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_and_bad_frames() {
        let mut session = GrindSession::default();
        let v: serde_json::Value =
            serde_json::from_str(&read(&mut session, &vec![0u8; 64 * 48 * 4], 64, 48, 0.0)).unwrap();
        assert!(v["status"].is_null());
        assert_eq!(v["miss"], "blank");
        assert_eq!(v["templates"], "status-3");
        let v: serde_json::Value = serde_json::from_str(&read(&mut session, &[0; 10], 2, 2, 0.0)).unwrap();
        assert!(v["error"].as_str().unwrap().contains("needs 16"));
    }

    #[test]
    fn through_the_buffer() {
        let len = 32 * 32 * 4;
        let ptr = frame_buffer(len);
        assert!(!ptr.is_null());
        let n = push(32, 32, 0.0);
        let json = STATE.with(|s| String::from_utf8(s.borrow().out.clone()).unwrap());
        assert_eq!(json.len(), n);
        assert!(json.contains("\"status\":null"));
        reset();
    }
}
