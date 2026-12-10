//! The buff tray on a real 1366x768 frame (2026-12-07 recording): minutes at the icons' bottom
//! left, seconds in yellow under a minute, the light stone wall behind the tray not an icon,
//! icons over a light sky (Rocky Road III) found by their border, not the map around it;
//! and a buff keeps its id as the tray reorders. Frames as the page gets them (a video track:
//! colour per 2x2 pixels, the game stretched 1.87x and placed by a scale known to 0.01).

use market_core::reader::buffs::{read_buffs, BuffTracker};
use market_core::reader::status::Label;
use market_core::reader::RgbaBuf;
use serde::Deserialize;

#[derive(Deserialize)]
struct At {
    x: usize,
    y: usize,
    scale: f64,
}

#[derive(Deserialize)]
struct Case {
    file: String,
    frame: [usize; 2],
    at: [usize; 2],
    w: usize,
    h: usize,
    label: At,
    buffs: Vec<[Option<u32>; 2]>,
}

fn cases() -> Vec<(Case, RgbaBuf)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/status");
    let cases: Vec<Case> = serde_json::from_str(&std::fs::read_to_string(dir.join("buffs.json")).unwrap()).unwrap();
    cases
        .into_iter()
        .map(|c| {
            let rgb = std::fs::read(dir.join(&c.file)).unwrap();
            let mut img = RgbaBuf::filled(c.frame[0], c.frame[1], [10, 10, 10]);
            for y in 0..c.h {
                for x in 0..c.w {
                    let i = (y * c.w + x) * 3;
                    img.set(c.at[0] + x, c.at[1] + y, [rgb[i], rgb[i + 1], rgb[i + 2]]);
                }
            }
            (c, img)
        })
        .collect()
}

#[test]
fn reads_minutes_and_seconds() {
    for (c, img) in cases() {
        let label = Label { x: c.label.x, y: c.label.y, scale: c.label.scale, score: 1.0 };
        let got: Vec<[Option<u32>; 2]> = read_buffs(&img.view(), label).iter().map(|b| [b.minutes, b.seconds]).collect();
        assert_eq!(got, c.buffs, "{}", c.file);
    }
}

#[test]
fn a_buff_keeps_its_id() {
    let mut tracker = BuffTracker::default();
    let cases = cases();
    let label = |c: &Case| Label { x: c.label.x, y: c.label.y, scale: c.label.scale, score: 1.0 };
    let first = tracker.push(&read_buffs(&cases[0].1.view(), label(&cases[0].0)));
    assert!(first.iter().all(|b| b.icon.is_some()), "new ones carry their picture");
    let later = tracker.push(&read_buffs(&cases[1].1.view(), label(&cases[1].0)));
    // 20 s later the tray is in the same order: the same ids, no pictures sent again.
    assert_eq!(first.iter().map(|b| b.id).collect::<Vec<_>>(), later.iter().map(|b| b.id).collect::<Vec<_>>());
    assert!(later.iter().all(|b| b.icon.is_none()));
    // Gone for a frame (a map's loading screen) and back: the same ids, the pictures again.
    assert!(tracker.push(&[]).is_empty());
    let back = tracker.push(&read_buffs(&cases[1].1.view(), label(&cases[1].0)));
    assert_eq!(first.iter().map(|b| b.id).collect::<Vec<_>>(), back.iter().map(|b| b.id).collect::<Vec<_>>());
    assert!(back.iter().all(|b| b.icon.is_some()));
}

/// A frame as the page gets it from the video track: colour shared by each 2x2 pixels (4:2:0,
/// BT.601), the brightness kept per pixel.
fn as_video(img: &RgbaBuf, w: usize, h: usize, odd: bool) -> RgbaBuf {
    let view = img.view();
    let ycc = |x: usize, y: usize| {
        let (r, g, b) = view.rgb(x, y);
        let (r, g, b) = (r as f64, g as f64, b as f64);
        (0.299 * r + 0.587 * g + 0.114 * b, -0.168736 * r - 0.331264 * g + 0.5 * b, 0.5 * r - 0.418688 * g - 0.081312 * b)
    };
    let mut out = RgbaBuf::filled(w, h, [10, 10, 10]);
    let o = odd as usize;
    for by in (o..h.saturating_sub(1)).step_by(2) {
        for bx in (o..w.saturating_sub(1)).step_by(2) {
            let cells = [(bx, by), (bx + 1, by), (bx, by + 1), (bx + 1, by + 1)];
            let (mut cb, mut cr) = (0.0, 0.0);
            for &(x, y) in &cells {
                let (_, b, r) = ycc(x, y);
                cb += b / 4.0;
                cr += r / 4.0;
            }
            for &(x, y) in &cells {
                let (l, _, _) = ycc(x, y);
                let c = |v: f64| v.round().clamp(0.0, 255.0) as u8;
                out.set(x, y, [c(l + 1.402 * cr), c(l - 0.344136 * cb - 0.714136 * cr), c(l + 1.772 * cb)]);
            }
        }
    }
    out
}

#[test]
fn reads_video_frames() {
    // The 1x screenshots as a shared window would give them, both ways the 2x2 cells can fall
    // (the buffs-web-* frames came from the page: already so).
    for (c, img) in cases().into_iter().filter(|(c, _)| !c.file.starts_with("buffs-web-")) {
        let label = Label { x: c.label.x, y: c.label.y, scale: c.label.scale, score: 1.0 };
        for odd in [false, true] {
            let video = as_video(&img, c.frame[0], c.frame[1], odd);
            let got: Vec<[Option<u32>; 2]> = read_buffs(&video.view(), label).iter().map(|b| [b.minutes, b.seconds]).collect();
            assert_eq!(got, c.buffs, "{} odd={odd}", c.file);
        }
    }
}
