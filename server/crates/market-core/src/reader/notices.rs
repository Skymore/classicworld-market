//! The system messages at the bottom right of the game screen ("You have gained mesos (+147)",
//! "Pelvic Bone x1 earned. (Etc)"), for the website grind tracker's mesos and pickups.
//!
//! They are drawn in the shop's 1-bit pixel font (font.json, plus "(", "+" and ")"), right-aligned
//! to the game's right edge, one line every 14 game px, newest at the bottom, fading as they age.
//! The region (fixed from the status bar's EXP label) is sampled at game pixel centres, which
//! undoes a bilinear stretch exactly; the grid phase is searched for the crispest picture.

use std::sync::OnceLock;

use serde::Serialize;

use super::font::{exact_line, fix_il};
use super::image::Gray;
use super::status::Label;
use super::templates::{self, Font};
use super::Rgba;

/// The messages' box from the EXP label's top left, in game px.
const DX0: f64 = 362.0;
const DX1: f64 = 645.0;
const DY0: f64 = -262.0;
const DY1: f64 = -88.0;

const OPEN: [&str; 13] = [
    "...", "..#", ".#.", ".#.", "#..", "#..", "#..", "#..", "#..", ".#.", ".#.", "..#", "...",
];
const CLOSE: [&str; 13] = [
    "...", "#..", ".#.", ".#.", "..#", "..#", "..#", "..#", "..#", ".#.", ".#.", "#..", "...",
];
const PLUS: [&str; 13] = [
    ".....", ".....", ".....", "..#..", "..#..", "#####", "..#..", "..#..", ".....", ".....", ".....",
    ".....", ".....",
];

fn font() -> &'static Font {
    static F: OnceLock<Font> = OnceLock::new();
    F.get_or_init(|| templates::font().with_glyphs(&[("(", &OPEN), (")", &CLOSE), ("+", &PLUS)]))
}

/// One message line as read (bottom first in `read_notices`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Notice {
    pub text: String,
    /// Glyph runs the font could not spell.
    pub unknown: usize,
    /// Drawn at full brightness: a message that just came (they fade within a second).
    pub fresh: bool,
}

/// What a message means for the tracker.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    Mesos { amount: u64 },
    Item { name: String, quantity: u32, tab: String },
    Exp { amount: u64, party: bool },
}

fn number(s: &str) -> Option<u64> {
    let digits: String = s.chars().filter(|c| *c != ',').collect();
    (!digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())).then(|| digits.parse().ok())?
}

/// The meaning of a message line, if it is one the tracker counts.
pub fn parse(text: &str) -> Option<Event> {
    if let Some(rest) = text.strip_prefix("You have gained mesos (+") {
        return Some(Event::Mesos { amount: number(rest.strip_suffix(')')?)? });
    }
    if let Some(rest) = text.strip_prefix("You received EXP (+") {
        return Some(Event::Exp { amount: number(rest.strip_suffix(')')?)?, party: false });
    }
    if let Some(rest) = text.strip_prefix("Bonus EXP for PARTY (+") {
        return Some(Event::Exp { amount: number(rest.strip_suffix(')')?)?, party: true });
    }
    // "<item> x<n> earned. (<tab>)"
    let (head, tab) = text.rsplit_once(" earned. (")?;
    let tab = tab.strip_suffix(')')?;
    let (name, quantity) = head.rsplit_once(" x")?;
    let quantity: u32 = quantity.parse().ok()?;
    (!name.is_empty() && quantity > 0 && !tab.is_empty()).then(|| Event::Item {
        name: name.to_string(),
        quantity,
        tab: tab.to_string(),
    })
}

#[cfg(test)]
/// Bilinear sample of `g` at (x, y), clamped.
fn sample(g: &Gray, x: f64, y: f64) -> f32 {
    let x = x.clamp(0.0, (g.w - 1) as f64);
    let y = y.clamp(0.0, (g.h - 1) as f64);
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(g.w - 1), (y0 + 1).min(g.h - 1));
    let (fx, fy) = ((x - x0 as f64) as f32, (y - y0 as f64) as f32);
    let a = g.at(x0, y0) * (1.0 - fx) + g.at(x1, y0) * fx;
    let b = g.at(x0, y1) * (1.0 - fx) + g.at(x1, y1) * fx;
    a * (1.0 - fy) + b * fy
}

/// The messages' box on game pixels (brightest channel, so yellow and grey text count).
pub fn game_pixels(frame: &Rgba, label: Label) -> Option<Gray> {
    box_pixels(frame, label, false)
}

/// With `shadowed`, only pixels with the text's drop shadow: the messages are drawn with a dark
/// pixel to the lower right (1 game px), so along that diagonal a text pixel runs into
/// something much darker within a few steps; light stone or sky as bright as the text does not.
fn box_pixels(frame: &Rgba, label: Label, shadowed: bool) -> Option<Gray> {
    let s = label.scale;
    let sx0 = label.x as f64 + DX0 * s;
    let sy0 = label.y as f64 + DY0 * s;
    let (w, h) = ((DX1 - DX0) as usize, (DY1 - DY0) as usize);
    let (bx0, by0) = (sx0.floor().max(0.0) as usize, sy0.floor().max(0.0) as usize);
    let bx1 = ((sx0 + w as f64 * s).ceil() as usize + 2).min(frame.width);
    let by1 = ((sy0 + h as f64 * s).ceil() as usize + 2).min(frame.height);
    if bx1 <= bx0 + 8 || by1 <= by0 + 8 {
        return None;
    }
    let mut d = Vec::with_capacity((bx1 - bx0) * (by1 - by0));
    // Pixels of a new message's colour (old lines fade into the map).
    let mut tinted = Vec::with_capacity((bx1 - bx0) * (by1 - by0));
    for y in by0..by1 {
        for x in bx0..bx1 {
            let (r, g, b) = frame.rgb(x, y);
            d.push(r.max(g).max(b) as f32);
            let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
            tinted.push(lo >= TEXT_MIN && hi - lo <= TEXT_SPREAD);
        }
    }
    let mut screen = Gray::new(bx1 - bx0, by1 - by0, d);
    if shadowed {
        let step = s.round().max(1.0) as usize;
        // A stroke's pixels are about one brightness (a fading or smoothed one takes some of the
        // map); what this lets in from a white map is only allowed, never certain.
        let even = 16.0;
        let (sw, sh) = (screen.w, screen.h);
        // Along the diagonal through the stroke (as bright as this pixel; "X" runs that way for
        // 9 px), then the shadow:
        // text less shadow is 224 times the line's opacity whatever the map behind.
        // CERTAIN when the shadow is the very next pixel (then this is the text, whatever the map:
        // the shadow is the text moved one step); ALLOWED further along (inside a "\" stroke, or
        // a map as white as the text running into it).
        let shadow = |x: usize, y: usize| -> f32 {
            if !tinted[y * sw + x] {
                return 0.0;
            }
            let v = screen.at(x, y);
            for k in 1..=12 {
                let (xx, yy) = (x + k * step, y + k * step);
                if xx >= sw || yy >= sh {
                    return 0.0;
                }
                let u = screen.at(xx, yy);
                if v - u > SHADOW_STEP {
                    return if k == 1 { CERTAIN } else { ALLOWED };
                }
                if (u - v).abs() > even {
                    return 0.0;
                }
            }
            0.0
        };
        let d = (0..sh).flat_map(|y| (0..sw).map(move |x| (x, y))).map(|(x, y)| shadow(x, y)).collect();
        screen = Gray::new(sw, sh, d);
    }
    if (s - 1.0).abs() < 1e-9 {
        let (ox, oy) = (sx0 as usize - bx0, sy0 as usize - by0);
        let gw = w.min(screen.w - ox);
        let gh = h.min(screen.h - oy);
        let d = (0..gh).flat_map(|y| (0..gw).map(move |x| (x, y))).map(|(x, y)| screen.at(x + ox, y + oy)).collect();
        return Some(Gray::new(gw, gh, d));
    }
    // Game pixel (u, v) has its centre at screen ((u + 0.5) s - 0.5 + p) from the box's origin;
    // the label's place fixes p to within a screen px, so the phase is searched in that range.
    let (ox, oy) = (sx0 - bx0 as f64, sy0 - by0 as f64);
    Some(sharpest_grid(&screen, w, h, s, ox, oy))
}

// Five horizontal offsets crossed with five vertical ones. Resample each
// horizontal phase once; all five vertical offsets share the result.
// Preserve the scalar sampler's f32 operations and row-major tie order.
fn sharpest_grid(screen: &Gray, w: usize, h: usize, s: f64, ox: f64, oy: f64) -> Gray {
    const PHASES: [f64; 5] = [-0.5, -0.25, 0.0, 0.25, 0.5];
    let axis = |n: usize, size: usize, origin: f64, offset: f64| {
        (0..n).map(|i| {
            let pos = (origin + (i as f64 + 0.5) * s - 0.5 + offset).clamp(0., (size - 1) as f64);
            let left = pos as usize;
            (left, (left + 1).min(size - 1), (pos - left as f64) as f32)
        }).collect::<Vec<_>>()
    };
    let ys = PHASES.map(|dy| axis(h, screen.h, oy, dy));
    let mut horizontal = Vec::with_capacity(w * screen.h);
    let mut best = vec![0.; w * h];
    let mut candidate = vec![0.; w * h];
    let mut score = (usize::MAX, usize::MAX);
    for (xi, dx) in PHASES.into_iter().enumerate() {
        let xs = axis(w, screen.w, ox, dx);
        horizontal.clear();
        for row in screen.d.chunks_exact(screen.w) {
            horizontal.extend(xs.iter().map(|&(a, b, t)| row[a] * (1. - t) + row[b] * t));
        }
        for (yi, coords) in ys.iter().enumerate() {
            let order = yi * PHASES.len() + xi;
            let mut blur = 0;
            for (&(a, b, t), row) in coords.iter().zip(candidate.chunks_exact_mut(w)) {
                let aa = &horizontal[a*w..(a+1)*w];
                let bb = &horizontal[b*w..(b+1)*w];
                for ((v, &u), &l) in row.iter_mut().zip(aa).zip(bb) {
                    *v = u * (1. - t) + l * t;
                    blur += usize::from(*v > 70. && *v < 160.);
                }
                if (blur, order) >= score {
                    break;
                }
            }
            if (blur, order) < score {
                score = (blur, order);
                std::mem::swap(&mut best, &mut candidate);
            }
        }
    }
    Gray::new(w, h, best)
}

/// Most pixels a fuzzy read may get wrong, as a share of the glyph cells it covers.
const FUZZY_MAX: f64 = 0.12;
const GLYPH_COST: usize = 3;

// One bit per row of the 1-bit game font. Both matching passes compare
// the same columns many times, especially when two glyphs touch.
struct GlyphMask {
    text: &'static str,
    ink: Vec<u32>,
    shadow: Vec<u32>,
    casts: usize,
}

fn glyph_masks() -> &'static [GlyphMask] {
    static MASKS: OnceLock<Vec<GlyphMask>> = OnceLock::new();
    MASKS.get_or_init(|| {
        let f = font();
        assert!(f.band() <= u32::BITS as usize);
        f.glyphs.iter().map(|(text, rows)| {
            assert_eq!(rows.len(), f.band());
            let ink: Vec<u32> = (0..rows[0].len()).map(|x| {
                rows.iter().enumerate().fold(0, |m, (r, row)| {
                    m | (u32::from(row.as_bytes()[x] == b'#') << r)
                })
            }).collect();
            let shadow: Vec<_> = ink.iter().enumerate().map(|(i, col)| {
                col & !(ink.get(i + 1).copied().unwrap_or(0) >> 1)
            }).collect();
            let casts = shadow.iter().map(|m| m.count_ones() as usize).sum();
            GlyphMask { text, ink, shadow, casts }
        }).collect()
    })
}

