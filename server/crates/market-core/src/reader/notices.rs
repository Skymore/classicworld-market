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
    F.get_or_init(|| {
        templates::get()
            .font
            .with_glyphs(&[("(", &OPEN), (")", &CLOSE), ("+", &PLUS)])
    })
}

/// One message line as read (bottom first in `read_notices`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Notice {
    pub text: String,
    /// Glyph runs the font could not spell.
    pub unknown: usize,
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
    for y in by0..by1 {
        for x in bx0..bx1 {
            let (r, g, b) = frame.rgb(x, y);
            d.push(r.max(g).max(b) as f32);
        }
    }
    let screen = Gray::new(bx1 - bx0, by1 - by0, d);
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
    let grid = |px: f64, py: f64| -> Gray {
        let mut d = Vec::with_capacity(w * h);
        for v in 0..h {
            for u in 0..w {
                d.push(sample(&screen, ox + (u as f64 + 0.5) * s - 0.5 + px, oy + (v as f64 + 0.5) * s - 0.5 + py));
            }
        }
        Gray::new(w, h, d)
    };
    // Crisp: few pixels between text and background.
    let blur = |g: &Gray| g.d.iter().filter(|&&v| v > 70.0 && v < 160.0).count();
    let mut best: Option<(usize, Gray)> = None;
    for py in [-0.5, -0.25, 0.0, 0.25, 0.5] {
        for px in [-0.5, -0.25, 0.0, 0.25, 0.5] {
            let g = grid(px, py);
            let b = blur(&g);
            if best.as_ref().is_none_or(|(bb, _)| b < *bb) {
                best = Some((b, g));
            }
        }
    }
    best.map(|(_, g)| g)
}

/// Most pixels a fuzzy read may get wrong, as a share of the glyph cells it covers.
const FUZZY_MAX: f64 = 0.12;
const GLYPH_COST: usize = 3;

