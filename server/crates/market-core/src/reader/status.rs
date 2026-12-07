//! The status bar at the bottom of the game screen: the level ("LV." and its
//! orange digit boxes) and the EXP gauge's "[59.89%]", for the grind tracker
//! on the website (the screen share stays in the browser; only these numbers
//! leave it).
//!
//! The pictures are the client's own (assets/status.json, made by
//! server/tools/build_status_templates.py from UI.wz). The game draws them
//! pixel for pixel; the share scales the window (often to ~1.9x, smoothed).
//! Steps:
//! - the "EXP." label: searched over UI scales 0.7-3.2 in the bottom of the
//!   frame, first on a frame shrunk to 1x, then at full size around the hit;
//! - the text right of it, read glyph by glyph in the gauge font, each step
//!   allowed only what the pattern `[\d{1,3}.\d\d%]` allows next;
//! - the level boxes, searched left of the label on the same bar.
//!
//! Every step that does not fit gives no reading instead of a guess.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::image::{prepare, resample, Gray, Prepared, Searchable};
use super::Rgba;

const STATUS_JSON: &str = include_str!("../../assets/status.json");

/// Scales tried for the label: the share of a 1366x768 window shown on a 4K screen is ~2.8.
const SCALE_MIN: f64 = 0.7;
const SCALE_MAX: f64 = 3.2;
const SCALE_STEP: f64 = 0.05;
/// A label hit at least this good on the shrunk frame is refined.
const COARSE_MIN: f64 = 0.6;
/// And this good at full size is the label.
const LABEL_MIN: f64 = 0.75;
/// Each glyph of the percentage must fit this well, and the whole text on average this well.
const GLYPH_MIN: f64 = 0.55;
const TEXT_MEAN_MIN: f64 = 0.72;
/// A level box must fit this well.
const BOX_MIN: f64 = 0.6;

#[derive(Deserialize)]
struct RawPlane {
    w: usize,
    h: usize,
    g: Vec<f32>,
}

#[derive(Deserialize)]
struct Raw {
    version: String,
    label: RawPlane,
    gauge: HashMap<String, RawPlane>,
    level: HashMap<String, RawPlane>,
}

#[derive(Clone)]
struct Pic {
    w: usize,
    h: usize,
    g: Vec<f32>,
}

impl From<RawPlane> for Pic {
    fn from(r: RawPlane) -> Self {
        Pic {
            w: r.w,
            h: r.h,
            g: r.g,
        }
    }
}

struct Templates {
    version: String,
    label: Pic,
    label_native: Prepared,
    gauge: Vec<(char, Pic)>,
    level: Vec<(u8, Pic)>,
}

fn templates() -> &'static Templates {
    static T: OnceLock<Templates> = OnceLock::new();
    T.get_or_init(|| {
        let raw: Raw = serde_json::from_str(STATUS_JSON).expect("status.json");
        let label = Pic::from(raw.label);
        let label_native = prepare(&label.g, label.w, label.h);
        let mut gauge: Vec<(char, Pic)> = raw
            .gauge
            .into_iter()
            .filter_map(|(k, v)| Some((k.chars().next()?, Pic::from(v))))
            .collect();
        gauge.sort_by_key(|(c, _)| *c);
        let mut level: Vec<(u8, Pic)> = raw
            .level
            .into_iter()
            .filter_map(|(k, v)| Some((k.parse().ok()?, Pic::from(v))))
            .collect();
        level.sort_by_key(|(d, _)| *d);
        Templates {
            version: raw.version,
            label,
            label_native,
            gauge,
            level,
        }
    })
}

/// The template set's version (reported with readings).
pub fn status_version() -> &'static str {
    &templates().version
}