fn columns(x0: i64, x1: i64, top: i64, band: usize, pixel: &dyn Fn(i64, i64) -> bool) -> Vec<u32> {
    (x0..x1).map(|x| {
        (0..band).fold(0, |m, r| m | (u32::from(pixel(x, top + r as i64)) << r))
    }).collect()
}

impl GlyphMask {
    fn cost(&self, actual: &[u32]) -> usize {
        self.ink.iter().zip(&self.shadow).zip(actual)
            .map(|((&ink, &shadow), &seen)| {
                ((seen & !ink) | (shadow & !seen)).count_ones() as usize
            }).sum()
    }
}

/// One line on baseline `base` from `x0` to `x1`, allowing a few wrong pixels: what a smoothed
/// (stretched) picture gives back on game pixels. Glyph runs split at blank columns; each run is
/// split into glyphs by dynamic programming over the font's glyphs (left-aligned in their cells).
fn fuzzy_line(f: &Font, ink: &dyn Fn(i64, i64) -> bool, x0: i64, x1: i64, base: i64) -> Option<String> {
    let top = base - f.above as i64;
    let band = f.band() as i64;
    let pixels = columns(x0, x1, top, f.band(), ink);
    let col = |x: i64| pixels[(x - x0) as usize] != 0;
    let glyphs = glyph_masks();
    let (mut text, mut wrong, mut cells) = (String::new(), 0usize, 0usize);
    let mut x = x0;
    let mut last_end: Option<i64> = None;
    while x < x1 {
        if !col(x) {
            x += 1;
            continue;
        }
        let a = x;
        while x < x1 && col(x) {
            x += 1;
        }
        let run_w = (x - a) as usize;
        let cells_in_run = &pixels[(a - x0) as usize..(x - x0) as usize];
        // best[i]: (cost, glyph count, text) reading the run's first i columns.
        let mut best: Vec<Option<(usize, usize, String)>> = vec![None; run_w + 1];
        best[0] = Some((0, 0, String::new()));
        for i in 0..run_w {
            let Some((cost, n, so_far)) = best[i].clone() else { continue };
            for glyph in glyphs {
                let gw = glyph.ink.len();
                for take in [gw, gw.saturating_sub(1)] {
                    if take == 0 || i + take > run_w {
                        continue;
                    }
                    let miss: usize = glyph.ink.iter().zip(&cells_in_run[i..i + take])
                        .map(|(a, b)| (a ^ b).count_ones() as usize).sum();
                    let score = (cost + miss + GLYPH_COST, n + 1);
                    let slot = &mut best[i + take];
                    if slot.as_ref().is_none_or(|b| score < (b.0, b.1)) {
                        *slot = Some((score.0, score.1, format!("{so_far}{}", glyph.text)));
                    }
                }
            }
        }
        let (cost, _, chars) = best[run_w].clone()?;
        if let Some(end) = last_end {
            if a - end >= 3 {
                text.push(' ');
            }
        }
        text.push_str(&chars);
        wrong += cost.saturating_sub(GLYPH_COST * chars.chars().count());
        cells += run_w * band as usize;
        last_end = Some(x);
    }
    (cells > 0 && (wrong as f64) <= FUZZY_MAX * cells as f64).then(|| fix_il(&text))
}

/// Edit distance (insert, delete, replace one char).
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for j in 0..b.len() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != b[j])).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

const PREFIXES: [&str; 3] = ["You have gained mesos (+", "You received EXP (+", "Bonus EXP for PARTY (+"];

/// A fuzzy read put right where it can be: no spaces inside numbers (a "1" leaves blank
/// columns), the known message starts snapped when only a few characters are off.
pub fn tidy(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c == ' ' {
            let before = out.chars().last();
            let after = chars.get(i + 1).copied();
            let numeric = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit() || c == ',');
            if (numeric(before) || before == Some('+')) && (numeric(after) || after == Some(')')) {
                continue;
            }
        }
        out.push(c);
    }
    if let Some(open) = out.rfind("(+") {
        let (head, tail) = out.split_at(open + 2);
        if let Some(p) = PREFIXES.iter().find(|p| distance(head, p) <= 3) {
            return format!("{p}{tail}");
        }
    }
    out
}

const TABS: [&str; 5] = ["Etc", "Use", "Setup", "Equip", "Cash"];

/// A pickup line's fixed end put right: over a map as white as the text "rn" can read as "m"
/// and "t" as "i:" ("x1 eamed. (Ei:c)"); the end is always " earned. (<tab>)".
pub fn snap_item(text: &str) -> String {
    // The tab in parentheses at the end; over a white map "(" and ")" may read as "?" (or "?"
    // may take "(" and the tab's first letter together).
    let Some(open) = text.rfind(' ') else { return text.to_string() };
    let (head, tail) = text.split_at(open);
    let tab = tail[1..].trim_start_matches(['(', '?']).trim_end_matches([')', '?']);
    if tab.is_empty() || tab.contains('?') || !(tail[1..].starts_with(['(', '?']) && tail.ends_with([')', '?'])) {
        return text.to_string();
    }
    let Some(word) = head.rfind(' ') else { return text.to_string() };
    let (name, verb) = head.split_at(word);
    if !name.rsplit_once(" x").is_some_and(|(_, q)| !q.is_empty() && q.chars().all(|c| c.is_ascii_digit())) || distance(verb, " earned.") > 3 {
        return text.to_string();
    }
    let Some(tab) = TABS.iter().filter(|t| distance(tab, t) <= 2).min_by_key(|t| distance(tab, t)) else { return text.to_string() };
    format!("{name} earned. ({tab})")
}

/// The message lines in the box, newest (bottom) first; a line that shows but does not read is "?".
/// Read twice: as text brighter than a dark map, and as pixels with the text's drop shadow only
/// (over a light map, sky or stone, the first takes the scene for text); more letters wins.
pub fn read_notices(frame: &Rgba, label: Label) -> Vec<Notice> {
    let (Some(g), Some(shadowed)) = (game_pixels(frame, label), box_pixels(frame, label, true)) else {
        return Vec::new();
    };
    // Letters read, less three for each that did not.
    let letters = |lines: &[Notice]| -> i64 {
        lines.iter().flat_map(|n| n.text.chars()).map(|c| match c { '?' => -3, ' ' => 0, _ => 1 }).sum()
    };
    let dark = read_lines(&g, &g, label, 0.0, false);
    let light = read_lines(&shadowed, &g, label, LIGHT_FLOOR, std::env::var("FUZZY").is_ok());
    let best = if letters(&light) > letters(&dark) { light } else { dark };
    if label.scale == 1.0 && g.w > 1 && g.h > 1 {
        let mut faded = read_lines(&contrast(&g), &g, label, FADED_FLOOR, false);
        complete_neighbours(&mut faded);
        faded.retain(|n| parse(&n.text).is_some());
        // Prefer the normal pass unless we recover additional economic
        // events. Extra faded EXP lines alone must not move the tracker.
        let pickups = |rows: &[Notice]| rows.iter()
            .filter(|n| matches!(parse(&n.text), Some(Event::Item { .. } | Event::Mesos { .. })))
            .count();
        if pickups(&faded) > pickups(&best) && letters(&faded) > letters(&best) {
            return faded;
        }
    }
    best
}

// Only fill complementary single gaps in two otherwise matching long item
// names. Both rows must independently have a legible count and category.
fn complete_neighbours(lines: &mut [Notice]) {
    for i in 1..lines.len() {
        let a = &lines[i - 1].text;
        let b = &lines[i].text;
        if !a.is_ascii() || !b.is_ascii() || a.len() != b.len() || a == b {
            continue;
        }
        let Some((name, suffix)) = a.rsplit_once(" x") else { continue };
        if name.len() < 10 || !name.contains('?') || !b.rsplit_once(" x").is_some_and(|(n, t)| n.contains('?') && t == suffix) || !partial_item(a) || !partial_item(b)
            || a.matches('?').count() != 1 || b.matches('?').count() != 1 {
            continue;
        }
        let full: String = a.chars().zip(b.chars()).map(|(x, y)| if x == '?' { y } else { x }).collect();
        if !full.contains('?') && fits_partial(a, &full) && fits_partial(b, &full) {
            for row in &mut lines[i - 1..=i] {
                row.text.clone_from(&full);
                row.unknown = 0;
            }
        }
    }
}

// On a fading message, the difference between a stroke and its diagonal
// shadow is nearly constant across the line, even over a bright cloud.
// Estimate it locally, since older lines above have a different opacity.
const FADED_FLOOR: f32 = 2.0;

fn contrast(g: &Gray) -> Gray {
    let mut mask = Gray::new(g.w, g.h, vec![0.0; g.w * g.h]);
    for y in 0..g.h - 1 {
        let delta = |x: usize, y: usize| (g.at(x, y) - g.at(x + 1, y + 1)).max(0.) as usize;
        let mut hist = [0u32; 256];
        for yy in y.saturating_sub(3)..=(y + 3).min(g.h - 2) {
            for x in g.w.saturating_sub(175)..g.w - 1 {
                let d = delta(x, yy);
                if d >= 35 {
                    hist[d] += 1;
                }
            }
        }
        let Some((mode, &n)) = hist.iter().enumerate().max_by_key(|(_, n)| **n) else { continue };
        if n < 5 {
            continue;
        }
        for x in 0..g.w - 1 {
            if delta(x, y).abs_diff(mode) <= 20 && g.at(x, y) >= 90.0 {
                mask.d[y * g.w + x] = CERTAIN;
                for k in 1..=x.min(y).min(10) {
                    if (g.at(x - k, y - k) - g.at(x, y)).abs() > 35.0 {
                        break;
                    }
                    let a = (y - k) * g.w + x - k;
                    mask.d[a] = mask.d[a].max(ALLOWED);
                }
            }
        }
    }
    mask
}

/// A new message is white, nearly opaque: its pixels are light and grey whatever the map.
const TEXT_MIN: u8 = 200;
const TEXT_SPREAD: u8 = 20;

/// The shadow pass's marks: text for sure, and maybe text.
const CERTAIN: f32 = 255.0;
const ALLOWED: f32 = 128.0;

/// How much darker the shadow is than the text, at the least (a faded line's is less).
const SHADOW_STEP: f32 = 90.0;

/// The ink floor over a light map: new messages are drawn about 230 bright, light stone and
/// sky are often over 120.
const LIGHT_FLOOR: f32 = 1.0;

