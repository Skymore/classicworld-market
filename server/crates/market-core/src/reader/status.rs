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

use super::image::{base64_decode, luma601, prepare, resample, Gray, Prepared, Searchable};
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
    hp_label: RawPlane,
    mp_label: RawPlane,
    gauge: HashMap<String, RawPlane>,
    level: HashMap<String, RawPlane>,
    count: HashMap<String, RawPlane>,
    icons: HashMap<String, RawIcon>,
}

#[derive(Deserialize)]
struct RawIcon {
    w: usize,
    h: usize,
    rgba: String,
}

/// A consumable's icon: RGB of its opaque pixels.
struct Icon {
    item_id: u32,
    w: usize,
    h: usize,
    /// Opaque pixels in row-major order for clipping at the count.
    px: Vec<(usize, usize, Colour)>,
}

// Each pixel participates in thousands of placements. Sum its three
// channels and their squares once, outside the correlation loop.
#[derive(Clone, Copy)]
struct Colour {
    rgb: [f64; 3],
    sum: f64,
    squares: f64,
}

impl Colour {
    fn new(rgb: [f64; 3]) -> Self {
        let [r, g, b] = rgb;
        Self { rgb, sum: r + g + b, squares: r * r + g * g + b * b }
    }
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
    hp_label: Pic,
    mp_label: Pic,
    gauge: Vec<(char, Pic)>,
    level: Vec<(u8, Pic)>,
    count: Vec<(u8, Pic)>,
    icons: Vec<Icon>,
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
        let mut count: Vec<(u8, Pic)> = raw
            .count
            .into_iter()
            .filter_map(|(k, v)| Some((k.parse().ok()?, Pic::from(v))))
            .collect();
        count.sort_by_key(|(d, _)| *d);
        let mut icons: Vec<Icon> = raw
            .icons
            .into_iter()
            .filter_map(|(k, v)| {
                let bytes = base64_decode(&v.rgba).ok()?;
                let px = bytes
                    .chunks_exact(4)
                    .enumerate()
                    .filter(|(_, p)| p[3] >= 160)
                    .map(|(i, p)| {
                        let rgb = Colour::new([p[0] as f64, p[1] as f64, p[2] as f64]);
                        (i % v.w, i / v.w, rgb)
                    })
                    .collect();
                Some(Icon { item_id: k.parse().ok()?, w: v.w, h: v.h, px })
            })
            .collect();
        icons.sort_by_key(|i| i.item_id);
        Templates {
            version: raw.version,
            icons,
            label,
            label_native,
            hp_label: Pic::from(raw.hp_label),
            mp_label: Pic::from(raw.mp_label),
            gauge,
            level,
            count,
        }
    })
}

/// The template set's version (reported with readings).
pub fn status_version() -> &'static str {
    &templates().version
}

/// The background the pictures were stored over (build_status_templates.py BACKGROUND).
const BACKGROUND: f32 = 48.0;

/// A picture scaled by `s` with the mask of its own pixels (not the plain background), for
/// matching where whatever is behind it (a quickslot icon) must not count.
struct Masked {
    w: usize,
    h: usize,
    /// (offset in the picture, value) of the masked pixels, values zero-mean.
    px: Vec<(usize, f32)>,
    norm: f64,
    /// Offsets of its white and its dark (outline) pixels.
    white: Vec<usize>,
    dark: Vec<usize>,
}

fn masked(p: &Pic, s: f64) -> Masked {
    let w = ((p.w as f64 * s).round() as usize).max(1);
    let h = ((p.h as f64 * s).round() as usize).max(1);
    let g = resample(&p.g, p.w, p.h, w, h);
    let mask: Vec<f32> = p.g.iter().map(|&v| if (v - BACKGROUND).abs() > 0.5 { 1.0 } else { 0.0 }).collect();
    let m = resample(&mask, p.w, p.h, w, h);
    let keep: Vec<usize> = (0..w * h).filter(|&i| m[i] >= 0.5).collect();
    let mean = keep.iter().map(|&i| g[i] as f64).sum::<f64>() / keep.len().max(1) as f64;
    let px: Vec<(usize, f32)> = keep.iter().map(|&i| (i, (g[i] as f64 - mean) as f32)).collect();
    let norm = px.iter().map(|&(_, v)| (v as f64) * (v as f64)).sum::<f64>().sqrt();
    let white = keep.iter().copied().filter(|&i| g[i] > 200.0).collect();
    let dark = keep.iter().copied().filter(|&i| g[i] < 30.0).collect();
    Masked { w, h, px, norm, white, dark }
}

