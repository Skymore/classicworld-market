//! Replays recorded frames through the 刷图 screen reader's message reading, one JSON line per
//! frame: the lines read, the messages counted, and whether a line waits behind the pointer.
//! stdin: per frame, "<n> <width> <height>\n" then width*height*4 RGBA bytes.
//! Run: python feed.py frames | cargo run --release -p market-core --example notice_replay
use std::io::{BufRead, Read, Write};

use market_core::reader::buffs::{read_buffs, BuffTracker};
use market_core::reader::notices::{read_notices, NoticeTracker};
use market_core::reader::status::{read_status, StatusCache};
use market_core::reader::Rgba;

fn main() {
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let mut out = std::io::stdout().lock();
    let (mut cache, mut tracker, mut buffs) = (StatusCache::default(), NoticeTracker::default(), BuffTracker::default());
    let mut header = String::new();
    loop {
        header.clear();
        if input.read_line(&mut header).unwrap() == 0 {
            break;
        }
        let v: Vec<usize> = header.split_whitespace().map(|x| x.parse().unwrap()).collect();
        let mut data = vec![0u8; v[1] * v[2] * 4];
        input.read_exact(&mut data).unwrap();
        let frame = Rgba::new(&data, v[1], v[2]).unwrap();
        let t0 = std::time::Instant::now();
        let Some(status) = read_status(&frame, &mut cache) else {
            writeln!(out, "{}", serde_json::json!({"n": v[0], "status": false})).unwrap();
            continue;
        };
        let lines = read_notices(&frame, status.label);
        let fresh = tracker.push(&lines);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t1 = std::time::Instant::now();
        let tray = buffs.push(&read_buffs(&frame, status.label));
        let buff_ms = t1.elapsed().as_secs_f64() * 1000.0;
        let tray: Vec<_> = tray.into_iter().map(|mut b| { b.icon = b.icon.map(|_| "new".into()); b }).collect();
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        writeln!(out, "{}", serde_json::json!({"n": v[0], "lines": texts, "new": fresh, "blocked": tracker.blocked(), "ms": ms, "buffs": tray, "buff_ms": buff_ms, "label": [status.label.x, status.label.y, status.label.scale]})).unwrap();
    }
}