fn read_lines(g: &Gray, plain: &Gray, label: Label, floor: f32, fuzzy: bool) -> Vec<Notice> {
    let f = font();
    let (above, below) = (f.above as i64, f.below as i64);
    let (w, h) = (g.w as i64, g.h as i64);
    let at = |x: i64, y: i64| if x >= 0 && y >= 0 && x < w && y < h { g.at(x as usize, y as usize) } else { 0.0 };
    // The text of a line on baseline `base`: right-aligned, so from the rightmost bright column
    // leftwards while the gaps stay word-sized (the game scene further left is not text); "x1  earned"
    // has two spaces after the 1.
    let span = |base: i64| -> Option<(i64, f32)> {
        let lit = |x: i64| (base - above..=base + below).any(|y| at(x, y) > floor.max(120.0));
        let right = (0..w).rev().find(|&x| lit(x))?;
        // Messages end at the game's right edge: something lit only further left is the scene.
        if right < w - 24 {
            return None;
        }
        let (mut x, mut left, mut gap) = (right, right, 0);
        while x > 0 && gap <= 10 {
            x -= 1;
            if lit(x) {
                left = x;
                gap = 0;
            } else {
                gap += 1;
            }
        }
        if right - left < 8 {
            return None;
        }
        let peak = (left..=right)
            .flat_map(|x| (base - above..=base + below).map(move |y| (x, y)))
            .map(|(x, y)| at(x, y))
            .fold(0f32, f32::max);
        Some((left, peak))
    };
    let exact = (label.scale - 1.0).abs() < 1e-9 && !fuzzy;
    // How bright the text itself is (its pixels on the plain picture, as this pass found them).
    let lit = |left: i64, base: i64, text: &dyn Fn(i64, i64) -> bool| -> bool {
        let (mut sum, mut n) = (0f32, 0f32);
        for y in base - above..=base + below {
            for x in left..w {
                if text(x, y) && x >= 0 && y >= 0 && (x as usize) < plain.w && (y as usize) < plain.h {
                    sum += plain.at(x as usize, y as usize);
                    n += 1.0;
                }
            }
        }
        n > 0.0 && sum / n >= FRESH
    };
    let read = |base: i64| -> Option<Notice> {
        let (left, peak) = span(base)?;
        // This line's text is more than half as bright as its brightest pixel (old lines fade);
        // a smoothed picture's strokes are dimmer.
        let cut = (peak * if exact { 0.55 } else { 0.42 }).max(60.0).max(floor);
        let ink = |x: i64, y: i64| x >= left && at(x, y) > cut;
        if exact && floor > 0.0 {
            let certain = |x: i64, y: i64| x >= left && at(x, y) > (CERTAIN + ALLOWED) / 2.0;
            let allowed = |x: i64, y: i64| x >= left && at(x, y) > ALLOWED / 2.0;
            // A mesos or EXP line read whole against its known form first.
            let fresh = lit(left, base, &certain);
            if let Some(text) = known_line(f, &certain, base) {
                return Some(Notice { text, unknown: 0, fresh });
            }
            let line = wild_line(f, &certain, &allowed, left, w, base, floor == FADED_FLOOR)?;
            return Some(Notice { text: snap_item(&fix_il(&line.0)), unknown: line.1, fresh });
        }
        let fresh = lit(left, base, &ink);
        if exact {
            let line = exact_line(f, &ink, left, w, base)?;
            return Some(Notice { text: snap_item(&fix_il(&line.text)), unknown: line.unknown, fresh });
        }
        let text = tidy(&fuzzy_line(f, &ink, left, w, base)?);
        // Only lines that mean something are trusted from a fuzzy read.
        parse(&text).map(|_| Notice { text, unknown: 0, fresh })
    };
    // Baselines: the bottom row of most letters, so a row with many bright pixels over a much
    // darker one (descenders are few). Every candidate is read; lines are then picked from the
    // bottom up at least 12 rows apart.
    let lit_row = |y: i64| (0..w).filter(|&x| at(x, y) > if floor == FADED_FLOOR { 190.0 } else { 110.0 }).count();
    let profile: Vec<usize> = (0..h).map(lit_row).collect();
    let mut read_at: Vec<(i64, Notice)> = Vec::new();
    for base in (above..h - below).rev() {
        let here = profile[base as usize];
        let under = profile[(base + 1) as usize];
        if here < 6 || under * 2 > here {
            continue;
        }
        // A line partly hidden (the mouse pointer over it) is kept with "?" for what did not
        // read: the tracker counts it once it reads whole.
        if let Some(n) = read(base).filter(|n| n.unknown == 0 || partial_ok(&n.text)) {
            read_at.push((base, n));
        }
    }
    let mut lines: Vec<Notice> = Vec::new();
    let mut last_base: Option<i64> = None;
    for (base, n) in read_at {
        if let Some(prev) = last_base {
            let gap = prev - base;
            if gap < 12 {
                continue;
            }
            // A line between two read ones that did not read itself.
            for _ in 0..((gap + 7) / 14 - 1).clamp(0, 6) {
                lines.push(Notice { text: "?".into(), unknown: 1, fresh: false });
            }
        }
        lines.push(n);
        last_base = Some(base);
    }
    // Trailing unreadable lines (faded tops) tell nothing.
    while lines.last().is_some_and(|n| n.text == "?") {
        lines.pop();
    }
    lines
}

/// The last column of a message's text in the box: every line ends at the game's right edge
/// less 8 (")" of a mesos or EXP line, measured on 322 lines of a 1x recording).
const LINE_END: i64 = 274;

/// The game's spacing: blank columns between two glyphs are 2 plus the left glyph's right
/// bearing plus the right glyph's left one; a space is 5 instead of 2. Fitted with no error
/// to 798 gaps of a 1x recording; glyphs not in it are taken as 0.
fn bearings(c: char) -> (i64, i64) {
    match c {
        '(' => (0, -1),
        ')' | '+' => (-1, 0),
        '1' => (0, 2),
        'A' | 'R' | 'T' | 'X' | 'Y' | 'f' | 'v' => (-1, -1),
        'E' | 'r' => (0, -1),
        _ => (0, 0),
    }
}

/// Glyphs of `text` laid out as the game draws them: (glyph, left column), the last glyph's
/// last column at `end`.
fn layout(f: &Font, text: &str, end: i64) -> Option<Vec<(usize, i64)>> {
    let mut out = Vec::new();
    let (mut x, mut prev, mut space) = (0i64, None::<char>, false);
    for c in text.chars() {
        if c == ' ' {
            space = true;
            continue;
        }
        let glyph = f.glyphs.iter().position(|(g, _)| g.chars().eq(std::iter::once(c)))?;
        if let Some(p) = prev {
            x += bearings(p).1 + bearings(c).0 + if space { 5 } else { 2 };
        }
        out.push((glyph, x));
        x += f.glyphs[glyph].1[0].len() as i64;
        prev = Some(c);
        space = false;
    }
    let shift = end - (x - 1);
    Some(out.into_iter().map(|(g, gx)| (g, gx + shift)).collect())
}

const KNOWN: [&str; 3] = ["You have gained mesos", "You received EXP", "Bonus EXP for PARTY"];

