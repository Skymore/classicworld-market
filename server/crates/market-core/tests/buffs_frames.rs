//! The buff tray on a real 1366x768 frame (2026-12-07 recording): minutes at the icons' bottom
//! left, seconds in yellow under a minute, the light stone wall behind the tray not an icon,
//! icons over a light sky (Rocky Road III) found by their border, not the map around it;
//! and a buff keeps its id as the tray reorders.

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
}