/// One line on baseline `base` from `x0` to `x1`, allowing a few wrong pixels: what a smoothed
/// (stretched) picture gives back on game pixels. Glyph runs split at blank columns; each run is
/// split into glyphs by dynamic programming over the font's glyphs (left-aligned in their cells).
fn fuzzy_line(f: &Font, ink: &dyn Fn(i64, i64) -> bool, x0: i64, x1: i64, base: i64) -> Option<String> {
    let top = base - f.above as i64;
    let band = f.band() as i64;
    let col = |x: i64| (top..top + band).any(|y| ink(x, y));
    let glyphs: Vec<(&str, Vec<Vec<bool>>)> = f
        .glyphs
        .iter()
        .map(|(c, rows)| (c.as_str(), rows.iter().map(|r| r.chars().map(|ch| ch == '#').collect()).collect()))
        .collect();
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
        let cell = |cx: i64, y: i64| ink(cx, y);
        // best[i]: (cost, glyph count, text) reading the run's first i columns.
        let mut best: Vec<Option<(usize, usize, String)>> = vec![None; run_w + 1];
        best[0] = Some((0, 0, String::new()));
        for i in 0..run_w {
            let Some((cost, n, so_far)) = best[i].clone() else { continue };
            for (ch, rows) in &glyphs {
                let gw = rows[0].len();
                // A glyph's blank right column may be eaten by the next glyph: allow one less.
                for take in [gw, gw.saturating_sub(1)] {
                    if take == 0 || i + take > run_w {
                        continue;
                    }
                    let mut miss = 0;
                    for (ry, row) in rows.iter().enumerate() {
                        for (rx, &on) in row.iter().enumerate().take(take) {
                            if on != cell(a + (i + rx) as i64, top + ry as i64) {
                                miss += 1;
                            }
                        }
                    }
                    // Each glyph costs a little: a run is read as few whole glyphs, not as many slivers.
                    let next = (cost + miss + GLYPH_COST, n + 1, format!("{so_far}{ch}"));
                    let slot = &mut best[i + take];
                    if slot.as_ref().is_none_or(|b| (next.0, next.1) < (b.0, b.1)) {
                        *slot = Some(next);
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

/// The message lines in the box, newest (bottom) first; a line that shows but does not read is "?".
pub fn read_notices(frame: &Rgba, label: Label) -> Vec<Notice> {
    let Some(g) = game_pixels(frame, label) else {
        return Vec::new();
    };
    let f = font();
    let (above, below) = (f.above as i64, f.below as i64);
    let (w, h) = (g.w as i64, g.h as i64);
    let at = |x: i64, y: i64| if x >= 0 && y >= 0 && x < w && y < h { g.at(x as usize, y as usize) } else { 0.0 };
    // The text of a line on baseline `base`: right-aligned, so from the rightmost bright column
    // leftwards while the gaps stay word-sized (the game scene further left is not text).
    let span = |base: i64| -> Option<(i64, f32)> {
        let lit = |x: i64| (base - above..=base + below).any(|y| at(x, y) > 120.0);
        let right = (0..w).rev().find(|&x| lit(x))?;
        // Messages end at the game's right edge: something lit only further left is the scene.
        if right < w - 24 {
            return None;
        }
        let (mut x, mut left, mut gap) = (right, right, 0);
        while x > 0 && gap <= 6 {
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
    let exact = (label.scale - 1.0).abs() < 1e-9;
    let read = |base: i64| -> Option<Notice> {
        let (left, peak) = span(base)?;
        // This line's text is more than half as bright as its brightest pixel (old lines fade);
        // a smoothed picture's strokes are dimmer.
        let cut = (peak * if exact { 0.55 } else { 0.42 }).max(60.0);
        let ink = |x: i64, y: i64| x >= left && at(x, y) > cut;
        if exact {
            let line = exact_line(f, &ink, left, w, base)?;
            return Some(Notice { text: fix_il(&line.text), unknown: line.unknown });
        }
        let text = tidy(&fuzzy_line(f, &ink, left, w, base)?);
        // Only lines that mean something are trusted from a fuzzy read.
        parse(&text).map(|_| Notice { text, unknown: 0 })
    };
    // Baselines: the bottom row of most letters, so a row with many bright pixels over a much
    // darker one (descenders are few). Every candidate is read; lines are then picked from the
    // bottom up at least 12 rows apart.
    let lit_row = |y: i64| (0..w).filter(|&x| at(x, y) > 110.0).count();
    let profile: Vec<usize> = (0..h).map(lit_row).collect();
    let mut read_at: Vec<(i64, Notice)> = Vec::new();
    for base in (above..h - below).rev() {
        let here = profile[base as usize];
        let under = profile[(base + 1) as usize];
        if here < 6 || under * 2 > here {
            continue;
        }
        if let Some(n) = read(base).filter(|n| n.unknown == 0) {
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
                lines.push(Notice { text: "?".into(), unknown: 1 });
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

/// Messages seen since the last frame. A new message appears at the bottom and pushes the
/// others up, so the new ones are the bottom lines before the longest run that repeats the
/// last frame's lines from the bottom.
#[derive(Default)]
pub struct NoticeTracker {
    last: Vec<String>,
}

impl NoticeTracker {
    pub fn push(&mut self, lines: &[Notice]) -> Vec<String> {
        let now: Vec<String> = lines.iter().map(|n| n.text.clone()).collect();
        let fresh = new_lines(&self.last, &now);
        if !now.is_empty() {
            self.last = now.clone();
        }
        now[..fresh].iter().filter(|t| *t != "?").cloned().collect()
    }
}

/// How many of `now`'s bottom lines are new against `last` (both newest first). A line that
/// did not read ("?") matches anything.
pub fn new_lines(last: &[String], now: &[String]) -> usize {
    if last.is_empty() {
        // The first frame: what is on screen came before the run started.
        return 0;
    }
    let same = |a: &String, b: &String| a == "?" || b == "?" || a == b;
    (0..now.len())
        .find(|&k| {
            let rest = &now[k..];
            let n = rest.len().min(last.len());
            rest[..n].iter().zip(&last[..n]).all(|(a, b)| same(a, b))
        })
        .unwrap_or(now.len())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }
}