/// The mean of the picture's white pixels and of its dark ones at (x, y) in `g`.
fn white_dark(g: &Gray, t: &Masked, x: usize, y: usize) -> (f64, f64) {
    let mean = |set: &[usize]| {
        set.iter().map(|&i| g.d[(y + i / t.w) * g.w + x + i % t.w] as f64).sum::<f64>() / set.len().max(1) as f64
    };
    if t.white.is_empty() || t.dark.is_empty() {
        return (0.0, 0.0);
    }
    (mean(&t.white), mean(&t.dark))
}

/// Best NCC of `t` over its masked pixels with top-left in [x0, x1] x [y0, y1] (clamped).
fn masked_best(g: &Gray, t: &Masked, x0: i64, x1: i64, y0: i64, y1: i64) -> Option<(f64, usize, usize)> {
    if t.norm <= 0.0 || t.w > g.w || t.h > g.h {
        return None;
    }
    let (x0, y0) = (x0.max(0) as usize, y0.max(0) as usize);
    let x1 = x1.min((g.w - t.w) as i64);
    let y1 = y1.min((g.h - t.h) as i64);
    if (x1 as i64) < x0 as i64 || (y1 as i64) < y0 as i64 {
        return None;
    }
    let n = t.px.len() as f64;
    let mut best: Option<(f64, usize, usize)> = None;
    for y in y0..=y1 as usize {
        for x in x0..=x1 as usize {
            let (mut sum, mut sq, mut dot) = (0f64, 0f64, 0f64);
            for &(i, v) in &t.px {
                let p = g.d[(y + i / t.w) * g.w + x + i % t.w] as f64;
                sum += p;
                sq += p * p;
                dot += p * v as f64;
            }
            let var = sq - sum * sum / n;
            if var <= 1e-3 {
                continue;
            }
            let score = dot / (var.sqrt() * t.norm);
            if best.is_none_or(|b| score > b.0) {
                best = Some((score, x, y));
            }
        }
    }
    best
}

/// The best count digit (the quickslot's font, also the buff tray's minutes) with its top
/// left in [x0, x1] x [y0, y1] of `g`: (digit, score, x, width, runner-up score).
pub(super) fn best_count_digit(g: &Gray, s: f64, x0: i64, x1: i64, y0: i64, y1: i64) -> Option<(u8, f64, usize, usize, f64)> {
    let mut fits: Vec<(u8, f64, usize, usize)> = templates()
        .count
        .iter()
        .filter_map(|(d, p)| {
            let t = masked(p, s);
            masked_best(g, &t, x0, x1, y0, y1).map(|(v, x, _)| (*d, v, x, t.w))
        })
        .collect();
    fits.sort_by(|a, b| b.1.total_cmp(&a.1));
    let first = *fits.first()?;
    let second = fits.get(1).map_or(0.0, |f| f.1);
    Some((first.0, first.1, first.2, first.3, second))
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
    /// HP and MP as [now, max] ("HP[1241/1953]"), when read.
    pub hp: Option<[u32; 2]>,
    pub mp: Option<[u32; 2]>,
    pub label: Label,
}

/// Item counts on the quickslot's 8 slots (top row 0-3, bottom row 4-7); None where no count shows.
pub type Quickslot = [Option<u32>; 8];

/// Why a frame gave no reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Miss {
    /// One flat colour: nothing shared (a fullscreen game shared as a window, or minimised).
    Blank,
    /// No "EXP." label in the part of the frame searched.
    Label,
    /// The label, but not the percentage right of it.
    Text,
}

/// What is kept between frames: where the label was and the scaled templates.
#[derive(Default)]
pub struct StatusCache {
    last: Option<Label>,
    // Relative to EXP. The stored digit verifies the anchor. All digits are read anew.
    level_anchor: Option<(i64, i64, f64, u8)>,
    /// Which part of the frame the next search looks at (see `strip_tops`).
    probe: usize,
    miss: Option<Miss>,
    /// Frames in a row with the label but no percentage: past `TEXT_MISSES` the label's place
    /// is forgotten (something else that looks like it), and the search goes on.
    text_misses: u32,
    /// Scaled glyphs by scale (in hundredths).
    glyphs: HashMap<i64, ScaledSet>,
}

struct ScaledSet {
    label: Prepared,
    hp_label: Prepared,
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
                hp_label: scaled(&t.hp_label, s),
                gauge: t.gauge.iter().map(|(c, p)| (*c, scaled(p, s), p.w)).collect(),
                level: t.level.iter().map(|(d, p)| (*d, scaled(p, s))).collect(),
            }
        })
    }

    /// Where the label was last seen.
    pub fn last(&self) -> Option<Label> {
        self.last
    }

    /// Why the last frame gave no reading (None when it gave one).
    pub fn miss(&self) -> Option<Miss> {
        self.miss
    }
}