/// A picture scaled by `s`, zero-mean.
fn scaled(p: &Pic, s: f64) -> Prepared {
    let w = ((p.w as f64 * s).round() as usize).max(1);
    let h = ((p.h as f64 * s).round() as usize).max(1);
    prepare(&resample(&p.g, p.w, p.h, w, h), w, h)
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Label {
    pub x: usize,
    pub y: usize,
    pub scale: f64,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatusRead {
    /// None when the boxes could not be read (the percentage still is).
    pub level: Option<u16>,
    /// 0 to under 100, two decimals as shown.
    pub exp_percent: f64,
    /// The text as read, e.g. "[59.89%]".
    pub text: String,
    pub label: Label,
}

/// What is kept between frames: where the label was and the scaled templates.
#[derive(Default)]
pub struct StatusCache {
    last: Option<Label>,
    /// Scaled glyphs by scale (in hundredths).
    glyphs: HashMap<i64, ScaledSet>,
}

struct ScaledSet {
    label: Prepared,
    gauge: Vec<(char, Prepared, usize)>,
    level: Vec<(u8, Prepared)>,
}

impl StatusCache {
    fn set(&mut self, s: f64) -> &ScaledSet {
        let key = (s * 100.0).round() as i64;
        self.glyphs.entry(key).or_insert_with(|| {
            let t = templates();
            ScaledSet {
                label: scaled(&t.label, s),
                gauge: t.gauge.iter().map(|(c, p)| (*c, scaled(p, s), p.w)).collect(),
                level: t.level.iter().map(|(d, p)| (*d, scaled(p, s))).collect(),
            }
        })
    }

    /// Where the label was last seen.
    pub fn last(&self) -> Option<Label> {
        self.last
    }
}

/// The bottom of the frame, where the status bar is (also with a title bar or letterbox above).
fn band(frame: &Rgba) -> (Gray, usize) {
    let h = frame.height;
    let top = h - (h / 4).max(140).min(h);
    let g = Gray::from_rgba(frame);
    let d = g.d[top * g.w..].to_vec();
    (Gray::new(g.w, h - top, d), top)
}

/// The "EXP." label at full size near (x, y) for scales around `s`.
fn refine(g: &Searchable, cache: &mut StatusCache, x: f64, y: f64, s: f64, reach: f64) -> Option<Label> {
    let mut best: Option<Label> = None;
    let mut k = -6;
    while k <= 6 {
        let sc = s + k as f64 * 0.01;
        k += 1;
        if sc < SCALE_MIN - 0.05 {
            continue;
        }
        let t = &cache.set(sc).label;
        let r = reach.max(2.0) as i64;
        if let Some(hit) = g.best(t, x as i64 - r, x as i64 + r, y as i64 - r, y as i64 + r, 1, 1e-3) {
            if best.is_none_or(|b| hit.v > b.score) {
                best = Some(Label {
                    x: hit.x,
                    y: hit.y,
                    scale: sc,
                    score: hit.v,
                });
            }
        }
    }
    best.filter(|b| b.score >= LABEL_MIN)
}

/// The label anywhere in the band: each scale on the band shrunk to 1x, then the best few
/// at full size.
fn search(g: &Gray, cache: &mut StatusCache) -> Option<Label> {
    let t = templates();
    let full = Searchable::of(g);
    let mut coarse: Vec<(f64, f64, usize, usize)> = Vec::new();
    let mut s = SCALE_MIN;
    while s <= SCALE_MAX + 1e-9 {
        let (w, h) = ((g.w as f64 / s) as usize, (g.h as f64 / s) as usize);
        if w >= t.label.w + 2 && h >= t.label.h + 2 {
            let small = resample(&g.d, g.w, g.h, w, h);
            let plane = Searchable::new(&small, w, h);
            if let Some(hit) = plane.best_all(&t.label_native, 2) {
                if hit.v >= COARSE_MIN {
                    coarse.push((hit.v, s, hit.x, hit.y));
                }
            }
        }
        s += SCALE_STEP;
    }
    coarse.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut found: Option<Label> = None;
    for &(_, s, x, y) in coarse.iter().take(4) {
        if let Some(l) = refine(&full, cache, x as f64 * s, y as f64 * s, s, 1.5 * s + 1.0) {
            if found.is_none_or(|f| l.score > f.score) {
                found = Some(l);
            }
        }
    }
    found
}

/// The pattern `[\d{1,3}.\d\d%]`: what may follow `text`.
fn allowed(text: &str) -> &'static [char] {
    const DIGITS: &[char] = &['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'];
    const DIGITS_DOT: &[char] = &['0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '.'];
    let body = &text[1..];
    match body.find('.') {
        None if body.is_empty() => DIGITS,
        None if body.len() < 3 => DIGITS_DOT,
        None => &['.'],
        Some(i) => match body.len() - i - 1 {
            0 | 1 => DIGITS,
            2 => &['%'],
            _ => &[']'],
        },
    }
}

/// The percentage right of the label.
fn read_text(g: &Searchable, cache: &mut StatusCache, label: Label) -> Option<(String, f64)> {
    let s = label.scale;
    let lw = templates().label.w as f64;
    let set = cache.set(s);
    let glyph = |c: char| set.gauge.iter().find(|(k, _, _)| *k == c);
    // "[" a few px right of the label, on the label's rows.
    let (_, open, _) = glyph('[')?;
    let x0 = label.x as f64 + (lw - 2.0) * s;
    let first = g.best(
        open,
        x0 as i64,
        (x0 + 14.0 * s) as i64,
        label.y as i64,
        (label.y as f64 + 7.0 * s) as i64,
        1,
        1e-3,
    )?;
    if first.v < GLYPH_MIN {
        return None;
    }
    let mut text = String::from("[");
    let mut scores = vec![first.v];
    let (mut x, y) = (first.x as f64, first.y as i64);
    let mut width = 5usize;
    let reach = (1.2 * s).max(2.0);
    while !text.ends_with(']') && text.len() < 10 {
        let expect = x + (width as f64 + 1.0) * s;
        let mut best: Option<(char, f64, usize, usize)> = None;
        let mut second = f64::MIN;
        for &c in allowed(&text) {
            let Some((_, t, w)) = glyph(c) else { continue };
            let Some(hit) = g.best(
                t,
                (expect - reach) as i64,
                (expect + reach) as i64,
                y - 1,
                y + 1,
                1,
                1e-3,
            ) else {
                continue;
            };
            match best {
                Some((_, v, _, _)) if hit.v <= v => second = second.max(hit.v),
                _ => {
                    if let Some((_, v, _, _)) = best {
                        second = second.max(v);
                    }
                    best = Some((c, hit.v, hit.x, *w));
                }
            }
        }
        let (c, v, hx, w) = best?;
        // Two glyphs fitting alike is no reading (a blurred 8 against a 9 or a 6).
        if v < GLYPH_MIN || v - second < 0.02 {
            return None;
        }
        text.push(c);
        scores.push(v);
        x = hx as f64;
        width = w;
    }
    if !text.ends_with(']') {
        return None;
    }
    let mean = scores.iter().sum::<f64>() / scores.len() as f64;
    if mean < TEXT_MEAN_MIN {
        return None;
    }
    let value: f64 = text[1..text.len() - 2].parse().ok()?;
    (0.0..100.0).contains(&value).then_some((text, value))
}

/// The level boxes left of the label, on the same bar.
fn read_level(g: &Searchable, cache: &mut StatusCache, label: Label) -> Option<u16> {
    let s = label.scale;
    let set = cache.set(s);
    let x0 = label.x as f64 - 620.0 * s;
    let x1 = label.x as f64 - 60.0 * s;
    let y0 = label.y as f64 - 14.0 * s;
    let y1 = label.y as f64 + 16.0 * s;
    let fit = |xa: f64, xb: f64, ya: f64, yb: f64| -> Option<(u8, f64, usize, usize, f64)> {
        let mut best: Option<(u8, f64, usize, usize)> = None;
        let mut second = f64::MIN;
        for (d, t) in &set.level {
            if let Some(hit) = g.best(t, xa as i64, xb as i64, ya as i64, yb as i64, 1, 1e-3) {
                match best {
                    Some((_, v, _, _)) if hit.v <= v => second = second.max(hit.v),
                    _ => {
                        if let Some((_, v, _, _)) = best {
                            second = second.max(v);
                        }
                        best = Some((*d, hit.v, hit.x, hit.y));
                    }
                }
            }
        }
        best.map(|(d, v, x, y)| (d, v, x, y, second))
    };
    // Any box first (on the whole stretch every 2 px, then exactly around it).
    let mut any: Option<(u8, f64, usize, usize)> = None;
    for (d, t) in &set.level {
        if let Some(hit) = g.best_stepped(t, x0 as i64, x1 as i64, y0 as i64, y1 as i64, 2) {
            if any.is_none_or(|a| hit.v > a.1) {
                any = Some((*d, hit.v, hit.x, hit.y));
            }
        }
    }
    let (_, v, ax, ay) = any?;
    if v < BOX_MIN {
        return None;
    }
    let (d, v, ax, ay, second) = fit(ax as f64 - 1.0, ax as f64 + 1.0, ay as f64 - 1.0, ay as f64 + 1.0)?;
    if v < BOX_MIN || v - second < 0.02 {
        return None;
    }
    let mut digits = vec![(ax, d)];
    // Neighbouring boxes a box width (11 px and a gap) to either side.
    for dir in [-1.0f64, 1.0] {
        let mut x = ax as f64;
        loop {
            if digits.len() >= 3 {
                break;
            }
            let lo = x + dir * 10.0 * s;
            let hi = x + dir * 14.0 * s;
            let (xa, xb) = if lo < hi { (lo, hi) } else { (hi, lo) };
            let Some((d, v, nx, _, second)) = fit(xa, xb, ay as f64 - 1.5, ay as f64 + 1.5) else {
                break;
            };
            if v < BOX_MIN || v - second < 0.02 {
                break;
            }
            digits.push((nx, d));
            x = nx as f64;
        }
    }
    digits.sort_by_key(|(x, _)| *x);
    let level = digits.iter().fold(0u16, |n, (_, d)| n * 10 + *d as u16);
    (1..=250).contains(&level).then_some(level)
}

/// The status bar in a frame, if read. `cache` keeps the label's place, so later frames
/// look there first.
pub fn read_status(frame: &Rgba, cache: &mut StatusCache) -> Option<StatusRead> {
    let (g, top) = band(frame);
    let full = Searchable::of(&g);
    let local = cache.last.map(|l| Label {
        y: l.y.saturating_sub(top),
        ..l
    });
    let label = match local.and_then(|l| refine(&full, cache, l.x as f64, l.y as f64, l.scale, 3.0)) {
        Some(l) => Some(l),
        None => search(&g, cache),
    };
    let Some(label) = label else {
        return None;
    };
    cache.last = Some(Label {
        y: label.y + top,
        ..label
    });
    let (text, exp_percent) = read_text(&full, cache, label)?;
    let level = read_level(&full, cache, label);
    Some(StatusRead {
        level,
        exp_percent,
        text,
        label: Label {
            y: label.y + top,
            ..label
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_load() {
        let t = templates();
        assert_eq!((t.label.w, t.label.h), (25, 13));
        assert_eq!(t.gauge.len(), 14);
        assert_eq!(t.level.len(), 10);
        assert!(t.level.iter().all(|(_, p)| (p.w, p.h) == (11, 13)));
    }

    #[test]
    fn pattern() {
        assert_eq!(allowed("["), &['0', '1', '2', '3', '4', '5', '6', '7', '8', '9']);
        assert!(allowed("[5").contains(&'.'));
        assert_eq!(allowed("[100"), &['.']);
        assert_eq!(allowed("[5.8"), allowed("["));
        assert_eq!(allowed("[5.89"), &['%']);
        assert_eq!(allowed("[5.89%"), &[']']);
    }
}
