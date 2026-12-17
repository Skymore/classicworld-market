//! Clipped stalls. Learn only from complete, non-preparing coin-confirmed
//! houses. Keep at most 16 base textures in memory, as in partial_shop_detection.
use super::{add, rect, Patch, Pattern, Point, Rect, Result, Rgba, Stall};
use std::collections::VecDeque;

struct Base {
    pattern: Pattern,
    halves: [Pattern; 2],
    anchor: Point,
    bounds: Rect,
}
struct Roof {
    patch: Pattern,
    offset: Point,
    anchor: Point,
    bounds: Rect,
    title: Rect,
    colour: [u8; 3],
}
pub(super) struct Fragments {
    bases: VecDeque<Base>,
    hud: Pattern,
    dialogue_top: Pattern,
    dialogue_left: Pattern,
    roofs: Vec<Roof>,
}
fn exposed(bounds: Rect, occlusion: &[Rect]) -> Option<Rect> {
    let good = |p: &Rect| p[2] - p[0] >= 12 && p[3] - p[1] >= 10;
    let [l, t, r, b] = bounds;
    let mut pieces = vec![[l.max(0), t.max(0), r.min(1920), b.min(1080)]];
    for &[x, y, u, v] in occlusion {
        let mut next = Vec::new();
        for [l, t, r, b] in pieces {
            if u <= l || x >= r || v <= t || y >= b {
                next.push([l, t, r, b]);
                continue;
            }
            next.extend(
                [
                    [l, t, r.min(x), b],
                    [l.max(u), t, r, b],
                    [l, t, r, b.min(y)],
                    [l, t.max(v), r, b],
                ]
                .into_iter()
                .filter(good),
            );
        }
        pieces = next;
    }
    pieces
        .into_iter()
        .filter(good)
        .max_by_key(|[l, t, r, b]| (r - l) * (b - t))
}
fn title(
    f: &Rgba,
    occlusion: &[Rect],
    mut stall: Stall,
    box_: Rect,
    colour: [u8; 3],
    targets: &mut Vec<Stall>,
) {
    let (ax, ay) = stall.anchor;
    if ay < 1065
        && !(stall.house && stall.bounds[2] >= 1920)
        && !occlusion
            .iter()
            .any(|&[l, t, r, b]| l <= ax && ax < r && t <= ay + 14 && ay < b)
    {
        return;
    }
    let Some([l, t, r, b]) = exposed(box_, occlusion) else {
        return;
    };
    let mut count = 0;
    for y in t..b {
        for x in l..r {
            let (red, green, blue) = f.rgb(x as usize, y as usize);
            if red
                .abs_diff(colour[0])
                .max(green.abs_diff(colour[1]))
                .max(blue.abs_diff(colour[2]))
                < 30
            {
                count += 1;
            }
        }
    }
    if count * 100 < 62 * (r - l) * (b - t) {
        return;
    }
    stall.click = ((l + r) / 2, (t + b) / 2);
    stall.position = stall.click;
    stall.region = [l, t, r, b];
    stall.bounds = rect((0, 0), stall.bounds);
    add(targets, stall);
}
fn shift((x, y): Point, [l, t, r, b]: Rect) -> Rect {
    [x + l, y + t, x + r, y + b]
}