// Glyph positions are offsets from the right edge. The font, digits,
// word shapes and 9 possible numeric suffixes never change between frames.
type Shape = Vec<(&'static GlyphMask, i64)>;

struct MessageShapes {
    digits: Vec<(char, &'static GlyphMask)>,
    words: Vec<Vec<Shape>>,
    tails: Vec<Shape>,
}

fn message_shapes() -> &'static MessageShapes {
    static SHAPES: OnceLock<MessageShapes> = OnceLock::new();
    SHAPES.get_or_init(|| {
        let masks = glyph_masks();
        let shape = |word: &str| -> Shape {
            layout(font(), word, 0).expect("known game font").into_iter()
                .map(|(k, x)| (&masks[k], x)).collect()
        };
        MessageShapes {
            digits: masks.iter().filter_map(|m| {
                m.text.chars().next().filter(|c| c.is_ascii_digit() && m.text.len() == 1).map(|d| (d, m))
            }).collect(),
            words: KNOWN.iter().map(|prefix| prefix.split(' ').rev().map(shape).collect()).collect(),
            tails: (1..=9).map(|n| shape(&format!("(+{})", "0".repeat(n)))).collect(),
        }
    })
}

/// A mesos or EXP line read as its known form: "(+", 1-9 digits and ")" from the right edge (a
/// digit takes 7 columns whatever it is, each the digit that fits best), then the prefix's words
/// right to left, a space being 4 to 6 columns (it varies by a column on screen). Over a map as
/// white as the text only the pixels right above the shadow are sure, too few to spell glyphs
/// freely but plenty to tell which of a few forms it is.
fn known_line(f: &Font, certain: &dyn Fn(i64, i64) -> bool, base: i64) -> Option<String> {
    let top = base - f.above as i64;
    let shapes = message_shapes();
    let pixels = columns(0, LINE_END + 1, top, f.band(), certain);
    let sure_in = |a: i64, b: i64| (a..b).map(|x| pixels[x as usize].count_ones() as usize).sum::<usize>();
    let cost_of = |glyphs: &[(&GlyphMask, i64)], end: i64| {
        let mut cost = 0;
        let mut casts = 0;
        for &(g, x) in glyphs {
            cost += g.cost(&pixels[(x + end) as usize..]);
            casts += g.casts;
        }
        (cost, casts)
    };
    let mut best: Option<(f64, String)> = None;
    let mut second = f64::MAX;
    for end in [LINE_END - 1, LINE_END] {
        for n in 1..=9usize {
            // "(+" digits ")"
            let tail = &shapes.tails[n - 1];
            let (mut cost, mut casts) = cost_of(&[tail[0], tail[1], tail[n + 2]], end);
            let mut number = String::new();
            let mut clear = true;
            for (_, x) in &tail[2..n + 2] {
                let mut fits: Vec<(usize, usize, char)> = shapes.digits.iter().map(|(d, glyph)| {
                    (glyph.cost(&pixels[(end + x) as usize..]), glyph.casts, *d)
                }).collect();
                fits.sort();
                let (c, k, d) = fits[0];
                // A digit only when no other digit fits nearly as well (half hidden, it is not read).
                clear &= fits.get(1).is_none_or(|f| f.0 >= c + DIGIT_MARGIN);
                cost += c;
                casts += k;
                number.push(d);
            }
            // Blank columns inside the tail hold nothing sure.
            for w in tail.windows(2) {
                cost += sure_in(end + w[0].1 + w[0].0.ink.len() as i64, end + w[1].1);
            }
            for (prefix, words) in KNOWN.iter().zip(&shapes.words) {
                let (mut pc, mut pk) = (cost, casts);
                let mut right = end + tail[0].1; // first column of "("
                let mut prev = '(';
                let mut ok = true;
                for (word, g) in prefix.split(' ').rev().zip(words) {
                    let last = word.chars().last().unwrap_or(' ');
                    let mut pick: Option<(usize, usize, i64)> = None;
                    for space in 4..=6 {
                        let end = right - space - bearings(last).1 - bearings(prev).0 - 1;
                        if end + g[0].1 < 0 { continue; }
                        let (mut c, k) = cost_of(g, end);
                        for w in g.windows(2) {
                            c += sure_in(end + w[0].1 + w[0].0.ink.len() as i64, end + w[1].1);
                        }
                        c += sure_in(end + 1, right);
                        if pick.is_none_or(|p| c < p.0) {
                            pick = Some((c, k, end + g[0].1));
                        }
                    }
                    let Some((c, k, start)) = pick else { ok = false; break };
                    pc += c;
                    pk += k;
                    right = start;
                    prev = word.chars().next().unwrap_or(' ');
                }
                if !ok || right < 6 {
                    continue;
                }
                // Nothing sure just left of the line.
                pc += sure_in(right - 6, right);
                let score = pc as f64 / pk.max(1) as f64;
                let text = if clear { format!("{prefix} (+{number})") } else { format!("{prefix} (+?)") };
                if best.as_ref().is_none_or(|(b, _)| score < *b) {
                    if let Some((b, t)) = &best {
                        if *t != text {
                            second = second.min(*b);
                        }
                    }
                    best = Some((score, text));
                } else if best.as_ref().is_some_and(|(_, t)| *t != text) {
                    second = second.min(score);
                }
            }
        }
    }
    let (score, text) = best?;
    if std::env::var("KNOWN_DEBUG").is_ok() {
        eprintln!("known {base} {score:.3} {second:.3} {text}");
    }
    (score <= KNOWN_MAX && second - score >= KNOWN_MARGIN && !text.contains('?')).then_some(text)
}

/// A known form is taken when at most this share of its shadow-casting pixels is off, and the
/// next best form (another prefix or digit count) is clearly worse.
const KNOWN_MAX: f64 = 0.4;
/// Pixels by which a digit must fit better than any other digit.
const DIGIT_MARGIN: usize = 2;
const KNOWN_MARGIN: f64 = 0.08;

/// One line from the shadow pass: glyph runs split at columns with no certain pixel (a run
/// broken by one such column inside a glyph, "X" at its crossing, is joined back), each run
/// spelled by glyphs covering every certain pixel and only allowed ones; touching glyphs and
/// gaps of up to 2 columns inside a run are tried. Text and runs that did not spell.
fn wild_line(f: &Font, certain: &dyn Fn(i64, i64) -> bool, allowed: &dyn Fn(i64, i64) -> bool, x0: i64, x1: i64, base: i64, faded: bool) -> Option<(String, usize)> {
    let top = base - f.above as i64;
    let band = f.band() as i64;
    let sure = |x: i64| (top..top + band).any(|y| certain(x, y));
    let maybe = |x: i64| (top..top + band).any(|y| allowed(x, y));
    let mut runs: Vec<(i64, i64)> = Vec::new();
    let mut x = x0;
    while x < x1 {
        if !sure(x) {
            x += 1;
            continue;
        }
        let a = x;
        while x < x1 && (sure(x) || (maybe(x) && x + 1 < x1 && sure(x + 1))) {
            x += 1;
        }
        runs.push((a, x));
    }
    if runs.is_empty() {
        return None;
    }
    // A glyph's edge column may hold only allowed pixels ("t"'s bar runs into its stem).
    for i in 0..runs.len() {
        let floor = if i == 0 { x0 } else { runs[i - 1].1 };
        let ceil = runs.get(i + 1).map_or(x1, |r| r.0);
        let (mut a, mut b) = runs[i];
        for _ in 0..2 {
            if a - 1 >= floor && maybe(a - 1) { a -= 1; }
            if b < ceil && maybe(b) { b += 1; }
        }
        runs[i] = (a, b);
    }
    let mut text = String::new();
    let mut unknown = 0;
    let mut last: Option<(i64, String)> = None;
    for (a, b) in runs {
        let (ch, sa, sb) = wild_split(f, certain, allowed, a, b, top, false)
            .or_else(|| faded.then(|| wild_split(f, certain, allowed, a, b, top, true)).flatten()).unwrap_or_else(|| {
            unknown += 1;
            ("?".to_string(), a, b)
        });
        // Spaces by the glyphs' own columns (the allowed edges may be the map).
        if let Some((end, prev)) = &last {
            if sa - end >= if prev.ends_with('1') { 6 } else { 3 } {
                text.push(' ');
            }
        }
        text.push_str(&ch);
        last = Some((sb, ch));
    }
    Some((text, unknown))
}

/// Each glyph costs this much more: "t" is one glyph, not "i" and ":" around its bar.
const WILD_GLYPH: usize = 3;

/// Glyphs spelling columns a..b, cheapest first: a glyph covers the certain pixels in its
/// columns and only allowed ones, at least half of its own certain; each of its pixels that is
/// only allowed costs one (the map as white as the text fills gaps), a blank column (no certain
/// pixel) between or around glyphs costs one too.
/// The text and the first and last columns its glyphs cover.
fn wild_split(f: &Font, certain: &dyn Fn(i64, i64) -> bool, allowed: &dyn Fn(i64, i64) -> bool, a: i64, b: i64, top: i64, relaxed: bool) -> Option<(String, i64, i64)> {
    let n = (b - a) as usize;
    let seen = columns(a, b, top, f.band(), certain);
    let possible = columns(a, b, top, f.band(), allowed);
    type Best = Option<(usize, String, Option<(i64, i64)>)>;
    let mut best: Vec<Best> = vec![None; n + 1];
    best[0] = Some((0, String::new(), None));
    for i in 0..n {
        let Some((cost, text, span)) = best[i].clone() else { continue };
        let x = a + i as i64;
        let mut offer = |j: usize, c: usize, t: String, sp: Option<(i64, i64)>| {
            if best[j].as_ref().is_none_or(|(bc, _, _)| c < *bc) {
                best[j] = Some((c, t, sp));
            }
        };
        if seen[i] == 0 {
            offer(i + 1, cost + 1, text.clone(), span);
        }
        for glyph in glyph_masks() {
            let ch = glyph.text;
            let gw = glyph.ink.len();
            if i + gw > n {
                continue;
            }
            let actual = &seen[i..i + gw];
            if relaxed {
                let err = glyph.cost(actual);
                if err <= 3 && glyph.casts >= 6 && err * 4 <= glyph.casts {
                    let sp = Some((span.map_or(x, |s| s.0), x + gw as i64));
                    offer(i + gw, cost + err * 6 + WILD_GLYPH, format!("{text}{ch}"), sp);
                }
            }
            let (mut sure, mut maybe, mut ok) = (0usize, 0usize, true);
            for ((&on, &confirmed), &allowed) in glyph.ink.iter().zip(actual).zip(&possible[i..]) {
                let missing = on & !confirmed;
                if confirmed & !on != 0 || missing & !allowed != 0 {
                    ok = false;
                    break;
                }
                sure += confirmed.count_ones() as usize;
                maybe += missing.count_ones() as usize;
            }
            if ok && sure >= maybe {
                let sp = Some((span.map_or(x, |s| s.0), x + gw as i64));
                offer(i + gw, cost + maybe + WILD_GLYPH, format!("{text}{ch}"), sp);
            }
        }
    }
    best[n].take().and_then(|(_, t, sp)| sp.map(|(s, e)| (t, s, e)))
}

/// Enough of a partly hidden line read to tell it apart from others.
fn partial_ok(text: &str) -> bool {
    text.chars().filter(|c| *c != '?' && *c != ' ').count() >= 8
}

/// A line that read only in part: "?" where glyphs did not read.
fn is_partial(text: &str) -> bool {
    text != "?" && text.contains('?')
}

/// Whether `full` could be the partly read `part`: its pieces in order, the first at the
/// start and the last at the end.
fn fits_partial(part: &str, full: &str) -> bool {
    let pieces: Vec<&str> = part.split('?').map(str::trim).collect();
    let (first, last) = (pieces[0], pieces[pieces.len() - 1]);
    if !full.starts_with(first) || !full.ends_with(last) || full.len() < first.len() + last.len() {
        return false;
    }
    let mut rest = &full[first.len()..full.len() - last.len()];
    for piece in &pieces[1..pieces.len() - 1] {
        match rest.find(piece) {
            Some(at) => rest = &rest[at + piece.len()..],
            None => return false,
        }
    }
    true
}

/// Two reads of what may be the same line: equal, either unread ("?"), one read in part, or
/// both in part with different glyphs missing ("Milk Ju? x1 earned. (Etc)", "Milk Ju?x1 earned.
/// ?Etc?") and otherwise nearly the same.
fn same_line(a: &str, b: &str) -> bool {
    a == "?" || b == "?" || a == b || (is_partial(a) && fits_partial(a, b)) || (is_partial(b) && fits_partial(b, a))
        || (is_partial(a) && is_partial(b) && a.len().min(b.len()) >= 12 && distance(&a.replace(['?', ' '], ""), &b.replace(['?', ' '], "")) <= 4)
}

// Counts of frames; the page reads 10 a second.
/// Frames with an empty message box after which the next lines are all new (the old ones
/// faded): a message repeated after that is a new one, not the old one still showing.
const CLEAR_AFTER: u32 = 20;
/// Frames a new line may stay partly hidden before the page asks to move the mouse.
const BLOCKED_AFTER: u32 = 30;
/// A line not seen before above the known ones (hidden by the pointer until now) is new unless
/// the same text was counted this many frames ago or less (it was counted, then hidden).
const RECENT: u64 = 150;
/// Frames a pickup line with an unread glyph only in its name waits before it counts as it is.
const PARTIAL_WAIT: u32 = 10;

/// A pickup line read whole but for glyphs of the name: quantity, "earned." and the tab are clear,
/// and enough of the name to look it up.
fn partial_item(text: &str) -> bool {
    matches!(parse(text), Some(Event::Item { ref name, .. }) if name.chars().filter(|c| c.is_alphanumeric()).count() >= 4)
}

/// Mean brightness of a line's text at which it counts as just drawn (new lines are about 255
/// and fade to about 220 within half a second).
const FRESH: f32 = 242.0;

/// Frames within which a line a digit off one counted is taken as that line misread.
const NEAR_RECENT: u64 = 20;

/// A faded old line read again with one character different from how it read on the last
/// frame ("+630" as "+633"): the same line, not a new one from behind the pointer. Only against
/// the last frame: two real pickups in a row often differ by one digit (+124, +125).
fn near_reread(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.chars().zip(b.chars()).filter(|(x, y)| x != y).count() <= 1
}

/// Whether a line on screen was counted.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Seen {
    Counted,
    /// Appeared at the bottom: counts once it reads whole.
    New,
    /// Showed up above the known lines (from behind the pointer) or the box read wrong: counts
    /// once it reads whole, unless that text was counted lately.
    Unsure,
}

/// Messages seen since the last frame. A new message appears at the bottom and pushes the
/// others up: this frame's lines are matched in order to the last frame's (`align`), and the
/// ones below the lowest match are new. Each line on screen remembers whether it was counted:
/// one that did not read whole when it appeared (the pointer over it, a glyph that did not
/// read) is counted on the first frame it reads whole.
#[derive(Default)]
pub struct NoticeTracker {
    last: Vec<(String, Seen)>,
    started: bool,
    empty: u32,
    hidden: u32,
    frame: u64,
    /// Texts counted and on which frame.
    recent: Vec<(String, u64)>,
    /// Frames each line of `last` has been on screen.
    ages: Vec<u32>,
}

impl NoticeTracker {
    pub fn push(&mut self, lines: &[Notice]) -> Vec<String> {
        let now: Vec<String> = lines.iter().map(|n| n.text.clone()).collect();
        self.frame += 1;
        let frame = self.frame;
        self.recent.retain(|(_, at)| frame - at <= RECENT);
        if now.is_empty() {
            self.empty += 1;
            if self.empty >= CLEAR_AFTER {
                self.started = true;
                self.last.clear();
                self.hidden = 0;
            }
            return Vec::new();
        }
        self.empty = 0;
        if !self.started {
            // The first frame: what is on screen came before the run started.
            self.started = true;
            self.recent = now.iter().filter(|t| *t != "?").map(|t| (t.clone(), frame)).collect();
            self.ages = vec![1; now.len()];
            self.last = now.into_iter().map(|t| (t, Seen::Counted)).collect();
            return Vec::new();
        }
        let texts: Vec<String> = self.last.iter().map(|(t, _)| t.clone()).collect();
        let matched = align(&texts, &now);
        // Below the lowest line matched to the last frame: new messages. A line with no match
        // further up (hidden by the pointer until now, or a misread) is new unless the same text
        // was counted lately; so is every line when nothing matched (the box read wrong).
        let lowest = matched.iter().position(Option::is_some).unwrap_or(if texts.is_empty() { now.len() } else { 0 });
        let mut next: Vec<(String, Seen)> = now
            .into_iter()
            .enumerate()
            .map(|(i, t)| {
                let seen = match matched[i] {
                    Some(j) => self.last[j].1,
                    None if i < lowest => Seen::New,
                    None => Seen::Unsure,
                };
                // Read in part again: keep the reading of this line that spells a pickup.
                let t = match matched[i] {
                    Some(j) if is_partial(&t) && !partial_item(&t) && partial_item(&self.last[j].0) => self.last[j].0.clone(),
                    _ => t,
                };
                (t, seen)
            })
            .collect();
        let before: Vec<String> = self.last.iter().map(|(t, _)| t.clone()).collect();
        let ages: Vec<u32> = matched.iter().map(|m| m.map_or(1, |j| self.ages.get(j).copied().unwrap_or(0) + 1)).collect();
        let mut out = Vec::new();
        // Compare against earlier frames only. Two identical lines that
        // arrive together represent two pickups, even above a newer line.
        let previous = self.recent.len();
        // Oldest first.
        for (i, (text, seen)) in next.iter_mut().enumerate().rev() {
            // A pickup whose name will not read whole (a glyph that never reads over this map) is
            // counted with the gaps once it has stayed a second; the site matches the name.
            let waited = is_partial(text) && ages[i] >= PARTIAL_WAIT && partial_item(text);
            if *seen == Seen::Counted || text == "?" || (is_partial(text) && !waited) {
                continue;
            }
            // Above a line matched to the last frame: an old line of the same box.
            let old = matched[..i].iter().any(Option::is_some);
            let counted = self.recent[..previous].iter().any(|(r, _)| r == text);
            // A faded line a digit off one counted in the last seconds is that line misread; a
            // fresh one only just after (two pickups in a row often differ by a digit).
            let fresh = lines.get(i).is_some_and(|n| n.fresh);
            let reread = self.recent[..previous].iter().any(|(r, at)| (frame - at <= NEAR_RECENT || !fresh) && near_reread(r, text))
                || (old && before.iter().any(|r| near_reread(r, text)));
            // A newer line below it: not the latest message. If it reads as one counted lately
            // (exactly, or a digit off just now), it is that line back after a frame it did not
            // read, or misread as it fades; the latest message always shows at the bottom first.
            let seen_before = if *seen == Seen::New { i > 0 && (counted || reread) } else { counted || reread };
            if !seen_before {
                out.push(text.clone());
                self.recent.push((text.clone(), frame));
            }
            *seen = Seen::Counted;
        }
        let waiting = next.iter().any(|(t, c)| *c != Seen::Counted && is_partial(t));
        self.hidden = if waiting { self.hidden + 1 } else { 0 };
        self.ages = ages;
        self.last = next;
        out
    }