const TEXT_MISSES: u32 = 30;

/// Rows searched at a time: a quarter of the frame, at least 140.
fn band_height(h: usize) -> usize {
    (h / 4).max(140).min(h)
}

/// Rows `top..top + n` as grey.
fn rows(frame: &Rgba, top: usize, n: usize) -> Gray {
    let w = frame.width;
    let d = frame.data[top * w * 4..(top + n) * w * 4]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| luma601(p[0], p[1], p[2]) as f32)
        .collect();
    Gray::new(w, n, d)
}

/// Where searches look, one band a frame: first the band around the label's last place (the
/// bottom of the frame at first: the game window shared, also with a title bar or letterbox),
/// then bands further up, overlapping, for a game window shared with the whole screen.
fn strip_tops(h: usize, bh: usize, home: usize) -> Vec<usize> {
    let mut tops = vec![home];
    let step = bh.saturating_sub(60).max(1);
    let mut top = h - bh;
    loop {
        if !tops.contains(&top) {
            tops.push(top);
        }
        if top == 0 {
            break;
        }
        top = top.saturating_sub(step);
    }
    tops
}

/// One flat colour (a black frame, a frozen blank window): sampled on a grid.
fn blank(frame: &Rgba) -> bool {
    let (w, h) = (frame.width, frame.height);
    let (sx, sy) = ((w / 64).max(1), (h / 64).max(1));
    let (mut lo, mut hi) = (255.0f64, 0.0f64);
    for y in (0..h).step_by(sy) {
        for x in (0..w).step_by(sx) {
            let i = (y * w + x) * 4;
            let v = luma601(frame.data[i], frame.data[i + 1], frame.data[i + 2]);
            lo = lo.min(v);
            hi = hi.max(v);
            if hi - lo >= 12.0 {
                return false;
            }
        }
    }
    true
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

/// The bottom HUD is centred horizontally. Its EXP label starts 39 game
/// pixels right of centre, about 32 above the bottom. Try native pixels and
/// a fitted 768-high viewport. A title bar, letterboxing, or a desktop share
/// can invalidate both guesses. Require an independent HP anchor and a
/// readable percentage before bypassing the general multiscale search.
fn centred_hud(full: &Searchable, cache: &mut StatusCache, height: usize) -> Option<Label> {
    let fit = (height as f64 / 768.0 * 100.0).round() / 100.0;
    for scale in [1.0, fit] {
        if !(SCALE_MIN..=SCALE_MAX).contains(&scale) {
            continue;
        }
        let x = full.w as f64 * 0.5 + 39.0 * scale;
        let y = full.h as f64 - 32.0 * scale;
        if let Some(label) = refine(full, cache, x, y, scale, 5.0) {
            if let Some(exact) = exact_scale(full, cache, label) {
                let checked = Label { scale: exact, ..label };
                if read_text(full, cache, checked).is_some() {
                    return Some(label);
                }
            }
        }
        if fit == 1.0 {
            break;
        }
    }
    None
}

/// The label anywhere in the band: each scale on the band shrunk to 1x, then the best few
/// at full size.
fn search(g: &Gray, full: &Searchable, cache: &mut StatusCache) -> Option<Label> {
    let t = templates();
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
        if let Some(l) = refine(full, cache, x as f64 * s, y as f64 * s, s, 1.5 * s + 1.0) {
            if found.is_none_or(|f| l.score > f.score) {
                found = Some(l);
            }
        }
    }
    found
}

const DIGITS: &[char] = &['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'];

/// The pattern `[\d{1,3}.\d\d%]`: what may follow `text`.
fn allowed(text: &str) -> &'static [char] {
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

/// The pattern `[\d{1,6}/\d{1,6}]` (HP and MP): what may follow `text`.
fn allowed_pair(text: &str) -> &'static [char] {
    const DIGITS_SLASH: &[char] = &['0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '/'];
    const DIGITS_CLOSE: &[char] = &['0', '1', '2', '3', '4', '5', '6', '7', '8', '9', ']'];
    let body = &text[1..];
    match body.find('/') {
        None if body.is_empty() => DIGITS,
        None if body.len() < 6 => DIGITS_SLASH,
        None => &['/'],
        Some(i) => match body.len() - i - 1 {
            0 => DIGITS,
            n if n < 6 => DIGITS_CLOSE,
            _ => &[']'],
        },
    }
}