impl Fragments {
    pub fn new() -> Result<Self> {
        let mut roofs = Vec::new();
        for (top, right, dx, anchor, bounds, title, colour) in [
            (
                asset!("partial_yellow_roof_1920").as_slice(),
                asset!("partial_yellow_roof_right_1920").as_slice(),
                95,
                (-50, 104),
                [-84, 1, 131, 223],
                [-49, 48, 92, 86],
                [255, 247, 221],
            ),
            (
                asset!("partial_pink_roof_1920").as_slice(),
                asset!("partial_pink_roof_right_1920").as_slice(),
                90,
                (-36, 104),
                [-77, 1, 124, 223],
                [-45, 48, 95, 86],
                [255, 238, 255],
            ),
            (
                asset!("partial_beige_roof_1920").as_slice(),
                asset!("partial_beige_roof_right_1920").as_slice(),
                90,
                (-42, 103),
                [-76, 0, 124, 222],
                [-45, 48, 94, 86],
                [255, 247, 221],
            ),
        ] {
            let mut include = |p, offset| {
                roofs.push(Roof {
                    patch: Pattern::new(p),
                    offset,
                    anchor,
                    bounds,
                    title,
                    colour,
                })
            };
            include(Patch::new(top)?.crop(16, 5, 16, 15), (16, 5));
            include(Patch::new(right)?, (dx, 30));
            if colour == [255, 238, 255] {
                include(
                    Patch::new(asset!("partial_pink_roof_left_1920"))?,
                    (-77, 30),
                );
            }
        }
        let skip = |p: Patch| Pattern::new(p.crop(0, 2, p.w, p.h - 2));
        Ok(Self {
            bases: VecDeque::new(),
            roofs,
            hud: Pattern::new(Patch::new(asset!("hud_controls_1920"))?),
            dialogue_top: skip(Patch::new(asset!("partial_dialogue_top_1920"))?),
            dialogue_left: skip(Patch::new(asset!("partial_dialogue_left_1920"))?),
        })
    }
    pub fn inspect(
        &mut self,
        f: &Rgba,
        complete: usize,
        resized: bool,
        learn: bool,
        out: &mut Vec<Stall>,
    ) {
        let cover: Vec<_> = self
            .hud
            .hits(f, [0, 900, 1920, 1080], 0.97)
            .into_iter()
            .map(|(x, y)| [(x - 781).max(0), y - 4, (x + 338).min(1920), 1080])
            .collect();
        let band = [0, 780, 1920, 1080];
        for (x, py) in self.dialogue_top.hits(f, band, 0.90) {
            if self.dialogue_left.score(f, x, py) < 0.94 {
                continue;
            }
            let y = py - 2;
            let stall = Stall::new(
                (x + 22, y + 64),
                [x + 1, y - 1, x + 158, y + 80],
                (0, 0),
                false,
                false,
                true,
            );
            title(
                f,
                &cover,
                stall,
                [x + 7, y + 8, x + 146, y + 46],
                [238, 238, 255],
                out,
            );
        }
        for roof in &self.roofs {
            for (px, py) in roof.patch.hits(f, band, 0.93) {
                let origin = (px - roof.offset.0, py - roof.offset.1);
                let anchor = (origin.0 + roof.anchor.0, origin.1 + roof.anchor.1);
                let stall = Stall::new(
                    anchor,
                    shift(origin, roof.bounds),
                    (0, 0),
                    true,
                    false,
                    true,
                );
                title(
                    f,
                    &cover,
                    stall,
                    shift(origin, roof.title),
                    roof.colour,
                    out,
                );
            }
        }
        for i in 0..complete {
            let s = out[i];
            let [l, t, r, b] = s.bounds;
            if !s.house || s.blocked || t < 20 || !(190..=225).contains(&(r - l)) {
                continue;
            }
            if l >= 1 && r < 1918 && b < 1078 {
                let x = r - 23;
                let y = s.anchor.1 - 52;
                if let Some(p) = Patch::from_frame(f, x, y, 12, 67).filter(Patch::textured) {
                    let side = Pattern::new(p);
                    for (_, py) in side.hits(f, [0, 240, 12, 980], 0.96) {
                        if s.anchor.0 >= x
                            || Pattern::new(side.patch.crop(0, 0, 12, 33)).score(f, 0, py) < 0.94
                            || Pattern::new(side.patch.crop(0, 33, 12, 34)).score(f, 0, py + 33)
                                < 0.94
                        {
                            continue;
                        }
                        let anchor = (s.anchor.0 - x, s.anchor.1 + py - y);
                        add(
                            out,
                            Stall::new(
                                anchor,
                                rect((-x, py - y), s.bounds),
                                (6, py + 20),
                                true,
                                false,
                                true,
                            )
                            .area([2, py + 8, 10, py + 32]),
                        );
                    }
                }
            }
            if !learn || b >= 1075 {
                continue;
            }
            let (x, y) = (l + 40, b - 25);
            let w = (r - l - 80) as usize;
            let Some(p) = Patch::from_frame(f, x, y, w, 24).filter(Patch::textured) else {
                continue;
            };
            if self
                .bases
                .iter()
                .any(|old| old.pattern.patch.w == w && old.pattern.score(f, x, y) > 0.99)
            {
                continue;
            }
            let halves = [
                Pattern::new(p.crop(0, 0, 64, 24)),
                Pattern::new(p.crop(w - 64, 0, 64, 24)),
            ];
            self.bases.push_back(Base {
                pattern: Pattern::new(p),
                halves,
                anchor: (s.anchor.0 - x, s.anchor.1 - y),
                bounds: shift((-x, -y), s.bounds),
            });
            if self.bases.len() > 16 {
                self.bases.pop_front();
            }
        }
        for sample in &self.bases {
            for (pattern, dx, partial) in [
                (&sample.pattern, 0, false),
                (&sample.halves[0], 0, true),
                (&sample.halves[1], sample.pattern.patch.w as i32 - 64, true),
            ] {
                let limit = if partial && !resized { 0.96 } else { 0.94 };
                for (px, y) in pattern.hits(f, [0, 0, 1920, 240], limit) {
                    let x = px - dx;
                    let anchor = (x + sample.anchor.0, y + sample.anchor.1);
                    if anchor.1 >= 60 || (x < 210 && y < 220) {
                        continue;
                    }
                    if partial
                        && [
                            (0, 0, 32, 24, 0.94),
                            (32, 0, 32, 24, 0.94),
                            (0, 0, 64, 5, 0.90),
                            (0, 19, 64, 5, 0.90),
                        ]
                        .iter()
                        .any(|&(a, b, w, h, min)| {
                            Pattern::new(pattern.patch.crop(a, b, w, h)).score(
                                f,
                                px + a as i32,
                                y + b as i32,
                            ) < min
                        })
                    {
                        continue;
                    }
                    let bounds = rect((x, y), sample.bounds);
                    let center = (bounds[0] + bounds[2]) as f64 / 2.;
                    let exclusion = f64::from(bounds[2] - bounds[0]) * 0.22;
                    let left = px + 5;
                    let right = px + pattern.patch.w as i32 - 5;
                    let Some((a, b)) = [
                        (left, right.min((center - exclusion).floor() as i32)),
                        (left.max((center + exclusion).ceil() as i32), right),
                    ]
                    .into_iter()
                    .find(|(a, b)| b - a >= 3) else {
                        continue;
                    };
                    let mut stall =
                        Stall::new(anchor, bounds, ((a + b) / 2, y + 12), true, false, true)
                            .area([a, y + 5, b, y + 19]);
                    stall.base = true;
                    stall.position = ((left + right) / 2, y + 12);
                    add(out, stall);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hud_occlusion_never_becomes_a_click() {
        assert_eq!(
            exposed([10, 40, 40, 80], &[[0, 60, 90, 89]]),
            Some([10, 40, 40, 60])
        );
        assert_eq!(exposed([10, 40, 40, 80], &[[0, 41, 90, 89]]), None);
    }
}
