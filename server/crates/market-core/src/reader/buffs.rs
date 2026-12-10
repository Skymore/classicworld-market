//! The buff tray at the game's top right (網頁讀屏): one icon per buff, 30x30 game px every 32 px
//! from the right edge leftwards. A buff with a minute or more left shows the minutes at its
//! bottom left (the quickslot's count digits); under a minute the icon dims and the seconds show
//! in large yellow digits in its middle. Icons are told apart by their picture (the same buff
//! keeps its id across frames as the tray reorders), not by a list of known buffs: party
//! buffs and potions show alike.
use serde::Serialize;

use super::image::Gray;
use super::status::{best_count_digit, Label};
use super::Rgba;

/// The label's place in the 1366x768 game (status.rs finds it).
const LABEL_GX: f64 = 722.0;
const LABEL_GY: f64 = 736.0;
const GAME_W: f64 = 1366.0;
/// The rightmost icon's left edge and every icon's top, in game px.
const RIGHT_X: f64 = 1332.0;
const TOP_Y: f64 = 4.0;
const PITCH: f64 = 32.0;
const SIZE: usize = 30;
const MAX_SLOTS: usize = 16;

/// The large yellow seconds digits (9 game px tall), as drawn.
const SECONDS: [(u8, &[&str]); 11] = [
    (0, &[".####.", "#....#", "#....#", "#....#", "#....#", "#....#", "#....#", "##..##", ".####."]),
    (1, &[".##", "###", "..#", "..#", "..#", "..#", "..#", "..#", "..#"]),
    (2, &["#####", "....#", "....#", "....#", "...#.", "..##.", ".##..", ".#...", "#####"]),
    (3, &["####.", "....#", "....#", "...##", ".###.", "....#", "....#", "...##", "####."]),
    (4, &["..##.", "..##.", ".###.", ".#.#.", "#..#.", "#..#.", "#####", "...#.", "...#."]),
    (4, &["...##.", "...##.", "..###.", "..#.#.", ".#..#.", ".#..#.", "######", "....#.", "....#."]),
    (5, &["#####", "#....", "#....", "#....", "####.", "....#", "....#", "...##", "####."]),
    (6, &[".#####", "##....", "#.....", "#.....", "#####.", "#....#", "#....#", "##...#", ".####."]),
    (7, &["######", "....##", "....#.", "...##.", "...#..", "...#..", "..#...", "..#...", ".#...."]),
    (8, &[".####.", "#....#", "#....#", ".#..#.", ".####.", "##..##", "#....#", "##..##", ".####."]),
    (9, &[".####.", "#....#", "#....#", "#....#", ".#####", ".....#", ".....#", "....##", ".###.."]),
];

/// One icon in the tray as read.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BuffIcon {
    /// Slot from the right (0 = rightmost).
    pub slot: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minutes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u32>,
    /// The picture (30x30 RGBA) for telling icons apart and for showing it.
    #[serde(skip)]
    pub rgba: Vec<u8>,
}

/// One icon's square in game px (RGB) with a margin round it, resampled from the frame.
struct Patch {
    w: usize,
    h: usize,
    px: Vec<[f32; 3]>,
}

impl Patch {
    fn at(&self, x: usize, y: usize) -> [f32; 3] {
        self.px[y * self.w + x]
    }
}