/// Gauge text starting with "[" in [x0, x0 + span * s] on rows y0..y0 + 7 s, read glyph by glyph as
/// `next` allows until "]". The text and its glyphs' mean fit.
fn read_gauge_text(
    g: &Searchable,
    set: &ScaledSet,
    s: f64,
    x0: f64,
    y0: f64,
    span: f64,
    next: fn(&str) -> &'static [char],
) -> Option<String> {
    let glyph = |c: char| set.gauge.iter().find(|(k, _, _)| *k == c);
    let (_, open, _) = glyph('[')?;
    let first = g.best(open, x0 as i64, (x0 + span * s) as i64, y0 as i64, (y0 + 7.0 * s) as i64, 1, 1e-3)?;
    if first.v < GLYPH_MIN {
        return None;
    }
    let mut text = String::from("[");
    let mut scores = vec![first.v];
    let (mut x, y) = (first.x as f64, first.y as i64);
    let mut width = 5usize;
    let reach = (1.2 * s).max(2.0);
    // The best fit of `c` near `expect` on row y: (score, x, width).
    let fit = |c: char, expect: f64| -> Option<(f64, usize, usize)> {
        let (_, t, w) = glyph(c)?;
        let hit = g.best(t, (expect - reach) as i64, (expect + reach) as i64, y - 1, y + 1, 1, 1e-3)?;
        Some((hit.v, hit.x, *w))
    };
    while !text.ends_with(']') && text.len() < 16 {
        let expect = x + (width as f64 + 1.0) * s;
        let mut fits: Vec<(char, f64, usize, usize)> = next(&text)
            .iter()
            .filter_map(|&c| fit(c, expect).map(|(v, hx, w)| (c, v, hx, w)))
            .collect();
        fits.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut pick = *fits.first()?;
        // "]" is drawn like a "1": when both fit, the digit must be followed by another glyph.
        if let Some(close) = fits.iter().find(|f| f.0 == ']').copied() {
            if pick.0 != ']' && close.1 >= GLYPH_MIN && pick.1 - close.1 < 0.12 {
                let after = format!("{text}{}", pick.0);
                let ahead = pick.2 as f64 + (pick.3 as f64 + 1.0) * s;
                let goes_on = next(&after).iter().any(|&c| fit(c, ahead).is_some_and(|f| f.0 >= GLYPH_MIN));
                if !goes_on {
                    pick = close;
                }
            }
        }
        let second = fits
            .iter()
            .filter(|f| f.0 != pick.0 && !(f.0 == ']' || pick.0 == ']'))
            .map(|f| f.1)
            .fold(f64::MIN, f64::max);
        let (c, v, hx, w) = pick;
        // Two glyphs fitting alike is no reading (a blurred 8 against a 9 or a 6).
        if v < GLYPH_MIN || v - second < 0.02 {
            return None;
        }
        text.push(c);
        scores.push(v);
        x = hx as f64;
        width = w;
    }
    let mean = scores.iter().sum::<f64>() / scores.len() as f64;
    (text.ends_with(']') && mean >= TEXT_MEAN_MIN).then_some(text)
}

/// The percentage right of the label.
fn read_text(g: &Searchable, cache: &mut StatusCache, label: Label) -> Option<(String, f64)> {
    let s = label.scale;
    let lw = templates().label.w as f64;
    let set = cache.set(s);
    // A numeric EXP counter (including thousands separators) can precede
    // [xx.xx%]. Compare opening brackets across the whole gauge at once:
    // a trailing 1 in the counter can look like a weaker opening bracket.
    let x0 = label.x as f64 + (lw - 2.0) * s;
    let text = read_gauge_text(g, set, s, x0, label.y as f64, 82.0, allowed)?;
    let value: f64 = text[1..text.len() - 2].parse().ok()?;
    (0.0..100.0).contains(&value).then_some((text, value))
}

/// Where the gauge labels are in gaugeLabel (HP at column 0, MP at 109, EXP at 221).
const HP_COLUMN: f64 = 221.0;
const MP_COLUMN: f64 = 112.0;

/// "HP[now/max]" or "MP[now/max]" left of the EXP label.
fn read_pair(g: &Searchable, cache: &mut StatusCache, label: Label, hp: bool) -> Option<[u32; 2]> {
    let s = label.scale;
    let t = templates();
    let (column, width) = if hp { (HP_COLUMN, t.hp_label.w) } else { (MP_COLUMN, t.mp_label.w) };
    let set = cache.set(s);
    let x0 = label.x as f64 - column * s + (width as f64 - 10.0) * s;
    let text = read_gauge_text(g, set, s, x0, label.y as f64, 22.0, allowed_pair)?;
    let (now, max) = text[1..text.len() - 1].split_once('/')?;
    let (now, max): (u32, u32) = (now.parse().ok()?, max.parse().ok()?);
    (max > 0 && now <= max).then_some([now, max])
}

