//! The minimap's title for the website grind tracker: the street ("Victoria Road") and the map
//! ("Camp 2") under the "MINI MAP" header, as text. The site turns them into a map ID
//! (`grind_runs::screen_map`), so any map can be told, not only the market maps map.rs knows.
//!
//! The title is white with a dark shadow on the panel's light blue, drawn much like Arial Bold
//! 12 without smoothing (assets/status.json "title", made by build_status_templates.py). The box
//! is sampled at game pixel centres (the status bar gives the scale), white pixels kept, and each
//! line read by dynamic programming over the glyphs, allowing a few wrong pixels: the game's
//! glyphs differ from Arial's in a pixel here and there, and a stretched picture blurs.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::image::Gray;
use super::map::{minimap_header, MapCache};
use super::Rgba;

const STATUS_JSON: &str = include_str!("../../assets/status.json");

/// From the header's top left, in game px: where the text starts and each line's cap top.
const TEXT_DX: f64 = 40.0;
const TEXT_W: f64 = 300.0;
const STREET_DY: f64 = 23.0;
const NAME_DY: f64 = 37.0;
const ROWS: usize = 12;
/// Most wrong pixels a line may have, as a share of the glyph cells it covers.
const WRONG_MAX: f64 = 0.16;
const GLYPH_COST: usize = 4;

#[derive(Deserialize)]
struct RawMap {
    title: std::collections::BTreeMap<String, Vec<String>>,
}

struct Glyph {
    ch: char,
    w: usize,
    /// rows x columns, true where inked.
    px: Vec<Vec<bool>>,
}

fn glyphs() -> &'static [Glyph] {
    static G: OnceLock<Vec<Glyph>> = OnceLock::new();
    G.get_or_init(|| {
        let raw: RawMap = serde_json::from_str(STATUS_JSON).expect("status.json title");
        raw.title
            .into_iter()
            .filter_map(|(k, rows)| {
                let ch = k.chars().next()?;
                let px: Vec<Vec<bool>> = rows.iter().map(|r| r.chars().map(|c| c == '#').collect()).collect();
                let w = px.first().map_or(0, Vec::len);
                (w > 0 && px.len() == ROWS).then_some(Glyph { ch, w, px })
            })
            .collect()
    })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MapTitle {
    pub street: String,
    pub name: String,
}

/// White on game pixels over the box (x, y, w, h in game px from the screen point (sx, sy)).
fn white(frame: &Rgba, sx: f64, sy: f64, w: usize, h: usize, s: f64) -> Option<Gray> {
    let at = |x: f64, y: f64| -> f32 {
        // Bilinear on the whiteness (the smallest channel).
        let x = x.clamp(0.0, (frame.width - 1) as f64);
        let y = y.clamp(0.0, (frame.height - 1) as f64);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(frame.width - 1), (y0 + 1).min(frame.height - 1));
        let (fx, fy) = ((x - x0 as f64) as f32, (y - y0 as f64) as f32);
        let v = |x: usize, y: usize| {
            let (r, g, b) = frame.rgb(x, y);
            r.min(g).min(b) as f32
        };
        let a = v(x0, y0) * (1.0 - fx) + v(x1, y0) * fx;
        let b = v(x0, y1) * (1.0 - fx) + v(x1, y1) * fx;
        a * (1.0 - fy) + b * fy
    };
    if sx < 0.0 || sy < 0.0 || w < 4 || h < 4 {
        return None;
    }
    let grid = |px: f64, py: f64| -> Gray {
        let mut d = Vec::with_capacity(w * h);
        for v in 0..h {
            for u in 0..w {
                d.push(at(sx + (u as f64 + 0.5) * s - 0.5 + px, sy + (v as f64 + 0.5) * s - 0.5 + py));
            }
        }
        Gray::new(w, h, d)
    };
    if (s - 1.0).abs() < 1e-9 {
        return Some(grid(0.0, 0.0));
    }
    // The grid phase: the crispest picture (fewest pixels between white and the panel).
    let blur = |g: &Gray| g.d.iter().filter(|&&v| v > 200.0 && v < 235.0).count();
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