/// The frame's colour at a point in screen px, bilinear (black outside the frame).
fn bilinear(frame: &Rgba, x: f64, y: f64) -> [f32; 3] {
    let pixel = |x: i64, y: i64| -> [f32; 3] {
        if x < 0 || y < 0 || x >= frame.width as i64 || y >= frame.height as i64 {
            return [0.0; 3];
        }
        let (r, g, b) = frame.rgb(x as usize, y as usize);
        [r as f32, g as f32, b as f32]
    };
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = ((x - x0) as f32, (y - y0) as f32);
    let (x0, y0) = (x0 as i64, y0 as i64);
    let (a, b, c, d) = (pixel(x0, y0), pixel(x0 + 1, y0), pixel(x0, y0 + 1), pixel(x0 + 1, y0 + 1));
    let mut out = [0f32; 3];
    for i in 0..3 {
        out[i] = (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy;
    }
    out
}

/// Game px (x, y) of the icon whose top left corner is at screen (ix, iy): its centre in screen px.
fn at_screen(ix: f64, iy: f64, s: f64, x: f64, y: f64) -> (f64, f64) {
    (ix + (x + 0.5) * s - 0.5, iy + (y + 0.5) * s - 0.5)
}

/// The icon at screen (ix, iy) with `MARGIN` game px round it.
fn patch(frame: &Rgba, ix: f64, iy: f64, s: f64) -> Patch {
    let side = SIZE + 2 * MARGIN;
    let mut px = Vec::with_capacity(side * side);
    for v in 0..side {
        for u in 0..side {
            let (x, y) = at_screen(ix, iy, s, u as f64 - MARGIN as f64, v as f64 - MARGIN as f64);
            px.push(bilinear(frame, x, y));
        }
    }
    Patch { w: side, h: side, px }
}

/// Game px kept round each icon (the minutes are looked for a pixel left of it).
const MARGIN: usize = 3;

/// An icon's box: its rounded black outline, three dark pixels at each corner with a lit one
/// just inside (the picture seldom reaches the corners; the game's stone walls have no such
/// corners). A smoothed (stretched) picture blurs them, so a few may miss. The hits, and how
/// clearly they hit (to pick the best of nearby places).
fn border(frame: &Rgba, ix: f64, iy: f64, s: f64, exact: bool) -> (usize, f32) {
    // The border's own pixels where it rounds off (the very corners outside it show the map,
    // light on a sky), and the icon just inside them.
    const DARK: [(usize, usize); 10] = [(1, 0), (0, 1), (28, 0), (29, 1), (0, 28), (1, 29), (2, 30), (29, 28), (28, 29), (27, 30)];
    const LIT: [(usize, usize); 4] = [(1, 1), (28, 1), (1, 28), (28, 28)];
    let (dark_max, lit_min) = if exact { (60.0, 60.0) } else { (100.0, 50.0) };
    let bright = |x: usize, y: usize| {
        let (sx, sy) = at_screen(ix, iy, s, x as f64, y as f64);
        let [r, g, b] = bilinear(frame, sx, sy);
        r.max(g).max(b)
    };
    let (mut hits, mut clear) = (0, 0.0);
    for &(x, y) in &DARK {
        let v = bright(x, y);
        hits += (v < dark_max) as usize;
        clear += (dark_max - v).clamp(-60.0, 60.0);
    }
    for &(x, y) in &LIT {
        let v = bright(x, y);
        hits += (v > lit_min) as usize;
        clear += (v - lit_min).clamp(-60.0, 60.0);
    }
    (hits, clear)
}

fn present(hits: usize, exact: bool) -> bool {
    hits >= if exact { 13 } else { 11 }
}

/// The icon's place near (x, y) in screen px, `reach` px either way: the place its border
/// fits best (nearest first on a tie). The tray is placed from the EXP label at the bottom
/// middle by a scale known to 0.01: at ~1.9x that is 2 game px off at the top right, and the
/// border's corners are single pixels.
fn find_icon(frame: &Rgba, x: f64, y: f64, s: f64, exact: bool, reach: i64) -> Option<(f64, f64)> {
    let mut best: Option<(usize, f32, i64, f64, f64)> = None;
    for dy in -reach..=reach {
        for dx in -reach..=reach {
            let (ix, iy) = (x + dx as f64, y + dy as f64);
            let (hits, clear) = border(frame, ix, iy, s, exact);
            let far = dx * dx + dy * dy;
            let better = match best {
                None => true,
                Some((h, c, f, _, _)) => hits > h || (hits == h && (clear > c + 1.0 || (clear > c - 1.0 && far < f))),
            };
            if better {
                best = Some((hits, clear, far, ix, iy));
            }
        }
    }
    let (hits, _, _, ix, iy) = best?;
    present(hits, exact).then_some((ix, iy))
}

/// The digits' pure yellow (blue near 0); some icons are drawn in a duller yellow (blue 80+).
fn yellow(p: [f32; 3], exact: bool) -> bool {
    if exact {
        p[0] > 200.0 && p[1] > 170.0 && p[2] < 50.0
    } else {
        p[0] > 150.0 && p[1] > 120.0 && p[2] < 70.0 && p[0] - p[2] > 110.0
    }
}

/// The page's frames come from a video track, colour shared by each 2x2 pixels (4:2:0): a
/// one-pixel stroke beside its black outline turns pale (221,219,134) or dark (164,153,8)
/// yellow, still far more yellow than grey. Tried only when the pure yellow reads nothing:
/// it also takes in yellow parts of some pictures.
fn video_yellow(p: [f32; 3]) -> bool {
    p[0] > 130.0 && p[1] > 110.0 && (p[0] + p[1]) / 2.0 - p[2] > 60.0 && (p[0] - p[1]).abs() < 60.0 && 0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2] > 140.0
}