/// The scale from the HP label's place: 221 game px left of the EXP label, so far more exact
/// than the EXP label's own fit (a 2% error moves the quickslot 4 px).
fn exact_scale(g: &Searchable, cache: &mut StatusCache, label: Label) -> Option<f64> {
    let s = label.scale;
    let t = &cache.set(s).hp_label;
    let x = label.x as f64 - HP_COLUMN * s;
    let hit = g.best(t, (x - 8.0 * s) as i64, (x + 8.0 * s) as i64, label.y as i64 - 3, label.y as i64 + 3, 1, 1e-3)?;
    if hit.v < LABEL_MIN {
        return None;
    }
    let exact = (label.x as f64 - hit.x as f64) / HP_COLUMN;
    // At 1x it is exactly 1 (a game window shared as is).
    let exact = if (exact - 1.0).abs() < 0.015 { 1.0 } else { (exact * 100.0).round() / 100.0 };
    ((exact - s).abs() < 0.08).then_some(exact)
}

/// Quickslot (8 slots, 4 x 2, ~35.5 x 34.5 game px each): 216 game px right of the EXP label's
/// left edge and 112 above its top.
const QS_DX: f64 = 215.0;
const QS_DY: f64 = -112.0;
const QS_W: f64 = 142.0;
const QS_H: f64 = 70.0;
/// A count digit fits well, or fairly well and far better than any other digit.
const COUNT_MIN: f64 = 0.6;
const COUNT_LOOSE: f64 = 0.5;

/// At 1x the game's own pixels are shared: a digit fits almost exactly.
const COUNT_EXACT: f64 = 0.9;

fn count_digit_ok(v: f64, second: f64, s: f64) -> bool {
    if s == 1.0 {
        return v >= COUNT_EXACT && v - second >= 0.02;
    }
    (v >= COUNT_MIN && v - second >= 0.02) || (v >= COUNT_LOOSE && v - second >= 0.08)
}

/// The item counts on the quickslot. Each count is drawn left-aligned at the slot's bottom left
/// (about 3 game px in, 24 down): its first digit is looked for there, the next ones a digit's
/// width further each, until nothing fits.
pub fn read_quickslot(frame: &Rgba, label: Label) -> Option<Quickslot> {
    let s = label.scale;
    let x0 = (label.x as f64 + QS_DX * s).round() as i64;
    let y0 = (label.y as f64 + QS_DY * s).round() as i64;
    let (w, h) = ((QS_W * s).round() as i64, (QS_H * s).round() as i64);
    if x0 < 0 || y0 < 0 || x0 + w > frame.width as i64 || y0 + h > frame.height as i64 {
        return None;
    }
    let cut = frame.cut([x0 as usize, y0 as usize, (x0 + w) as usize, (y0 + h) as usize]);
    let g = Gray::from_rgba(&cut.view());
    let digits: Vec<(u8, Masked, usize)> = templates().count.iter().map(|(d, p)| (*d, masked(p, s), p.w)).collect();
    let reach = (1.2 * s).max(2.0);
    // The best digit with its top left in the box: (digit, score, x, y, width, runner-up score).
    // A digit is white with a dark outline (not an icon's colours); of two that fit alike the one
    // with more pixels wins (a "1" fits inside other digits), and only as large ones count against it.
    // `first`: of two that fit alike at different places, the leftmost (the first digit, not the second).
    let best = |xa: f64, xb: f64, ya: f64, yb: f64, first: bool| -> Option<(u8, f64, usize, usize, usize, f64)> {
        let mut fits: Vec<(u8, f64, usize, usize, usize, usize)> = digits
            .iter()
            .filter_map(|(d, t, pw)| {
                let (v, x, y) = masked_best(&g, t, xa as i64, xb as i64, ya as i64, yb as i64)?;
                let (white, dark) = white_dark(&g, t, x, y);
                let v = if white >= 140.0 && white - dark >= 90.0 { v } else { 0.0 };
                Some((*d, v, x, y, *pw, t.px.len()))
            })
            .collect();
        fits.sort_by(|a, b| b.1.total_cmp(&a.1));
        let top_score = fits.first()?.1;
        let alike = fits.iter().filter(|f| top_score - f.1 < 0.02);
        let left = if first { alike.clone().map(|f| f.2).min()? } else { usize::MAX };
        let top = *alike.filter(|f| !first || f.2 <= left + 1).max_by_key(|f| f.5)?;
        let second = fits
            .iter()
            .filter(|f| f.0 != top.0 && f.5 as f64 >= 0.9 * top.5 as f64 && (f.2 as f64 - top.2 as f64).abs() <= 1.5 * s)
            .map(|f| f.1)
            .fold(f64::MIN, f64::max);
        Some((top.0, top.1, top.2, top.3, top.4, second))
    };
    let mut out: Quickslot = [None; 8];
    for (slot, item) in out.iter_mut().enumerate() {
        let left = (slot % 4) as f64 * QS_W / 4.0 * s;
        let top = (slot / 4) as f64 * QS_H / 2.0 * s;
        let right = left + QS_W / 4.0 * s;
        let Some(first) = best(left, left + 7.0 * s, top + 21.0 * s, top + 27.0 * s, true) else { continue };
        if !count_digit_ok(first.1, first.5, s) {
            continue;
        }
        let (mut value, mut x, y, mut pw) = (first.0 as u32, first.2 as f64, first.3 as f64, first.4);
        let mut scores = vec![first.1];
        for _ in 0..4 {
            let expect = x + pw as f64 * s;
            if expect + 4.0 * s > right + 2.0 * s {
                break;
            }
            let Some(next) = best(expect - reach, expect + reach, y - 1.0, y + 1.0, false) else { break };
            if !count_digit_ok(next.1, next.5, s) {
                break;
            }
            value = value * 10 + next.0 as u32;
            scores.push(next.1);
            x = next.2 as f64;
            pw = next.4;
        }
        if scores.len() > 4 || value == 0 {
            continue;
        }
        *item = Some(value);
    }
    Some(out)
}

