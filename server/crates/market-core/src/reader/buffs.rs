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

/// The tray in game px (RGB), `MAX_SLOTS` icons wide and one row tall.
struct Tray {
    w: usize,
    h: usize,
    px: Vec<[f32; 3]>,
}

impl Tray {
    fn at(&self, x: usize, y: usize) -> [f32; 3] {
        self.px[y * self.w + x]
    }
    fn bright(&self, x: usize, y: usize) -> f32 {
        let [r, g, b] = self.at(x, y);
        r.max(g).max(b)
    }
}

fn tray(frame: &Rgba, label: Label) -> Option<Tray> {
    let s = label.scale;
    let w = (PITCH as usize) * MAX_SLOTS + 4;
    let h = (TOP_Y as usize) + SIZE + 2;
    let gx0 = GAME_W - w as f64;
    let (fw, fh) = (frame.width as f64, frame.height as f64);
    let screen = |gx: f64, gy: f64| (label.x as f64 + (gx - LABEL_GX) * s, label.y as f64 + (gy - LABEL_GY) * s);
    let (sx, sy) = screen(gx0, 0.0);
    let (ex, ey) = screen(GAME_W, h as f64);
    if sy < 0.0 || ey > fh + 1.0 || ex > fw + 1.0 || sx < -(w as f64) * s {
        return None;
    }
    let pixel = |x: i64, y: i64| -> [f32; 3] {
        if x < 0 || y < 0 || x >= frame.width as i64 || y >= frame.height as i64 {
            return [0.0; 3];
        }
        let (r, g, b) = frame.rgb(x as usize, y as usize);
        [r as f32, g as f32, b as f32]
    };
    let mut px = Vec::with_capacity(w * h);
    for v in 0..h {
        for u in 0..w {
            let (x, y) = screen(gx0 + u as f64 + 0.5, v as f64 + 0.5);
            // Bilinear at the game pixel's centre (exact at 1x).
            let (x, y) = (x - 0.5, y - 0.5);
            let (x0, y0) = (x.floor(), y.floor());
            let (fx, fy) = ((x - x0) as f32, (y - y0) as f32);
            let (x0, y0) = (x0 as i64, y0 as i64);
            let (a, b, c, d) = (pixel(x0, y0), pixel(x0 + 1, y0), pixel(x0, y0 + 1), pixel(x0 + 1, y0 + 1));
            let mut out = [0f32; 3];
            for i in 0..3 {
                out[i] = (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy;
            }
            px.push(out);
        }
    }
    Some(Tray { w, h, px })
}

/// An icon's box: its rounded black outline, three dark pixels at each corner with a lit one
/// just inside (the picture seldom reaches the corners; the game's stone walls have no such
/// corners). A smoothed (stretched) picture blurs them, so a few may miss.
fn present(t: &Tray, x0: usize, y0: usize, exact: bool) -> bool {
    // The border's own pixels where it rounds off (the very corners outside it show the map,
    // light on a sky), and the icon just inside them.
    const DARK: [(usize, usize); 10] = [(1, 0), (0, 1), (28, 0), (29, 1), (0, 28), (1, 29), (2, 30), (29, 28), (28, 29), (27, 30)];
    const LIT: [(usize, usize); 4] = [(1, 1), (28, 1), (1, 28), (28, 28)];
    let (dark_max, lit_min) = if exact { (60.0, 60.0) } else { (100.0, 50.0) };
    let hits = DARK.iter().filter(|&&(x, y)| t.bright(x0 + x, y0 + y) < dark_max).count()
        + LIT.iter().filter(|&&(x, y)| t.bright(x0 + x, y0 + y) > lit_min).count();
    hits >= if exact { 13 } else { 11 }
}

/// The digits' pure yellow (blue near 0); some icons are drawn in a duller yellow (blue 80+).
fn yellow(p: [f32; 3], exact: bool) -> bool {
    if exact {
        p[0] > 200.0 && p[1] > 170.0 && p[2] < 50.0
    } else {
        p[0] > 150.0 && p[1] > 120.0 && p[2] < 70.0 && p[0] - p[2] > 110.0
    }
}

/// The seconds in large yellow digits in the icon's middle rows.
fn read_seconds(t: &Tray, x0: usize, y0: usize, exact: bool) -> Option<u32> {
    let rows = y0 + 4..y0 + 24;
    let mask = |x: usize, y: usize| yellow(t.at(x, y), exact);
    let cols: Vec<bool> = (x0..x0 + SIZE).map(|x| rows.clone().any(|y| mask(x, y))).collect();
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
        let ys: Vec<usize> = rows.clone().filter(|&y| (x0 + a..x0 + i).any(|x| mask(x, y))).collect();
        let (top, bottom) = (*ys.first()?, *ys.last()?);
        if bottom + 1 - top < 7 || i - a > 8 {
            return None;
        }
        // The glyph that differs in the fewest cells, over its own 9 rows from the run's top.
        let best = SECONDS
            .iter()
            .map(|(d, g)| {
                let gw = g[0].len();
                let wrong = (0..9)
                    .flat_map(|r| (0..gw.max(i - a)).map(move |c| (r, c)))
                    .filter(|&(r, c)| {
                        let want = c < gw && g[r].as_bytes()[c] == b'#';
                        let got = c < i - a && mask(x0 + a + c, top + r);
                        want != got
                    })
                    .count();
                (*d, wrong as f64 / (9 * gw.max(i - a)) as f64)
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
    let Some(t) = tray(frame, label) else {
        return Vec::new();
    };
    let g = Gray::new(t.w, t.h, t.px.iter().map(|p| p[0].max(p[1]).max(p[2])).collect());
    let mut out = Vec::new();
    for slot in 0..MAX_SLOTS {
        let x0 = (RIGHT_X - PITCH * slot as f64 - (GAME_W - t.w as f64)) as i64;
        if x0 < 0 {
            break;
        }
        let (x0, y0) = (x0 as usize, TOP_Y as usize);
        if !present(&t, x0, y0, (label.scale - 1.0).abs() < 1e-9) {
            break;
        }
        let seconds = read_seconds(&t, x0, y0, (label.scale - 1.0).abs() < 1e-9);
        let minutes = if seconds.is_some() { None } else { read_minutes(&g, x0, y0, label.scale) };
        let mut rgba = Vec::with_capacity(SIZE * SIZE * 4);
        for y in y0..y0 + SIZE {
            for x in x0..x0 + SIZE {
                let [r, g, b] = t.at(x, y);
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
/// time it is seen (base64 RGBA, 30x30).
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
        for (k, known) in self.known.iter_mut().enumerate() {
            known.missed = if taken[k] { 0 } else { known.missed + 1 };
        }
        for (i, icon) in icons.iter().enumerate() {
            let (id, new) = match icon_of[i] {
                Some(k) => {
                    // Follow the picture as it dims and brightens.
                    self.known[k].sig = sigs[i].clone();
                    self.known[k].slot = icon.slot;
                    (self.known[k].id, false)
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