/// The seconds in large yellow digits in the icon's middle rows.
fn read_seconds(t: &Patch, x0: usize, y0: usize, exact: bool) -> Option<u32> {
    seconds_by(x0, y0, |x, y| yellow(t.at(x, y), exact)).or_else(|| seconds_by(x0, y0, |x, y| video_yellow(t.at(x, y))))
}

fn seconds_by(x0: usize, y0: usize, mask: impl Fn(usize, usize) -> bool) -> Option<u32> {
    const TOP: usize = 4;
    const ROWS: usize = 20;
    // The mask over the middle rows, without runs wider than a digit (a yellow band in the
    // picture itself).
    let mut on = vec![[false; SIZE]; ROWS];
    for (r, row) in on.iter_mut().enumerate() {
        for (c, cell) in row.iter_mut().enumerate() {
            *cell = mask(x0 + c, y0 + TOP + r);
        }
        let mut c = 0;
        while c < SIZE {
            let start = c;
            while c < SIZE && row[c] {
                c += 1;
            }
            if c - start > 8 {
                row[start..c].iter_mut().for_each(|cell| *cell = false);
            }
            c += 1;
        }
    }
    // The digits' 9 rows: the band holding the most of the mask; a row either side is kept.
    let count = |r: usize| on[r].iter().filter(|&&v| v).count();
    let band = (0..=ROWS - 9).max_by_key(|&t| ((t..t + 9).map(count).sum::<usize>(), std::cmp::Reverse(t)))?;
    for (r, row) in on.iter_mut().enumerate() {
        if r + 1 < band || r > band + 9 {
            *row = [false; SIZE];
        }
    }
    let cols: Vec<bool> = (0..SIZE).map(|c| on.iter().any(|row| row[c])).collect();
    let mut digits = Vec::new();
    let mut i = 0;
    while i < SIZE {
        if !cols[i] {
            i += 1;
            continue;
        }
        let a = i;
        while i < SIZE && cols[i] {
            i += 1;
        }
        let ys: Vec<usize> = (0..ROWS).filter(|&r| on[r][a..i].iter().any(|&v| v)).collect();
        let (first, last) = (*ys.first()?, *ys.last()?);
        if last + 1 - first < 7 || i - a > 8 {
            return None;
        }
        // The glyph that differs in the fewest cells over its 9 rows, from each top the run
        // allows (a stray pixel of the picture above or below the digit), and a column either
        // way (a video frame's edge column can drop out).
        let w = (i - a) as i64;
        let cell = |r: usize, c: i64| r < ROWS && (0..w).contains(&c) && on[r][a + c as usize];
        let best = (first..=last.saturating_sub(8).max(first))
            .flat_map(|top| (-1i64..=1).flat_map(move |shift| SECONDS.iter().map(move |g| (top, shift, g))))
            .map(|(top, shift, (d, g))| {
                let gw = g[0].len() as i64;
                let cols = 0.min(-shift)..gw.max(w - shift);
                let wrong = (0..9)
                    .flat_map(|r| cols.clone().map(move |c| (r, c)))
                    .filter(|&(r, c)| {
                        let want = (0..gw).contains(&c) && g[r].as_bytes()[c as usize] == b'#';
                        want != cell(top + r, c + shift)
                    })
                    .count();
                // A shifted fit counts a little worse than one in place.
                (*d, (wrong as f64 + if shift == 0 { 0.0 } else { 1.0 }) / (9 * (cols.end - cols.start)) as f64)
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))?;
        if best.1 > 0.2 {
            return None;
        }
        digits.push(best.0);
    }
    if digits.is_empty() || digits.len() > 2 {
        return None;
    }
    let value = digits.iter().fold(0u32, |n, &d| n * 10 + d as u32);
    (value < 60).then_some(value)
}

