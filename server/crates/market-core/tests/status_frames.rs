//! The status bar reader on real frames (two screen recordings shared at
//! 2560x1440, status bar ~1.9x; name and job blanked) and on the client's own
//! pictures drawn at several scales.

use market_core::reader::status::{read_status, StatusCache};
use market_core::reader::RgbaBuf;
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    file: String,
    w: usize,
    h: usize,
    level: Option<u16>,
    exp_percent: Option<f64>,
}

fn rgba(gray: &[u8], w: usize, h: usize) -> RgbaBuf {
    let mut data = Vec::with_capacity(w * h * 4);
    for &v in gray {
        data.extend_from_slice(&[v, v, v, 255]);
    }
    RgbaBuf { data, width: w, height: h }
}

fn dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/status")
}

#[test]
fn real_frames() {
    let cases: Vec<Case> =
        serde_json::from_str(&std::fs::read_to_string(dir().join("index.json")).unwrap()).unwrap();
    for case in cases {
        let gray = std::fs::read(dir().join(&case.file)).unwrap();
        let img = rgba(&gray, case.w, case.h);
        let mut cache = StatusCache::default();
        let read = read_status(&img.view(), &mut cache);
        match case.exp_percent {
            None => assert!(read.is_none(), "{}: {read:?}", case.file),
            Some(pct) => {
                let read = read.unwrap_or_else(|| panic!("{}: no reading", case.file));
                assert_eq!(read.exp_percent, pct, "{}: {read:?}", case.file);
                assert_eq!(read.level, case.level, "{}: {read:?}", case.file);
                // The next frame finds it again where it was.
                let again = read_status(&img.view(), &mut cache).unwrap();
                assert_eq!(again.exp_percent, pct);
            }
        }
    }
}

#[derive(Deserialize)]
struct Pic {
    w: usize,
    h: usize,
    g: Vec<f32>,
}

#[derive(Deserialize)]
struct Pics {
    label: Pic,
    gauge: std::collections::HashMap<String, Pic>,
    level: std::collections::HashMap<String, Pic>,
}

/// A 1x status bar: the label, "[<pct>%]" after it and the level boxes 390 px to the left,
/// on a busy game picture above.
fn native_bar(level: &str, text: &str) -> (Vec<f32>, usize, usize) {
    let pics: Pics = serde_json::from_str(include_str!("../assets/status.json")).unwrap();
    let (w, h) = (900usize, 300usize);
    let mut g: Vec<f32> = (0..w * h)
        .map(|i| if i / w < 240 { ((i * 7919) % 211) as f32 + 20.0 } else { 48.0 })
        .collect();
    let mut put = |p: &Pic, x0: usize, y0: usize| {
        for y in 0..p.h {
            for x in 0..p.w {
                g[(y0 + y) * w + x0 + x] = p.g[y * p.w + x];
            }
        }
    };
    let (lx, ly) = (600, 270);
    put(&pics.label, lx, ly);
    let mut x = lx + 29;
    for c in text.chars() {
        let p = &pics.gauge[&c.to_string()];
        put(p, x, ly + 3);
        x += p.w + 1;
    }
    let mut x = lx - 390;
    for c in level.chars() {
        put(&pics.level[&c.to_string()], x, ly + 4);
        x += 12;
    }
    (g, w, h)
}

fn scale_frame(g: &[f32], w: usize, h: usize, s: f64) -> RgbaBuf {
    let (dw, dh) = ((w as f64 * s) as usize, (h as f64 * s) as usize);
    let d = market_core::reader::image::resample(g, w, h, dw, dh);
    let gray: Vec<u8> = d.iter().map(|v| v.round().clamp(0.0, 255.0) as u8).collect();
    rgba(&gray, dw, dh)
}

#[test]
fn drawn_at_many_scales() {
    for (level, text, pct) in [("75", "[59.89%]", 59.89), ("8", "[0.00%]", 0.0), ("120", "[100.00%]", -1.0), ("33", "[7.05%]", 7.05)] {
        let (g, w, h) = native_bar(level, text);
        for s in [1.0, 1.25, 1.5, 1.875, 2.0, 2.5, 2.8] {
            let img = scale_frame(&g, w, h, s);
            let read = read_status(&img.view(), &mut StatusCache::default());
            if pct < 0.0 {
                // 100.00% is not a reading (the bar never shows it while levelling).
                assert!(read.is_none(), "{text} at {s}: {read:?}");
                continue;
            }
            let read = read.unwrap_or_else(|| panic!("{text} at {s}: no reading"));
            assert_eq!(read.exp_percent, pct, "{text} at {s}: {read:?}");
            assert_eq!(read.level, level.parse().ok(), "{text} at {s}: {read:?}");
            // The label is 25 px wide at 1x: its scale is known to a few percent, enough to read.
            assert!((read.label.scale - s).abs() < 0.08 * s, "{s}: {read:?}");
        }
    }
}

#[test]
fn whole_frame_is_fast_enough_once_found() {
    // A real bar pasted into the bottom of a 2560x1440 frame.
    let gray = std::fs::read(dir().join("n27-a.gray")).unwrap();
    let (w, h) = (2560usize, 1440usize);
    let mut big: Vec<u8> = (0..w * h).map(|i| ((i * 2654435761usize) >> 7) as u8).collect();
    for y in 0..80 {
        for x in 0..1080 {
            big[(1360 + y) * w + 530 + x] = gray[y * 1080 + x];
        }
    }
    let img = rgba(&big, w, h);
    let mut cache = StatusCache::default();
    let t0 = std::time::Instant::now();
    assert_eq!(read_status(&img.view(), &mut cache).unwrap().exp_percent, 59.89);
    let first = t0.elapsed();
    let t1 = std::time::Instant::now();
    assert_eq!(read_status(&img.view(), &mut cache).unwrap().level, Some(75));
    let next = t1.elapsed();
    eprintln!("first {first:?}, next {next:?}");
    assert!(next < std::time::Duration::from_millis(150), "{next:?}");
}