/// What a quickslot slot holds, from its icon: the consumable (potions and food) whose icon fits
/// best over the slot put back to 1x, leaving out its count (from 22 game px down) and key letter
/// (top left 10 x 10). None unless one fits well and clearly better than any other.
pub fn identify_slot(frame: &Rgba, label: Label, slot: usize) -> Option<u32> {
    identify_cached(frame, label, slot, &mut IconCache::default())
}

#[derive(Default)]
pub(super) struct IconCache {
    pixels: Vec<[f32; 3]>,
    item: Option<u32>,
}

pub(super) fn identify_cached(frame: &Rgba, label: Label, slot: usize, cache: &mut IconCache) -> Option<u32> {
    let s = label.scale;
    const PAD: f64 = 4.0;
    let (bw, bh) = (QS_W / 4.0, QS_H / 2.0);
    let left = label.x as f64 + (QS_DX + (slot % 4) as f64 * bw - PAD) * s;
    let top = label.y as f64 + (QS_DY + (slot / 4) as f64 * bh - PAD) * s;
    let (nw, nh) = ((bw + 2.0 * PAD).round() as usize, (bh + 2.0 * PAD).round() as usize);
    let (x0, y0) = (left.round(), top.round());
    let (x1, y1) = (x0 + nw as f64 * s, y0 + nh as f64 * s);
    if x0 < 0.0 || y0 < 0.0 || x1.round() as usize > frame.width || y1.round() as usize > frame.height {
        return None;
    }
    let cut = frame.cut([x0 as usize, y0 as usize, x1.round() as usize, y1.round() as usize]);
    let (cw, ch) = (cut.width, cut.height);
    let channel = |c: usize| -> Vec<f32> {
        let plane: Vec<f32> = cut.data.chunks_exact(4).map(|p| p[c] as f32).collect();
        if (s - 1.0).abs() < 1e-9 && cw == nw && ch == nh { plane } else { resample(&plane, cw, ch, nw, nh) }
    };
    let rgb = [channel(0), channel(1), channel(2)];
    let p = PAD as usize;
    // Match the classifier's exact input, including at non-native scales.
    // A changed count or key alone does not invalidate the icon.
    let mut pixels = Vec::with_capacity(nw * (p + 22));
    for y in 0..p + 22 {
        for x in 0..nw {
            let i = y * nw + x;
            pixels.push(if y < p + 10 && x < p + 10 {
                [0.0; 3]
            } else {
                [rgb[0][i], rgb[1][i], rgb[2][i]]
            });
        }
    }
    if cache.pixels != pixels {
        cache.item = classify_icon(&pixels, nw, nh, p);
        cache.pixels = pixels;
    }
    cache.item
}

// The count clips whole rows. At a fixed height only the key label
// changes the template mask as the icon slides horizontally. Entry k
// describes the remaining RGB samples with k columns under the key.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Moments {
    n: f64,
    sum: f64,
    squares: f64,
}

impl Moments {
    fn add(&mut self, pixel: Colour) {
        self.n += 3.0;
        self.sum += pixel.sum;
        self.squares += pixel.squares;
    }
}

