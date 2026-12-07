//! System messages at the bottom right (mesos, pickups, EXP) on real frames: two from a
//! 2560x1440 recording (game stretched ~1.87x, smoothed and compressed) and one from a window
//! shared at 1x. Each box is stored grey (the brightest channel) and pasted into a dark frame.

use market_core::reader::notices::{parse, read_notices, Event, NoticeTracker};
use market_core::reader::status::Label;
use market_core::reader::RgbaBuf;
use serde::Deserialize;

#[derive(Deserialize)]
struct L {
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
    label: L,
    lines: Vec<String>,
}

fn cases() -> Vec<(Case, RgbaBuf)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/status");
    let cases: Vec<Case> = serde_json::from_str(&std::fs::read_to_string(dir.join("notices.json")).unwrap()).unwrap();
    cases
        .into_iter()
        .map(|c| {
            let gray = std::fs::read(dir.join(&c.file)).unwrap();
            let mut img = RgbaBuf::filled(c.frame[0], c.frame[1], [8, 8, 8]);
            for y in 0..c.h {
                for x in 0..c.w {
                    let v = gray[y * c.w + x];
                    img.set(c.at[0] + x, c.at[1] + y, [v, v, v]);
                }
            }
            (c, img)
        })
        .collect()
}

fn label(c: &Case) -> Label {
    Label { x: c.label.x, y: c.label.y, scale: c.label.scale, score: 1.0 }
}

#[test]
fn reads_the_bright_lines() {
    for (c, img) in cases() {
        let got: Vec<String> = read_notices(&img.view(), label(&c)).into_iter().map(|n| n.text).collect();
        assert_eq!(got, c.lines, "{}", c.file);
    }
}

#[test]
fn mesos_count_once_as_they_arrive() {
    let (c, img) = cases().into_iter().find(|(c, _)| c.file == "notices-210.gray").unwrap();
    let lines = read_notices(&img.view(), label(&c));
    let mut tracker = NoticeTracker::default();
    // On screen before the run: not counted.
    assert!(tracker.push(&lines[1..]).is_empty());
    // A new message at the bottom: counted once, and not again on the next frame.
    let fresh = tracker.push(&lines);
    assert_eq!(fresh, vec!["You have gained mesos (+113)".to_string()]);
    assert_eq!(parse(&fresh[0]), Some(Event::Mesos { amount: 113 }));
    assert!(tracker.push(&lines).is_empty());
}