    /// A new message has stayed partly hidden for a while: likely the mouse pointer over it.
    pub fn blocked(&self) -> bool {
        self.hidden >= BLOCKED_AFTER
    }
}

/// Which line of `last` each line of `now` is (both newest first): the order kept, as many
/// read lines matched as can be; an unread line ("?") matches too but counts less.
fn align(last: &[String], now: &[String]) -> Vec<Option<usize>> {
    let (n, m) = (now.len(), last.len());
    let weight = |i: usize, j: usize| -> u32 {
        let (a, b) = (&now[i], &last[j]);
        if a == "?" || b == "?" {
            1
        } else if same_line(a, b) {
            3
        } else {
            0
        }
    };
    // best[i][j]: the most weight matching now[i..] with last[j..].
    let mut best = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            let w = weight(i, j);
            let take = if w > 0 { w + best[i + 1][j + 1] } else { 0 };
            best[i][j] = take.max(best[i + 1][j]).max(best[i][j + 1]);
        }
    }
    // On a tie the lower line is the new one (two pickups of the same amount: the new one
    // shows at the bottom, the old one moves up).
    let mut out = vec![None; n];
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        let w = weight(i, j);
        if best[i][j] == best[i + 1][j] {
            i += 1;
        } else if w > 0 && best[i][j] == w + best[i + 1][j + 1] {
            out[i] = Some(j);
            i += 1;
            j += 1;
        } else {
            j += 1;
        }
    }
    out
}

/// How many of `now`'s bottom lines are new against `last` (both newest first). A line that
/// did not read ("?") matches anything; one read in part matches what it could be.
pub fn new_lines(last: &[String], now: &[String]) -> usize {
    if last.is_empty() {
        return 0;
    }
    let same = |a: &String, b: &String| same_line(a, b);
    (0..now.len())
        .find(|&k| {
            let rest = &now[k..];
            let n = rest.len().min(last.len());
            rest[..n].iter().zip(&last[..n]).all(|(a, b)| same(a, b))
        })
        .unwrap_or(now.len())
}

// In the game coordinate system the six baselines are fixed relative to EXP.
// Only follow the bright part of each line's life. A fading message becoming
// legible again must never be interpreted as the tray scrolling.
#[derive(Default)]
pub struct Tray {
    lines: Vec<TrayLine>,
    learned: Vec<String>,
    previous: Option<f64>,
    locked: bool,
    empty_since: Option<f64>,
    blocked_until: Option<f64>,
    last_contrast: u8,
    geometry: Option<(usize, usize, bool)>,
}

struct TrayLine {
    scaled_brightness: u8,
    first: String,
    votes: Vec<String>,
    counted: bool,
}

// In a full-window share use independent axis ratios. The rounded status
// scale alone can drift several screen pixels by the right edge.
fn scaled_rows(
    frame: &Rgba, label: Label, strong: &mut [bool; 6], clipped: &mut bool, contrast: &mut [u8; 6],
) -> Option<Vec<String>> {
    // Native 1366x768 HUD geometry. Only normalize a full canvas whose
    // detected EXP label agrees. Window borders/cropping use the general reader.
    const EXP_X: f64 = 722.0;
    const EXP_Y: f64 = 736.0;
    let sx = frame.width as f64 / 1366.0;
    let sy = frame.height as f64 / 768.0;
    if sx < 1.2
        || (sx - label.scale).abs() > 0.012
        || (sy - label.scale).abs() > 0.012
        || (label.x as f64 - EXP_X * sx).abs() > 1.5
        || (label.y as f64 - EXP_Y * sy).abs() > 1.5
    {
        return None;
    }
    let mut out = vec![];
    for base in (0..6).map(|i| 140 - 14 * i) {
        let mut pixels = [[0u8; 278]; 13];
        for (j, row) in pixels.iter_mut().enumerate() {
            let y = ((EXP_Y + DY0 + 0.5 + (base - 9) as f64 + j as f64) * sy) as usize;
            for (i, val) in row.iter_mut().enumerate() {
                let x = ((EXP_X + DX0 + 0.5 + i as f64) * sx) as usize;
                let (r, g, _) = frame.rgb(x, y);
                *val = r.min(g);
            }
        }
        // Use the stroke population rather than a single peak (cursor or scenery).
        let mut levels = [[0u8; 176]; 13];
        for (level, row) in levels.iter_mut().zip(&pixels) {
            level.copy_from_slice(&row[99..275]);
        }
        let brightness = *levels.as_flattened_mut().select_nth_unstable(13 * 176 - 100).1;
        if brightness < 160 {
            break;
        }
        let ink = |x: i64, y: i64| {
            pixels
                .get((y - base + 9) as usize)
                .and_then(|r| r.get(x as usize))
                .is_some_and(|&v| v >= brightness / 2)
        };
        let col = |x| (base - 9..=base + 3).any(|y| ink(x, y));
        if !(LINE_END - 1..=LINE_END).any(col) {
            *clipped |= (90..240)
                .filter(|&x| (base - 9..base + 3).any(|y| ink(x, y) && !ink(x + 1, y + 1)))
                .count()
                > 65;
            break;
        }
        let mut left = LINE_END;
        for x in (0..=LINE_END).rev() {
            if left - x > 10 {
                break;
            }
            if col(x) {
                left = x;
            }
        }
        if left > LINE_END - 60 {
            break;
        }
        let read = |threshold: u8| {
            let ink = |x: i64, y: i64| {
                pixels
                    .get((y - base + 9) as usize)
                    .and_then(|r| r.get(x as usize))
                    .is_some_and(|&v| v >= threshold)
            };
            fuzzy_line(font(), &ink, left, LINE_END + 1, base)
                .map(|v| tidy(&v))
                .unwrap_or_default()
        };
        contrast[out.len()] = brightness;
        let text = read(brightness / 2);
        // A burst can evict a row between samples. Require a stable decode
        // across two binarizations before accepting it on its first frame.
        strong[out.len()] = parse(&text).is_some()
            && (read(brightness / 2 + brightness / 12) == text || read(brightness / 2 - brightness / 12) == text);
        out.push(text);
    }
    Some(out)
}