fn icon_moments(visible: &[(usize, usize, Colour)], oy: usize, key: usize, table: &mut [Moments]) {
    table.fill(Moments::default());
    for &(dx, dy, pixel) in visible {
        table[0].add(pixel);
        if dx < key && oy + dy < key {
            table[dx + 1].add(pixel);
        }
    }
    for k in 1..=key {
        let (prev, column) = (table[k - 1], table[k]);
        table[k] = Moments {
            n: prev.n - column.n,
            sum: prev.sum - column.sum,
            squares: prev.squares - column.squares,
        };
    }
}

fn classify_icon(pixels: &[[f32; 3]], nw: usize, nh: usize, p: usize) -> Option<u32> {
    let image: Vec<_> = pixels.iter().map(|c| Colour::new(c.map(f64::from))).collect();
    let mut fits: Vec<(f64, u32)> = Vec::new();
    let key = p + 10;
    let mut table = vec![Moments::default(); key + 1];
    for icon in &templates().icons {
        if icon.w > nw || icon.h > nh {
            continue;
        }
        let mut best = f64::MIN;
        for oy in 0..=(nh - icon.h) {
            let end = icon.px.partition_point(|&(_, dy, _)| oy + dy < p + 22);
            let visible = &icon.px[..end];
            icon_moments(visible, oy, key, &mut table);
            for ox in 0..=(nw - icon.w) {
                let Moments { n, sum: sb, squares: sbb } = table[key.saturating_sub(ox)];
                if n < 150.0 {
                    continue;
                }
                // identify_cached zeros image pixels under the key, so they
                // contribute nothing to the image moments or dot product.
                let (mut sa, mut saa, mut sab) = (0f64, 0f64, 0f64);
                let base = oy * nw + ox;
                for (dx, dy, b) in visible {
                    let a = &image[base + dy * nw + dx];
                    sa += a.sum;
                    saa += a.squares;
                    sab += a.rgb[0] * b.rgb[0];
                    sab += a.rgb[1] * b.rgb[1];
                    sab += a.rgb[2] * b.rgb[2];
                }
                let va = saa - sa * sa / n;
                let vb = sbb - sb * sb / n;
                if va <= 1e-3 || vb <= 1e-3 {
                    continue;
                }
                best = best.max((sab - sa * sb / n) / (va * vb).sqrt());
            }
        }
        fits.push((best, icon.item_id));
    }
    fits.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (top_score, item) = *fits.first()?;
    let second = fits.get(1).map_or(f64::MIN, |f| f.0);
    (top_score >= ICON_MIN && top_score - second >= ICON_MARGIN).then_some(item)
}

const ICON_MIN: f64 = 0.7;
const ICON_MARGIN: f64 = 0.05;

/// The level boxes left of the label, on the same bar.
fn read_level(g: &Searchable, cache: &mut StatusCache, label: Label) -> Option<u16> {
    let s = label.scale;
    let previous = cache.level_anchor.take();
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
    // Once found, check the anchor again with every digit template. A
    // weak match, a resize or an obscured digit requires a full search.
    let nearby = previous.and_then(|(dx, dy, scale, digit)| {
        if (s - scale).abs() > 0.01 {
            return None;
        }
        let x = (label.x as i64 + dx) as f64;
        let y = (label.y as i64 + dy) as f64;
        let hit = fit(x - 1.0, x + 1.0, y - 1.0, y + 1.0)?;
        (hit.0 == digit && hit.1 >= BOX_MIN && hit.1 - hit.4 >= 0.02).then_some(hit)
    });
    let (d, v, ax, ay, second) = if let Some(hit) = nearby {
        hit
    } else {
        // Any box first (on the whole stretch every 2 px, then exactly around it).
        let mut any: Option<(u8, f64, usize, usize)> = None;
        for (d, t) in &set.level {
            if let Some(hit) = g.best_stepped(t, x0 as i64, x1 as i64, y0 as i64, y1 as i64, 2) {
                if any.is_none_or(|a| hit.v > a.1) {
                    any = Some((*d, hit.v, hit.x, hit.y));
                }
            }
        }
        // A pair of identical thin digits (77) can both fall between the
        // 2px probes. Search the standard level box at full resolution too.
        let lx = label.x as f64 - 393.0 * s;
        let ly = label.y as f64 + 8.0 * s;
        if let Some((d, v, x, y, _)) = fit(lx - 20.0 * s, lx + 28.0 * s, ly - 5.0 * s, ly + 5.0 * s) {
            if any.is_none_or(|a| v > a.1) {
                any = Some((d, v, x, y));
            }
        }
        let (_, v, ax, ay) = any?;
        if v < BOX_MIN {
            return None;
        }
        fit(ax as f64 - 1.0, ax as f64 + 1.0, ay as f64 - 1.0, ay as f64 + 1.0)?
    };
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
    let level = (1..=250).contains(&level).then_some(level)?;
    cache.level_anchor = Some((ax as i64 - label.x as i64, ay as i64 - label.y as i64, s, d));
    Some(level)
}