/// One line with its cap top at row `top`: glyphs placed or blank columns skipped, fewest wrong
/// pixels plus a cost per glyph; three or more skipped columns between glyphs make a space.
fn read_line(ink: &dyn Fn(usize, usize) -> bool, w: usize, top: usize) -> Option<(String, f64)> {
    let gl = glyphs();
    let col_ink = |x: usize| (0..ROWS).filter(|&r| ink(x, top + r)).count();
    let first = (0..w).find(|&x| col_ink(x) > 0)?;
    let last = (0..w).rev().find(|&x| col_ink(x) > 0)?;
    // A gap of 8+ blank columns ends the line (the panel's edge or the map picture).
    let mut end = first;
    let mut gap = 0;
    for x in first..=last {
        if col_ink(x) > 0 {
            end = x;
            gap = 0;
        } else {
            gap += 1;
            if gap >= 8 {
                break;
            }
        }
    }
    let n = end + 1 - first;
    if n < 4 {
        return None;
    }
    // best[i]: (cost, wrong pixels, text, blank run) reading columns first..first+i.
    let mut best: Vec<Option<(usize, usize, String, usize)>> = vec![None; n + 1];
    best[0] = Some((0, 0, String::new(), 0));
    for i in 0..n {
        let Some((cost, wrong, text, blank)) = best[i].clone() else { continue };
        let x = first + i;
        // Skip a column: its ink counts as wrong.
        let k = col_ink(x);
        let skip = (cost + k * 2, wrong + k, text.clone(), blank + 1);
        if best[i + 1].as_ref().is_none_or(|b| skip.0 < b.0) {
            best[i + 1] = Some(skip);
        }
        for g in gl {
            if i + g.w > n {
                continue;
            }
            let mut miss = 0;
            for (r, row) in g.px.iter().enumerate() {
                for (c, &on) in row.iter().enumerate() {
                    if on != ink(x + c, top + r) {
                        miss += 1;
                    }
                }
            }
            let mut t = text.clone();
            if blank >= 3 && !t.is_empty() {
                t.push(' ');
            }
            t.push(g.ch);
            let next = (cost + miss + GLYPH_COST, wrong + miss, t, 0);
            let slot = &mut best[i + g.w];
            if slot.as_ref().is_none_or(|b| next.0 < b.0) {
                *slot = Some(next);
            }
        }
    }
    let (_, wrong, text, _) = best[n].clone()?;
    let share = wrong as f64 / (n * ROWS) as f64;
    (share <= WRONG_MAX && text.chars().any(|c| c.is_ascii_alphabetic())).then(|| (text.trim().to_string(), share))
}

/// The title under the minimap's header, if the minimap is open and its title reads. `s` is
/// the game's scale on screen (from the status bar).
pub fn read_map_title(frame: &Rgba, cache: &mut MapCache, s: f64) -> Option<MapTitle> {
    let (hx, hy) = minimap_header(frame, cache)?;
    let (w, h) = (TEXT_W as usize, (NAME_DY + ROWS as f64 + 6.0) as usize);
    let sx = hx + TEXT_DX * s;
    let w = w.min(((frame.width as f64 - sx) / s).floor().max(0.0) as usize);
    let g = white(frame, sx, hy, w, h, s)?;
    // White is near 255 on game pixels; a stretched picture's strokes are a little dimmer.
    let cut = if (s - 1.0).abs() < 1e-9 { 225.0 } else { 178.0 };
    let ink = |x: usize, y: usize| x < g.w && y < g.h && g.at(x, y) > cut;
    let line = |dy: f64| {
        (-2i64..=2)
            .filter_map(|d| {
                let top = (dy as i64 + d).max(0) as usize;
                read_line(&ink, g.w, top)
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(t, _)| t)
    };
    let street = line(STREET_DY)?;
    let name = line(NAME_DY)?;
    Some(MapTitle { street, name })
}