// All digits advance seven columns, including the side bearing of "1".
// Build the possible suffixes once instead of laying out five strings
// twice per pickup per frame.
struct PickupSuffixes {
    by_length: [Vec<(&'static str, Shape)>; 4],
    digits: [&'static GlyphMask; 10],
    left: i64,
    right: i64,
    anchor: i64,
}

fn pickup_suffixes() -> &'static PickupSuffixes {
    static SUFFIXES: OnceLock<PickupSuffixes> = OnceLock::new();
    SUFFIXES.get_or_init(|| {
        let masks = glyph_masks();
        let mut left = LINE_END;
        let mut right = 0;
        let mut anchor = 0;
        let by_length = std::array::from_fn(|i| {
            let qty = "0".repeat(i + 1);
            TABS.iter().map(|&tab| {
                let text = format!("x{qty} earned. ({tab})");
                let shape: Shape = layout(font(), &text, LINE_END).expect("known pickup suffix")
                    .into_iter().take(i + 5).map(|(k, x)| (&masks[k], x)).collect();
                let (last, x) = shape[i + 4]; // r in earned
                left = left.min(shape[0].1 - 2);
                right = right.max(x + last.ink.len() as i64 + 1);
                anchor = anchor.max(shape[i + 3].1); // a in earned
                (tab, shape)
            }).collect()
        });
        let digits = std::array::from_fn(|i| {
            let text = i.to_string();
            masks.iter().find(|m| m.text == text).expect("known digit")
        });
        PickupSuffixes { by_length, digits, left, right, anchor }
    })
}

// A window covering the right edge hides the tab. The game right-aligns
// the fixed suffix, so the location of "x<n> ear" constrains the possible
// tabs. Require the actual shadow of each digit. Never complete a number.
fn clipped_item(text: &str, sure: &dyn Fn(i64, i64) -> bool, base: i64) -> Option<String> {
    let (head, tail) = text.rsplit_once(" x")?;
    let (qty, verb) = tail.split_once(' ')?;
    if head.contains('?') || head.chars().filter(|c| c.is_alphanumeric()).count() < 3
        || !(1..=4).contains(&qty.len()) || !qty.bytes().all(|b| b.is_ascii_digit())
        || qty.starts_with('0') || !(verb.starts_with("earn") || verb.starts_with("eam"))
    {
        return None;
    }
    let f = font();
    let suffixes = pickup_suffixes();
    let pixels = columns(suffixes.left, suffixes.right, base - f.above as i64, f.band(), sure);
    let mut fits = suffixes.by_length[qty.len() - 1].iter().filter(|(_, shape)| {
        let matches = |i: usize, shift: i64| {
            let (mut mask, x) = shape[i];
            if (1..=qty.len()).contains(&i) {
                mask = suffixes.digits[(qty.as_bytes()[i - 1] - b'0') as usize];
            }
            let pos = (x + shift - suffixes.left) as usize;
            pixels.get(pos..pos + mask.ink.len()).is_some_and(|p| mask.cost(p) == 0)
        };
        // The font's word spacing may vary by one column.
        (-1..=1).any(|dx| {
            (1..shape.len()).all(|i| matches(i, dx)) && (-1..=1).any(|d| matches(0, dx + d))
        })
    });
    let (tab, _) = fits.next()?;
    let tab = if fits.next().is_some() { "Unknown" } else { tab };
    Some(format!("{head} x{qty} earned. ({tab})"))
}

// (text for alignment, confirmed by both masks, looks like a game message)
fn clipped_row(lum: &dyn Fn(i64, i64) -> i64, base: i64, level: i64) -> (String, bool, bool) {
    let f = font();
    // Require the contrast of a row's own ink and shadow. A second
    // segmentation with a wider contrast range confirms a pickup
    // even if a burst scrolls it out before the next frame.
    let read = |delta: i64| {
        let clean = |x: i64, y: i64| (lum(x, y) - lum(x + 1, y + 1) - level).abs() <= delta;
        let allowed = |x, y| lum(x, y) >= level - delta;
        let mut left = pickup_suffixes().anchor;
        for x in (0..=left).rev() {
            if left - x > 10 { break; }
            if (base - 9..=base + 3).any(|y| clean(x, y)) { left = x; }
        }
        let raw = wild_line(f, &clean, &allowed, left - 1, LINE_END + 1, base, true)
            .map(|(text, _)| fix_il(&text)).unwrap_or_default();
        let item = clipped_item(&raw, &clean, base);
        (raw, item)
    };
    let (raw, mut item) = read(6);
    let message_like = |s: &str| ["You ", "EXP", "mesos", " x", "earned"].iter().any(|part| s.contains(part));
    let mut message = message_like(&raw);
    let mut strong = false;
    if item.is_some() || !message || raw.contains(" x") {
        let (plain, other) = read(32);
        let same_label = |a: &str, b: &str| {
            a.split_once(" earn").zip(b.split_once(" earn")).is_some_and(|((left, _), (right, _))| {
                left == right || (is_partial(left) && partial_ok(left) && fits_partial(left, right))
            })
        };
        strong = (item.is_some() && item == other)
            || same_label(&raw, &plain) || same_label(&plain, &raw);
        item = item.or(other);
        message |= message_like(&plain);
    }
    let key = if raw.contains("You rec") || raw.contains("received") {
        "EXP"
    } else if raw.contains("You hav") || raw.contains("gained") {
        "mesos"
    } else {
        ""
    };
    (item.unwrap_or_else(|| key.to_string()), strong, message)
}

fn bright_rows(frame: &Rgba, label: Label, clipped: &mut bool, contrast: &mut [u8; 6], strong: &mut [bool; 6]) -> Vec<String> {
    let f = font();
    let mut out = Vec::new();
    let lum = |x: i64, y: i64| {
        let x = (label.x as i64 + DX0 as i64 + x) as usize;
        let y = (label.y as i64 + DY0 as i64 + y) as usize;
        if x >= frame.width || y >= frame.height {
            return 0;
        }
        let (r, g, b) = frame.rgb(x, y);
        if b < 80 && r.min(g) > 180 {
            r.min(g) as i64
        } else {
            (r as i64 + g as i64 + b as i64) / 3
        }
    };
    for base in (0..6).map(|i| 140 - 14 * i) {
        let sure = |x: i64, y: i64| {
            let v = lum(x, y);
            let shadow = lum(x + 1, y + 1);
            v - shadow > 182
        };
        let mut strengths = [0u8; 13 * 186];
        let mut strokes = 0;
        for y in base - 9..=base + 3 {
            for x in 90..276 {
                let diff = lum(x, y) - lum(x + 1, y + 1);
                if diff > 182 {
                    strengths[strokes] = diff as u8;
                    strokes += 1;
                }
            }
        }
        // A cropped number can still fit a shorter number. Require actual
        // shadow strokes from the final parenthesis at the fixed right edge.
        let end_strokes = (base - 9..=base + 3)
            .filter(|&y| (LINE_END - 3..=LINE_END).any(|x| sure(x, y)))
            .count();
        // The edge of a floating window can cut through the top half of
        // a row while leaving several lower strokes of the parenthesis.
        let upper_arc = (base - 8..=base - 5).any(|y| (LINE_END - 2..=LINE_END).any(|x| sure(x, y)));
        if (!upper_arc || end_strokes < 4) && strokes >= 90 {
            let level = *strengths[..strokes].select_nth_unstable(strokes - 90).1;
            if level < 220 {
                out.push(String::new());
                break;
            }
            let (text, confirmed, message) = clipped_row(&lum, base, level as i64);
            if !message && out.is_empty() {
                out.push(String::new());
                break;
            }
            *clipped |= out.is_empty();
            contrast[out.len()] = level;
            strong[out.len()] = confirmed;
            out.push(text);
            continue;
        }
        if strokes < 145 {
            break;
        }
        contrast[out.len()] = *strengths[..strokes].select_nth_unstable(strokes - 100).1;
        let allowed = |x: i64, y: i64| lum(x, y) > 213;
        // Reject edges from the map itself by using the row's own opacity.
        let clean = |x: i64, y: i64| lum(x, y) - lum(x + 1, y + 1) >= (contrast[out.len()] as i64 - 12).max(183);
        let mut left = LINE_END;
        for x in (0..=LINE_END).rev() {
            if left - x > 10 {
                break;
            }
            if (base - 9..=base + 3).any(|y| clean(x, y)) {
                left = x;
            }
        }
        let text = known_line(f, &sure, base).or_else(|| {
            let read = |mask: &dyn Fn(i64, i64) -> bool| {
                wild_line(f, mask, &allowed, left - 1, LINE_END + 1, base, true).map(|v| snap_item(&fix_il(&v.0)))
            };
            let raw = read(&sure);
            if raw.as_ref().is_some_and(|s| parse(s).is_some() && !s.contains('?')) {
                raw
            } else {
                read(&clean).or(raw)
            }
        });
        out.push(text.unwrap_or_default());
    }
    out
}

fn overlap(a: &str, b: &str) -> i32 {
    if a == b && !a.is_empty() {
        return if a == "EXP" || a == "mesos" { 2 } else { 5 };
    }
    if a.is_empty() || b.is_empty() {
        return 1;
    }
    if a == "EXP" || a == "mesos" || b == "EXP" || b == "mesos" {
        // A disappearing overlay changes the visible prefix into a
        // complete amount. This is still the same row, with weaker evidence.
        let compatible = |prefix, line: &str| match prefix {
            "EXP" => line.starts_with("You received EXP"),
            "mesos" => line.starts_with("You have gained mesos"),
            _ => false,
        };
        return if compatible(a, b) || compatible(b, a) { 2 } else { -3 };
    }
    match (parse(a), parse(b)) {
        (Some(Event::Item { name: x, quantity: n, .. }), Some(Event::Item { name: y, quantity: m, .. })) => {
            if x == y && n == m {
                5
            } else if n == m && x.len().min(y.len()) >= 6 && distance(&x, &y) <= 2 {
                2
            } else {
                -2
            }
        }
        (None, _) | (_, None) => 1,
        _ => -4,
    }
}

fn best_shift(
    lines: &[TrayLine],
    rows: &[String],
    shifts: std::ops::RangeInclusive<usize>,
    previous: u8,
    contrast: &[u8],
) -> usize {
    // Prefer the longer scroll on a tie: [A] -> [A, A] is one new event.
    shifts
        .max_by_key(|&n| {
            let matches = lines.iter().zip(&rows[n..])
                .enumerate()
                .map(|(i, (line, text))| {
                    // A scaled row can only fade. The same text brightening
                    // beyond compression noise is evidence of a new arrival.
                    let prior = line.scaled_brightness;
                    if prior != 0 && line.first == *text && !text.is_empty()
                        && contrast[n + i] > prior.saturating_add(prior / 8)
                    {
                        return -4;
                    }
                    overlap(&line.first, text)
                })
                .sum::<i32>();
            // A blank under a cover could align with either of two equal
            // rewards. Prefer the one with the same fade as the last row.
            let fade = if previous != 0 && lines.first().is_some_and(|l| l.first.is_empty()) {
                contrast.get(n).filter(|&&v| v > 0).map_or(0, |&v| 255 - v.abs_diff(previous))
            } else {
                0
            };
            (matches, fade)
        })
        .unwrap_or(0)
}

impl Tray {
    pub fn blocked(&self, now: f64) -> bool {
        self.blocked_until.is_some_and(|until| now <= until)
    }

    pub fn push(&mut self, frame: &Rgba, label: Label, now: f64) -> Option<Vec<String>> {
        let geometry = (frame.width, frame.height, label.scale == 1.0);
        if self.geometry != Some(geometry) || self.previous.is_some_and(|t| now < t) {
            *self = Self {
                geometry: Some(geometry),
                ..Self::default()
            };
        }
        let mut contrast = [0; 6];
        let mut strong = [false; 6];
        let mut clipped = false;
        let rows = if label.scale == 1.0 {
            bright_rows(frame, label, &mut clipped, &mut contrast, &mut strong)
        } else if let Some(rows) = scaled_rows(frame, label, &mut strong, &mut clipped, &mut contrast) {
            rows
        } else {
            *self = Self::default();
            return None;
        };
        if clipped {
            self.blocked_until = Some(now + 3000.0);
            self.locked = true;
        }
        let elapsed = self.previous.map_or(0., |prev| now - prev);
        let initial = self.previous.replace(now).is_none_or(|t| now - t > 2000.0 || t > now);
        if initial {
            self.lines.clear();
            self.locked = clipped;
        }
        if rows.is_empty() {
            if label.scale > 1.0 || now - *self.empty_since.get_or_insert(now) > 180.0 {
                self.lines.clear();
            }
            return self.locked.then(Vec::new);
        }
        self.empty_since = None;
        self.locked |= rows.iter().any(|text| parse(text).is_some() || text.is_empty());
        // Messages enter from below. Align the entire tray, preserving
        // multiplicity even when two identical amounts arrive together.
        // Native strokes and their shadows fade together over six seconds.
        // A faded row that changes spelling cannot have arrived since the last sample.
        let mut lower = 0;
        let mut upper = rows.len();
        if label.scale == 1.0 {
            let floor = if clipped {
                (255.0 - (elapsed + 100.0) * 255.0 / 3000.0).floor()
            } else {
                255.0 - (elapsed + 200.0) * 255.0 / 6000.0
            };
            upper = contrast[..rows.len()]
                .iter()
                .take_while(|&&c| c as f64 >= floor)
                .count();
            // Lifting a cover can expose old upper rows without any new
            // message. A faded bottom row cannot have just arrived.
            if !self.blocked(now) || self.lines.is_empty() {
                upper = upper.max(rows.len().saturating_sub(self.lines.len()));
            }
            if contrast[0] > self.last_contrast.saturating_add(8) && upper > 0 {
                lower = if clipped {
                    contrast[..upper].iter().take_while(|&&level| level > self.last_contrast.saturating_add(8)).count()
                } else { 1 };
            }
        }
        let shift = best_shift(&self.lines, &rows, lower..=upper, self.last_contrast, &contrast[..rows.len()]);
        self.last_contrast = contrast[0];
        let mut old = std::mem::take(&mut self.lines).into_iter();
        let mut events = Vec::new();
        for (i, text) in rows.into_iter().enumerate() {
            let mut line = if i >= shift { old.next() } else { None }.unwrap_or_else(|| TrayLine {
                scaled_brightness: 0,
                first: text.clone(),
                votes: vec![],
                counted: initial || i >= shift,
            });
            if label.scale != 1.0 {
                line.scaled_brightness = contrast[i];
            }
            // The first view may have been behind the pointer or a window.
            // Align subsequent frames against the confirmed spelling.
            if parse(&line.first).is_none() && !text.contains('?') && parse(&text).is_some() {
                line.first.clone_from(&text);
            }
            if !line.counted {
                let mut candidate = text;
                if partial_item(&candidate) && candidate.contains('?') {
                    let mut matches = self.learned.iter().filter(|known| fits_partial(&candidate, known));
                    if let (Some(full), None) = (matches.next(), matches.next()) {
                        candidate = full.clone();
                    }
                }
                if !candidate.contains('?') && parse(&candidate).is_some() {
                    if line.votes.contains(&candidate) || strong[i] {
                        if partial_item(&candidate)
                            && !self.learned.contains(&candidate)
                            && self.learned.len() < 256
                        {
                            self.learned.push(candidate.clone());
                        }
                        line.first.clone_from(&candidate);
                        events.push(candidate);
                        line.counted = true;
                    } else if line.votes.len() < 10 {
                        line.votes.push(candidate);
                    }
                }
            }
            self.lines.push(line);
        }
        events.reverse();
        self.locked.then_some(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faded_glyphs_accumulate_errors_across_the_whole_word() {
        // With one missing shadow pixel in N, resetting the cost at each
        // relaxed match lets "rl" beat the single damaged letter.
        let shadow = |ch| glyph_masks().iter().find(|g| g.text == ch).unwrap().shadow.as_slice();
        let mut cols = [shadow("0"), shadow("N")].concat();
        let damaged = &mut cols[shadow("0").len() + 4];
        assert_ne!(*damaged, 0);
        *damaged &= *damaged - 1;
        let pixel = |x: i64, y: i64| cols[x as usize] & (1 << y) != 0;
        let end = cols.len() as i64;
        let found = wild_split(font(), &pixel, &pixel, 0, end, 0, true).unwrap();
        assert_eq!(found.0, "0N");
    }

    #[test]
    fn masked_glyph_errors_match_the_pixel_definition() {
        for (g, (_, rows)) in glyph_masks().iter().zip(&font().glyphs) {
            for seed in 0..16 {
                let width = rows[0].len();
                let seen = |x: i64, y: i64| (x * 31 + y * 73 + seed * 29) % 11 < 5;
                let actual = columns(0, width as i64, 0, rows.len(), &seen);
                let ink = |x, y| rows.get(y).and_then(|r: &String| r.as_bytes().get(x)) == Some(&b'#');
                let mut expected = 0;
                for x in 0..width {
                    for y in 0..rows.len() {
                        let lit = seen(x as i64, y as i64);
                        if (lit && !ink(x, y)) || (!lit && ink(x, y) && !ink(x + 1, y + 1)) {
                            expected += 1;
                        }
                    }
                }
                assert_eq!(g.cost(&actual), expected, "{}", g.text);
            }
        }
    }

    #[test]
    fn phase_search_matches_scalar_sampling_including_ties_and_clipping() {
        for s in [0.75, 1.25, 1.875, 2.0, 2.8] {
            for contrast in [24, 256] {
                let screen = Gray::new(51, 37, (0..51*37).map(|i| ((i*7817 + i/9) % contrast) as f32).collect());
                let (w, h, ox, oy) = (27, 22, -1.25, 0.125);
                let got = sharpest_grid(&screen, w, h, s, ox, oy);
                let mut best = Vec::new();
                let mut least = usize::MAX;
                for dy in [-0.5, -0.25, 0., 0.25, 0.5] {
                    for dx in [-0.5, -0.25, 0., 0.25, 0.5] {
                        let mut values = Vec::new();
                        for y in 0..h {
                            for x in 0..w {
                                values.push(sample(&screen, ox+(x as f64+0.5)*s-0.5+dx, oy+(y as f64+0.5)*s-0.5+dy));
                            }
                        }
                        let blur = values.iter().filter(|&&v| v > 70. && v < 160.).count();
                        if blur < least {
                            least = blur;
                            best = values;
                        }
                    }
                }
                assert_eq!(got.d, best);
            }
        }
    }

    #[test]
    fn equal_amounts_are_distinct_rows() {
        let a = "You have gained mesos (+852)".to_string();
        let b = "You received EXP (+48)".to_string();
        let line = |text: &String| TrayLine {
            scaled_brightness: 0,
            first: text.clone(),
            counted: true,
            votes: vec![],
        };
        let rows = vec![a.clone(), a.clone(), b.clone()];
        assert_eq!(best_shift(&[line(&a)], &rows[..2], 0..=2, 0, &[]), 1);
        assert_eq!(best_shift(&[line(&b)], &rows, 0..=3, 0, &[]), 2);
        assert_eq!(best_shift(&[line(&a), line(&a), line(&b)], &rows, 0..=3, 0, &[]), 0);
        assert_eq!(best_shift(&[line(&a)], &[b], 0..=0, 0, &[]), 0);
    }

    #[test]
    fn scaled_repeats_refresh_in_place_or_above_a_different_pickup() {
        let line = |text: &str| TrayLine {
            scaled_brightness: 170,
            first: text.to_owned(),
            counted: true,
            votes: vec![],
        };
        let item = "Tree Branch x1 earned. (Etc)";
        let exp = "You received EXP (+48)";
        let party = "Bonus EXP for PARTY (+12)";
        let one = vec![item.to_owned()];
        // A little compression noise, or a move to a dimmer row, is not a new pickup.
        for level in [160, 170, 178] {
            assert_eq!(best_shift(&[line(item)], &one, 0..=1, 0, &[level]), 0);
        }
        assert_eq!(best_shift(&[line(item)], &one, 0..=1, 0, &[215]), 1);
        let old = [line(item), line(party), line(exp)];
        let rows = ["Milk Jug x1 earned. (Etc)".into(), party.into(), exp.into(), "Rib x1 earned. (Etc)".into()];
        assert_eq!(best_shift(&old, &rows, 0..=4, 0, &[220, 206, 205, 202]), 4);
    }

    #[test]
    fn repeated_rows_at_multiple_scale_factors() {
        let msg = "You have gained mesos (+852)";
        for scale in [1.0_f64, 1.25, 1.5, 2.0] {
            let w = (1366.0 * scale).round() as usize;
            let h = (768.0 * scale).round() as usize;
            let mut frame = super::super::RgbaBuf::filled(w, h, [0; 3]);
            let label = Label {
                x: (722.0 * scale).round() as usize,
                y: (736.0 * scale).round() as usize,
                scale,
                score: 1.0,
            };
            let mut tray = Tray::default();
            tray.push(&frame.view(), label, 0.);
            for base in [140, 126] {
                for (glyph, x) in layout(font(), msg, LINE_END).unwrap() {
                    for (j,row) in font().glyphs[glyph].1.iter().enumerate() {
                        for (i,c) in row.bytes().enumerate() {
                            if c == b'#' {
                                let u = 1084 + x as usize + i;
                                let v = 474 + base - font().above + j;
                                for py in (v*h+384)/768..((v+1)*h+384)/768 {
                                    for px in (u*w+683)/1366..((u+1)*w+683)/1366 {
                                        let p = (py*w + px)*4;
                                        frame.data[p..p+3].fill(255);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let events: Vec<_> = (1..=5).flat_map(|i|
                tray.push(&frame.view(), label, i as f64 * 100.0).unwrap_or_default()
            ).collect();
            assert_eq!(events, [msg,msg], "scale {scale}");
        }
    }

    fn clipped_frame(lines: &[&str], end: i64) -> super::super::RgbaBuf {
        let mut frame = super::super::RgbaBuf::filled(1366, 768, [0; 3]);
        for (k, line) in lines.iter().enumerate() {
            for (glyph, x) in layout(font(), line, LINE_END).unwrap() {
                for (j, row) in font().glyphs[glyph].1.iter().enumerate() {
                    for (i, v) in row.bytes().enumerate() {
                        let u = x + i as i64;
                        if (0..end).contains(&u) && v == b'#' {
                            let y = 474 + 140 - 14 * k - font().above + j;
                            frame.set(1084 + u as usize, y, [255; 3]);
                        }
                    }
                }
            }
        }
        frame
    }

    #[test]
    fn pickup_suffix_cache_preserves_digit_bearings_for_all_tabs() {
        let cache = pickup_suffixes();
        for qty in ["1", "9", "12", "301", "4567", "1891"] {
            for (tab, shape) in &cache.by_length[qty.len() - 1] {
                let word = format!("x{qty} earned. ({tab})");
                let expected = layout(font(), &word, LINE_END).unwrap();
                for (i, &(mask, x)) in shape.iter().enumerate() {
                    let actual = if i > 0 && i <= qty.len() {
                        cache.digits[(qty.as_bytes()[i - 1] - b'0') as usize]
                    } else {
                        mask
                    };
                    assert_eq!((actual.text, x), (glyph_masks()[expected[i].0].text, expected[i].1));
                }
            }
        }
    }

    #[test]
    fn uncovered_rows_align_by_fade_when_old_amounts_are_equal() {
        let exp = "You received EXP (+100)".to_string();
        let old = [TrayLine { scaled_brightness: 0, first: String::new(), counted: false, votes: vec![] },
                   TrayLine { scaled_brightness: 0, first: exp.clone(), counted: true, votes: vec![] }];
        let rows = ["Tree Branch x1 earned. (Etc)".into(), "You have gained mesos (+150)".into(), exp.clone(), exp];
        assert_eq!(best_shift(&old, &rows, 0..=2, 247, &[246, 243, 197, 196]), 1);
    }

    #[test]
    fn flickering_cover_does_not_replay_a_visible_reward() {
        let label = Label { x: 722, y: 736, scale: 1., score: 1. };
        let msgs = ["You received EXP (+123)", "You have gained mesos (+97)", "Blue Potion x3 earned. (Use)"];
        let full = clipped_frame(&msgs, LINE_END + 1);
        let partial = clipped_frame(&msgs, 233);
        let blank = clipped_frame(&[], LINE_END + 1);
        for period in [1, 5] {
            let mut tray = Tray::default();
            tray.push(&blank.view(), label, 0.);
            let mut events = Vec::new();
            for i in 0..30 {
                let frame = if i / period % 2 == 0 { &full } else { &partial };
                events.extend(tray.push(&frame.view(), label, (i + 1) as f64 * 100.).unwrap_or_default());
            }
            events.sort();
            let mut expected = msgs;
            expected.sort();
            assert_eq!(events, expected, "toggle every {period} frames");
        }
    }

    #[test]
    fn a_hidden_tab_does_not_hide_the_quantity_or_create_another_pickup_on_reveal() {
        let label = Label { x: 722, y: 736, scale: 1., score: 1. };
        for item in ["Mushroom Spore x1 earned. (Etc)", "Blue Potion x12 earned. (Use)"] {
            let mut tray = Tray::default();
            let blank = clipped_frame(&[], LINE_END + 1);
            tray.push(&blank.view(), label, 0.);
            let mut events = Vec::new();
            for (i, end) in [242, 242, 275, 275, 242, 242].into_iter().enumerate() {
                let frame = clipped_frame(&[item, item], end);
                events.extend(tray.push(&frame.view(), label, (i + 1) as f64 * 100.).unwrap_or_default());
                if i == 1 {
                    assert!(tray.blocked(200.));
                    assert_eq!(events, [item, item]);
                }
            }
            assert_eq!(events, [item, item]);
        }
    }

    #[test]
    fn never_infer_a_quantity_from_a_clipped_digit_or_credit_a_preexisting_item() {
        let label = Label { x: 722, y: 736, scale: 1., score: 1. };
        let item = "Bronze Ore x123 earned. (Etc)";
        for cut in [185, 192, 197, 200, 205, 209, 216] {
            let mut tray = Tray::default();
            tray.push(&clipped_frame(&[], 275).view(), label, 0.);
            let frame = clipped_frame(&[item], cut);
            for i in 1..=3 {
                assert!(tray.push(&frame.view(), label, i as f64 * 100.).unwrap_or_default().is_empty());
            }
        }
        let mut tray = Tray::default();
        let frame = clipped_frame(&[item], 242);
        for i in 0..3 {
            assert!(tray.push(&frame.view(), label, i as f64 * 100.).unwrap_or_default().is_empty());
        }
    }

    #[test]
    fn clipped_tail_is_not_a_smaller_amount() {
        let mut frame = super::super::RgbaBuf::filled(1366, 768, [0; 3]);
        let label = Label {
            x: 722,
            y: 736,
            scale: 1.0,
            score: 1.0,
        };
        let mut tray = Tray::default();
        for (glyph, x) in layout(font(), "You have gained mesos (+9876)", LINE_END).unwrap() {
            for (j, row) in font().glyphs[glyph].1.iter().enumerate() {
                for (i, c) in row.bytes().enumerate() {
                    let u = x as usize + i;
                    if u < 249 && c == b'#' {
                        let p = ((474 + 140 - font().above + j) * 1366 + 1084 + u) * 4;
                        frame.data[p..p + 3].fill(255);
                    }
                }
            }
        }
        for i in 0..4 {
            assert_eq!(tray.push(&frame.view(), label, i as f64 * 100.0), Some(vec![]));
        }
        assert!(tray.blocked(300.));
        assert!(!tray.blocked(4000.));
    }

    #[test]
    fn messages() {
        assert_eq!(parse("You have gained mesos (+147)"), Some(Event::Mesos { amount: 147 }));
        assert_eq!(parse("You have gained mesos (+1,234)"), Some(Event::Mesos { amount: 1234 }));
        assert_eq!(
            parse("Pelvic Bone x1 earned. (Etc)"),
            Some(Event::Item { name: "Pelvic Bone".into(), quantity: 1, tab: "Etc".into() })
        );
        assert_eq!(parse("You received EXP (+74)"), Some(Event::Exp { amount: 74, party: false }));
        assert_eq!(parse("Bonus EXP for PARTY (+22)"), Some(Event::Exp { amount: 22, party: true }));
        assert_eq!(parse("Hello"), None);
    }

    #[test]
    fn tidy_fuzzy_reads() {
        assert_eq!(tidy("You have gained mesos (+1 1 3)"), "You have gained mesos (+113)");
        assert_eq!(tidy("1nou received EXP (+38)"), "You received EXP (+38)");
        assert_eq!(tidy("Bonus EXP for PARTY (+1 1 )"), "Bonus EXP for PARTY (+11)");
        assert_eq!(tidy("Pelvic Bone x1 earned. (Etc)"), "Pelvic Bone x1 earned. (Etc)");
        assert_eq!(distance("kitten", "sitting"), 3);
    }

    #[test]
    fn new_lines_from_the_bottom() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(new_lines(&[], &v(&["a", "b"])), 0);
        assert_eq!(new_lines(&v(&["a", "b"]), &v(&["a", "b"])), 0);
        assert_eq!(new_lines(&v(&["a", "b"]), &v(&["c", "a", "b"])), 1);
        // The same message twice in a row is two messages.
        assert_eq!(new_lines(&v(&["m", "x"]), &v(&["m", "m", "x"])), 1);
        assert_eq!(new_lines(&v(&["a", "b", "c"]), &v(&["d", "e", "a"])), 2);
        // A line that did not read this time does not make the old ones look new.
        assert_eq!(new_lines(&v(&["a", "b", "c"]), &v(&["a", "?", "c"])), 0);
        assert_eq!(new_lines(&v(&["a", "b"]), &v(&["n", "?", "b"])), 1);
        // A line read in part matches what it could be.
        assert_eq!(new_lines(&v(&["You have gained mesos (+113)"]), &v(&["You have gained m?sos (+113)"])), 0);
    }

    fn notes(lines: &[&str]) -> Vec<Notice> {
        lines.iter().map(|t| Notice { text: t.to_string(), unknown: t.matches('?').count(), fresh: true }).collect()
    }

    #[test]
    fn a_faded_line_misread_by_a_digit_is_not_new() {
        let mut t = NoticeTracker::default();
        t.push(&notes(&["Rib x1 earned. (Etc)"]));
        assert_eq!(t.push(&notes(&["You have gained mesos (+630)", "Rib x1 earned. (Etc)"])), vec!["You have gained mesos (+630)".to_string()]);
        // Two newer lines; the old one, fading, reads "+633" above them (and the oldest is gone).
        t.push(&notes(&["You have gained mesos (+78)", "You have gained mesos (+630)", "Rib x1 earned. (Etc)"]));
        let fresh = t.push(&notes(&["You have gained mesos (+359)", "You have gained mesos (+78)", "You have gained mesos (+633)"]));
        assert_eq!(fresh, vec!["You have gained mesos (+359)".to_string()]);
    }

    #[test]
    fn two_pickups_a_digit_apart_both_count() {
        let mut t = NoticeTracker::default();
        t.push(&notes(&["Rib x1 earned. (Etc)"]));
        assert_eq!(t.push(&notes(&["You have gained mesos (+124)", "Rib x1 earned. (Etc)"])).len(), 1);
        // Two seconds later the box empties for a moment, then the next pickup shows above a line
        // still read in part.
        for _ in 0..20 {
            t.push(&notes(&["You have gained mesos (+124)", "Rib x1 earned. (Etc)"]));
        }
        for _ in 0..7 {
            t.push(&[]);
        }
        let fresh = t.push(&notes(&["Pum?kin Piece x1 earned. (Etc)", "You have gained mesos (+125)"]));
        assert_eq!(fresh, vec!["You have gained mesos (+125)".to_string()]);
    }

    #[test]
    fn a_line_back_after_a_frame_it_did_not_read_is_not_new() {
        let mut t = NoticeTracker::default();
        t.push(&notes(&["Rib x1 earned. (Etc)"]));
        assert_eq!(t.push(&notes(&["You have gained mesos (+168)", "Rib x1 earned. (Etc)"])).len(), 1);
        // One frame the mesos line does not read; the next it is back, a new pickup under it.
        t.push(&notes(&["Rib x1 ea?ed. (Etc)"]));
        let fresh = t.push(&notes(&["Milk Jug x1 earned. (Etc)", "You have gained mesos (+168)", "Rib x1 earned. (Etc)"]));
        assert_eq!(fresh, vec!["Milk Jug x1 earned. (Etc)".to_string()]);
        // The same amount again at the bottom is a new pickup.
        let again = t.push(&notes(&["You have gained mesos (+168)", "Milk Jug x1 earned. (Etc)", "You have gained mesos (+168)"]));
        assert_eq!(again, vec!["You have gained mesos (+168)".to_string()]);
    }

    #[test]
    fn a_pickup_whose_name_never_reads_whole_counts_after_a_second() {
        let mut t = NoticeTracker::default();
        t.push(&notes(&["Rib x1 earned. (Etc)"]));
        let line = &["Pum?kin Piece x1 earned. (Etc)", "Rib x1 earned. (Etc)"];
        for _ in 0..PARTIAL_WAIT - 1 {
            assert!(t.push(&notes(line)).is_empty());
        }
        assert_eq!(t.push(&notes(line)), vec!["Pum?kin Piece x1 earned. (Etc)".to_string()]);
        // Once.
        assert!(t.push(&notes(line)).is_empty());
        assert!(t.push(&notes(&["Pumpkin Piece x1 earned. (Etc)", "Rib x1 earned. (Etc)"])).is_empty());
    }

    #[test]
    fn a_name_missing_glyphs_differently_each_frame_still_counts() {
        let mut t = NoticeTracker::default();
        t.push(&notes(&["Rib x1 earned. (Etc)"]));
        for i in 0..PARTIAL_WAIT {
            let line = if i % 2 == 0 { "Milk Ju? x1 earned. (Etc)" } else { "Milk Ju?x1 earned. ?Etc?" };
            let got = t.push(&notes(&[line, "Rib x1 earned. (Etc)"]));
            assert_eq!(got.len(), usize::from(i == PARTIAL_WAIT - 1), "frame {i}: {got:?}");
        }
    }

    #[test]
    fn a_pickup_lines_end_is_snapped() {
        assert_eq!(snap_item("Ligator Skin x1 eamed. (Ei:c)"), "Ligator Skin x1 earned. (Etc)");
        assert_eq!(snap_item("Red Potion x12 earned. (Use)"), "Red Potion x12 earned. (Use)");
        assert_eq!(snap_item("You have gained mesos (+55)"), "You have gained mesos (+55)");
        assert_eq!(snap_item("Snail Shell x1 eamed, (Etc)"), "Snail Shell x1 earned. (Etc)");
        assert_eq!(snap_item("Horse Skull x1 earned. ?Etc?"), "Horse Skull x1 earned. (Etc)");
        assert_eq!(snap_item("Horse Skull x1 earned. ?tc?"), "Horse Skull x1 earned. (Etc)");
        assert_eq!(snap_item("Pum?kin Piece x1 earned. ?Etc)"), "Pum?kin Piece x1 earned. (Etc)");
    }

    #[test]
    fn a_hidden_line_counts_once_it_reads() {
        let mut t = NoticeTracker::default();
        assert!(t.push(&notes(&["Rib x1 earned. (Etc)"])).is_empty());
        // The pointer over the new line: it waits.
        assert!(t.push(&notes(&["You have gained m?? (+113)", "Rib x1 earned. (Etc)"])).is_empty());
        for _ in 0..BLOCKED_AFTER {
            assert!(t.push(&notes(&["You have gained m?? (+113)", "Rib x1 earned. (Etc)"])).is_empty());
        }
        assert!(t.blocked());
        // Pushed up by the next message, it reads whole: both count, once.
        let got = t.push(&notes(&["Pelvic Bone x1 earned. (Etc)", "You have gained mesos (+113)", "Rib x1 earned. (Etc)"]));
        assert_eq!(got, vec!["You have gained mesos (+113)".to_string(), "Pelvic Bone x1 earned. (Etc)".to_string()]);
        assert!(!t.blocked());
        assert!(t.push(&notes(&["Pelvic Bone x1 earned. (Etc)", "You have gained mesos (+113)", "Rib x1 earned. (Etc)"])).is_empty());
    }

    #[test]
    fn an_older_line_seen_for_the_first_time_counts_once() {
        let mut t = NoticeTracker::default();
        assert!(t.push(&notes(&["a"])).is_empty());
        assert_eq!(t.push(&notes(&["b", "a"])), vec!["b".to_string()]);
        // The pointer moves off a line above the others: never counted, so it counts now.
        assert_eq!(t.push(&notes(&["b", "a", "You have gained mesos (+134)"])), vec!["You have gained mesos (+134)".to_string()]);
        // Hidden again and back: counted already.
        assert!(t.push(&notes(&["b", "a"])).is_empty());
        assert!(t.push(&notes(&["b", "a", "You have gained mesos (+134)"])).is_empty());
    }

    #[test]
    fn a_stray_line_does_not_make_the_old_ones_new() {
        let mut t = NoticeTracker::default();
        let base = ["Bonus EXP for PARTY (+15)", "You received EXP (+50)", "You have gained mesos (+141)", "Rib x1 earned. (Etc)"];
        assert!(t.push(&notes(&base)).is_empty());
        // A "?" line read between two lines, and a "?" after a line's end (the pointer).
        assert!(t.push(&notes(&["Bonus EXP for P? (+15)", "?", "You have gained m?os (+141)", "Rib x1 earned. (Etc) ?"])).is_empty());
        assert!(t.push(&notes(&base)).is_empty());
        // Two pickups of the same amount, one after the other, are two.
        let got = t.push(&notes(&["You have gained mesos (+130)", "You have gained mesos (+130)", "Bonus EXP for PARTY (+15)", "You received EXP (+50)"]));
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn a_repeat_after_the_box_emptied_is_new() {
        let mut t = NoticeTracker::default();
        assert!(t.push(&notes(&["x"])).is_empty());
        assert_eq!(t.push(&notes(&["You have gained mesos (+50)", "x"])), vec!["You have gained mesos (+50)".to_string()]);
        // A frame or two without lines (a misread) changes nothing.
        assert!(t.push(&[]).is_empty());
        assert!(t.push(&notes(&["You have gained mesos (+50)", "x"])).is_empty());
        for _ in 0..CLEAR_AFTER {
            t.push(&[]);
        }
        assert_eq!(t.push(&notes(&["You have gained mesos (+50)"])), vec!["You have gained mesos (+50)".to_string()]);
    }
}