/// The minutes at the icon's bottom left: one or two count digits.
fn read_minutes(g: &Gray, x0: usize, y0: usize, s: f64) -> Option<u32> {
    let ok = |v: f64, second: f64| if (s - 1.0).abs() < 1e-9 { v >= 0.85 && v - second >= 0.02 } else { v >= 0.6 && v - second >= 0.03 };
    // Templates are matched on game px here (the tray is resampled), so at scale 1.
    let (x, y) = (x0 as i64, y0 as i64);
    let (d, v, at, w, second) = best_count_digit(g, 1.0, x - 1, x + 3, y + 18, y + 22)?;
    if !ok(v, second) {
        return None;
    }
    let mut value = d as u32;
    if let Some((d2, v2, _, _, s2)) = best_count_digit(g, 1.0, at as i64 + w as i64 - 2, at as i64 + w as i64, y + 18, y + 22) {
        if ok(v2, s2) && v2 > 0.9 {
            value = value * 10 + d2 as u32;
        }
    }
    Some(value)
}

/// The icons in the tray, rightmost first.
pub fn read_buffs(frame: &Rgba, label: Label) -> Vec<BuffIcon> {
    let s = label.scale;
    let exact = (s - 1.0).abs() < 1e-9;
    let screen = |gx: f64, gy: f64| (label.x as f64 + (gx - LABEL_GX) * s, label.y as f64 + (gy - LABEL_GY) * s);
    let (x, y) = screen(RIGHT_X, TOP_Y);
    let (right, _) = screen(GAME_W, 0.0);
    if y < -2.0 * s || x < 0.0 || right > frame.width as f64 + 4.0 * s || y + SIZE as f64 * s > frame.height as f64 {
        return Vec::new();
    }
    // The first icon within 3 game px of where it should be; each next one a pitch left of the
    // last, within a pixel (the scale's error adds up along the row).
    let first_reach = if exact { 2 } else { (3.0 * s).ceil() as i64 + 1 };
    let next_reach = if exact { 0 } else { s.ceil() as i64 };
    let mut out = Vec::new();
    let mut at = (x, y);
    for slot in 0..MAX_SLOTS {
        let reach = if slot == 0 { first_reach } else { next_reach };
        if at.0 < 0.0 {
            break;
        }
        let Some((ix, iy)) = find_icon(frame, at.0, at.1, s, exact, reach) else {
            break;
        };
        at = (ix - PITCH * s, iy);
        let p = patch(frame, ix, iy, s);
        let g = Gray::new(p.w, p.h, p.px.iter().map(|c| c[0].max(c[1]).max(c[2])).collect());
        let seconds = read_seconds(&p, MARGIN, MARGIN, exact);
        let minutes = if seconds.is_some() { None } else { read_minutes(&g, MARGIN, MARGIN, s) };
        let mut rgba = Vec::with_capacity(SIZE * SIZE * 4);
        for y in MARGIN..MARGIN + SIZE {
            for x in MARGIN..MARGIN + SIZE {
                let [r, g, b] = p.at(x, y);
                rgba.extend_from_slice(&[r as u8, g as u8, b as u8, 255]);
            }
        }
        out.push(BuffIcon { slot, minutes, seconds, rgba });
    }
    out
}

/// Pixels that tell icons apart: the picture without its middle (the seconds) and its bottom
/// left (the minutes), as RGB.
fn signature(rgba: &[u8]) -> Vec<f32> {
    let mut v = Vec::new();
    for y in 2..SIZE - 2 {
        for x in 2..SIZE - 2 {
            let middle = (6..24).contains(&x) && (4..24).contains(&y);
            let minutes = x < 12 && y >= 16;
            if middle || minutes {
                continue;
            }
            let i = (y * SIZE + x) * 4;
            v.extend_from_slice(&[rgba[i] as f32, rgba[i + 1] as f32, rgba[i + 2] as f32]);
        }
    }
    v
}