/// The status bar in a frame, if read. `cache` keeps the label's place, so later frames
/// look there first; until it is found, each frame searches another band of the frame.
pub fn read_status(frame: &Rgba, cache: &mut StatusCache) -> Option<StatusRead> {
    cache.miss = None;
    if frame.width == 0 || frame.height == 0 || blank(frame) {
        cache.miss = Some(Miss::Blank);
        return None;
    }
    let h = frame.height;
    let bh = band_height(h);
    // The band ends a little below the label: everything read is on its row.
    let home = match cache.last {
        Some(l) => (l.y + 80).saturating_sub(bh).min(h - bh),
        None => h - bh,
    };
    if let Some(l) = cache.last.filter(|l| l.y < h && l.x < frame.width) {
        // A tracked frame only needs the gauge row and the level search
        // (14 px above, 16 below plus the glyph height). Include the local
        // position and scale refinement margins. Keep full-frame coordinates
        // for the other readers and fall back to the original band on a miss.
        let scale = l.scale + 0.15;
        let top = home.max(l.y.saturating_sub((20.0 * scale).ceil() as usize + 4));
        let end = (home + bh).min(l.y + (36.0 * scale).ceil() as usize + 5);
        let g = rows(frame, top, end - top);
        let full = Searchable::of(&g);
        if let Some(label) = refine(&full, cache, l.x as f64, (l.y - top) as f64, l.scale, 3.0) {
            return read_found(&full, cache, top, label);
        }
    }
    let tops = strip_tops(h, bh, home);
    let top = tops[cache.probe % tops.len()];
    cache.probe += 1;
    let g = rows(frame, top, bh);
    let full = Searchable::of(&g);
    let guess = if top + bh == h {
        centred_hud(&full, cache, h)
    } else {
        None
    };
    let Some(label) = guess.or_else(|| search(&g, &full, cache)) else {
        cache.miss = Some(Miss::Label);
        return None;
    };
    read_found(&full, cache, top, label)
}

// Reuse the integral images used for localization instead of building them
// a second time for the level, HP, MP and EXP fields.
fn read_found(full: &Searchable, cache: &mut StatusCache, top: usize, label: Label) -> Option<StatusRead> {
    let label = Label {
        scale: exact_scale(full, cache, label).unwrap_or(label.scale),
        ..label
    };
    cache.last = Some(Label {
        y: label.y + top,
        ..label
    });
    let Some((text, exp_percent)) = read_text(full, cache, label) else {
        cache.miss = Some(Miss::Text);
        cache.text_misses += 1;
        if cache.text_misses > TEXT_MISSES {
            cache.last = None;
            cache.text_misses = 0;
        }
        return None;
    };
    cache.probe = 0;
    cache.text_misses = 0;
    let level = read_level(full, cache, label);
    let hp = read_pair(full, cache, label, true);
    let mp = read_pair(full, cache, label, false);
    Some(StatusRead {
        level,
        exp_percent,
        text,
        hp,
        mp,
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
    fn quickslot_moments_match_direct_mask_at_every_placement() {
        let key = 14;
        let mut table = vec![Moments::default(); key + 1];
        for icon in &templates().icons {
            for oy in 0..=43 - icon.h {
                let end = icon.px.partition_point(|&(_, dy, _)| oy + dy < 26);
                icon_moments(&icon.px[..end], oy, key, &mut table);
                for ox in 0..=44 - icon.w {
                    let mut direct = Moments::default();
                    for &(dx, dy, pixel) in &icon.px {
                        if oy + dy < 26 && (ox + dx >= key || oy + dy >= key) {
                            direct.add(pixel);
                        }
                    }
                    assert_eq!(table[key.saturating_sub(ox)], direct, "{} at {ox},{oy}", icon.item_id);
                }
            }
        }
    }

    #[test]
    fn templates_load() {
        let t = templates();
        assert_eq!((t.label.w, t.label.h), (25, 13));
        assert_eq!(t.gauge.len(), 15);
        assert_eq!(t.count.len(), 10);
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
        assert!(allowed_pair("[12").contains(&'/'));
        assert_eq!(allowed_pair("[123456"), &['/']);
        assert_eq!(allowed_pair("[12/"), DIGITS);
        assert!(allowed_pair("[12/3").contains(&']'));
    }
}
