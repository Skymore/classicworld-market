//! The website screen reader's debug frames: while sharing, the player presses 「上传画面」 and
//! the frame shared at that moment (PNG) and the reader's state are kept here, so a frame the
//! reader cannot read can be replayed. Signed in or not; no read route; kept 14 days under a
//! total size cap, in shared_data/screen-debug as <unix>_<random>.png and .json.
use crate::{
    api::{error, ClientAddr},
    unix_now, AppState,
};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime},
};

/// A 4K frame as PNG is 5-20 MB.
pub const MAX_FILE: usize = 32 * 1024 * 1024;
const MAX_META: usize = 8 * 1024;
const RETENTION: Duration = Duration::from_secs(14 * 86400);
const CAPACITY: u64 = 4 * 1024 * 1024 * 1024;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
static STORAGE: Mutex<()> = Mutex::new(());

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/grind/screen/debug",
        post(upload).layer(DefaultBodyLimit::max(MAX_FILE)),
    )
}

fn root() -> PathBuf {
    PathBuf::from("shared_data/screen-debug")
}

/// Drops files past the retention, then keeps `body` if it fits under the cap.
fn save(root: &Path, id: &str, body: &[u8], meta: &Value, now: SystemTime) -> std::io::Result<()> {
    let _guard = STORAGE
        .lock()
        .map_err(|_| std::io::Error::other("debug storage lock unavailable"))?;
    std::fs::create_dir_all(root)?;
    let mut used = 0;
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if !metadata.is_file() {
            continue;
        }
        let age = now.duration_since(metadata.modified()?).unwrap_or_default();
        if age >= RETENTION {
            std::fs::remove_file(entry.path())?;
        } else {
            used += metadata.len();
        }
    }
    if used + body.len() as u64 > CAPACITY {
        return Err(std::io::Error::other("debug storage full"));
    }
    std::fs::write(root.join(format!("{id}.png")), body)?;
    std::fs::write(
        root.join(format!("{id}.json")),
        serde_json::to_vec_pretty(meta).unwrap_or_default(),
    )?;
    Ok(())
}

/// `POST /api/v1/grind/screen/debug` with the PNG as the body and the reader's state as JSON
/// in `X-Screen-Debug` (ASCII; the page escapes the rest).
async fn upload(
    State(state): State<AppState>,
    ClientAddr(addr): ClientAddr,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !crate::contributors::origin_ok(&state, &headers) {
        return error(StatusCode::FORBIDDEN, "invalid_request");
    }
    if !state.limiter.allow(&format!("grind-screen-debug:{addr}"), 3) {
        return error(StatusCode::TOO_MANY_REQUESTS, "Rate limited");
    }
    if body.len() > MAX_FILE {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "Frame too large");
    }
    if !body.starts_with(PNG) {
        return error(StatusCode::BAD_REQUEST, "Invalid frame");
    }
    let meta = headers
        .get("x-screen-debug")
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.len() <= MAX_META)
        .and_then(|v| serde_json::from_str::<Value>(v).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let now = unix_now();
    let mut random = [0u8; 4];
    getrandom::getrandom(&mut random).expect("rng");
    let id = format!("{now}_{}", hex::encode(random));
    let meta = json!({"received_at": now, "bytes": body.len(), "reader": meta});
    let name = id.clone();
    match tokio::task::spawn_blocking(move || save(&root(), &name, &body, &meta, SystemTime::now())).await {
        Ok(Ok(())) => Json(json!({"ok": true, "id": id})).into_response(),
        _ => error(StatusCode::SERVICE_UNAVAILABLE, "Debug storage temporarily unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_new_frames_and_drops_old_ones() {
        let dir = std::env::temp_dir().join(format!("screen-debug-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let now = SystemTime::now();
        save(&dir, "1_a", b"\x89PNG\r\n\x1a\nx", &json!({"miss": "label"}), now).unwrap();
        assert!(dir.join("1_a.png").exists());
        assert!(std::fs::read_to_string(dir.join("1_a.json")).unwrap().contains("label"));
        // Two weeks later the first is gone.
        save(&dir, "2_b", b"\x89PNG\r\n\x1a\ny", &json!({}), now + RETENTION + Duration::from_secs(1)).unwrap();
        assert!(!dir.join("1_a.png").exists());
        assert!(dir.join("2_b.png").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