/// Pearson correlation: the same picture dimmed (under a minute) still matches.
fn likeness(a: &[f32], b: &[f32]) -> f64 {
    let n = a.len().min(b.len()) as f64;
    if n == 0.0 {
        return 0.0;
    }
    let (ma, mb) = (a.iter().map(|&v| v as f64).sum::<f64>() / n, b.iter().map(|&v| v as f64).sum::<f64>() / n);
    let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for (&x, &y) in a.iter().zip(b) {
        let (x, y) = (x as f64 - ma, y as f64 - mb);
        ab += x * y;
        aa += x * x;
        bb += y * y;
    }
    if aa <= 0.0 || bb <= 0.0 {
        return 0.0;
    }
    ab / (aa * bb).sqrt()
}

/// One buff as the page tracks it: a lasting id, the time read, and its picture the first
/// time it is seen and whenever it is back after missing frames (base64 RGBA, 30x30).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Buff {
    pub id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minutes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

/// Same picture: icons above this likeness are one buff; in the slot it was in last frame,
/// above the lower one (it dims and brightens, blinks before it ends).
const SAME: f64 = 0.75;
const SAME_SLOT: f64 = 0.4;
/// Frames a buff's picture is remembered after it last showed (10 a second): one cast again
/// within half a minute keeps its id.
const KEEP: u32 = 300;

struct Known {
    id: u32,
    sig: Vec<f32>,
    missed: u32,
    slot: usize,
}

/// Gives each icon a lasting id by its picture.
#[derive(Default)]
pub struct BuffTracker {
    known: Vec<Known>,
    next: u32,
}

impl BuffTracker {
    pub fn push(&mut self, icons: &[BuffIcon]) -> Vec<Buff> {
        let sigs: Vec<Vec<f32>> = icons.iter().map(|i| signature(&i.rgba)).collect();
        // Best pairs first.
        let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
        for (i, s) in sigs.iter().enumerate() {
            for (k, known) in self.known.iter().enumerate() {
                let v = likeness(s, &known.sig);
                if v >= SAME {
                    pairs.push((v, i, k));
                }
            }
        }
        pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
        let (mut icon_of, mut taken) = (vec![None; icons.len()], vec![false; self.known.len()]);
        for (_, i, k) in pairs {
            if icon_of[i].is_none() && !taken[k] {
                icon_of[i] = Some(k);
                taken[k] = true;
            }
        }
        for (i, icon) in icons.iter().enumerate() {
            if icon_of[i].is_some() {
                continue;
            }
            if let Some(k) = (0..self.known.len()).find(|&k| {
                !taken[k] && self.known[k].missed == 0 && self.known[k].slot == icon.slot && likeness(&sigs[i], &self.known[k].sig) >= SAME_SLOT
            }) {
                icon_of[i] = Some(k);
                taken[k] = true;
            }
        }
        let mut out = Vec::with_capacity(icons.len());
        // Back after missing frames: its picture again (the page may have let it go).
        let back: Vec<bool> = self.known.iter().map(|k| k.missed > 0).collect();
        for (k, known) in self.known.iter_mut().enumerate() {
            known.missed = if taken[k] { 0 } else { known.missed + 1 };
        }
        for (i, icon) in icons.iter().enumerate() {
            let (id, new) = match icon_of[i] {
                Some(k) => {
                    // Follow the picture as it dims and brightens.
                    self.known[k].sig = sigs[i].clone();
                    self.known[k].slot = icon.slot;
                    (self.known[k].id, back[k])
                }
                None => {
                    self.next += 1;
                    self.known.push(Known { id: self.next, sig: sigs[i].clone(), missed: 0, slot: icon.slot });
                    (self.next, true)
                }
            };
            out.push(Buff {
                id,
                minutes: icon.minutes,
                seconds: icon.seconds,
                icon: new.then(|| base64(&icon.rgba)),
            });
        }
        self.known.retain(|k| k.missed <= KEEP);
        out
    }
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_pads() {
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
    }

    #[test]
    fn seconds_glyphs_are_nine_rows() {
        for (_, g) in SECONDS {
            assert_eq!(g.len(), 9);
            assert!(g.iter().all(|r| r.len() == g[0].len()));
        }
    }
}
