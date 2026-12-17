//! Ordinary scanner targets. Reproduce the original collector's independent
//! coin, status, and exposed-fragment passes. Trading keeps its own narrower
//! detector and confirmation path.
use super::{
    preparing,
    stall_match::{self, Pattern},
    Patch, Point, Result, Rgba, Vision,
};
type Rect = [i32; 4];
const FRAME: [usize; 4] = [0, 0, 1920, 1080];
#[path = "stall_fragments.rs"]
mod fragments;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Stall {
    pub click: Point,
    // Queue distance uses the original sign centre. Pointer placement uses
    // the verified, half-open rectangle and never changes visit identity.
    position: Point,
    pub region: Rect,
    pub base: bool,
    anchor: Point,
    bounds: Rect,
    house: bool,
    pub blocked: bool,
    single: bool,
    crowded: bool,
    coin: bool,
}
impl Stall {
    fn new(
        anchor: Point,
        bounds: Rect,
        click: Point,
        house: bool,
        blocked: bool,
        single: bool,
    ) -> Self {
        Self {
            anchor,
            bounds,
            click,
            position: click,
            region: [click.0, click.1, click.0 + 1, click.1 + 1],
            base: false,
            house,
            blocked,
            single,
            crowded: false,
            coin: false,
        }
    }
    fn area(mut self, region: Rect) -> Self {
        self.region = region;
        self
    }
    fn map_to_client(&mut self, (width, height): Point) {
        let (sx, sy) = (f64::from(width) / 1920., f64::from(height) / 1080.);
        let x = |v: i32| (f64::from(v) * sx).round_ties_even() as i32;
        let y = |v: i32| (f64::from(v) * sy).round_ties_even() as i32;
        let scale = |[l, t, r, b]: Rect| [x(l), y(t), x(r), y(b)];
        self.position = (x(self.position.0), y(self.position.1));
        self.region = scale(self.region);
        if self.base {
            // Exclude the owner's hitbox in physical pixels, after rounding
            // both the stall and the visible strip into client coordinates.
            let [l, _, r, _] = scale(self.bounds);
            let [left, top, right, bottom] = self.region;
            let center = f64::from(l + r) / 2.;
            let exclusion = f64::from(r - l) * 0.22;
            self.region = [
                [
                    left,
                    top,
                    right.min((center - exclusion).floor() as i32),
                    bottom,
                ],
                [
                    left.max((center + exclusion).ceil() as i32),
                    top,
                    right,
                    bottom,
                ],
            ]
            .into_iter()
            .find(|&[a, t, b, u]| b - a >= 3 && u > t)
            .unwrap_or_default();
        } else if self.coin {
            let [l, t, r, b] = scale(self.bounds);
            let (ax, ay) = (x(self.anchor.0), y(self.anchor.1));
            let title = [
                l.max(1).max(ax + x(20)),
                t.max(1).max(ay - y(36)),
                r.min(width - 1).min(ax + x(110)),
                b.min(height - 1).min(ay - y(20)),
            ];
            if self.house
                && f64::from(title[2] - title[0]) >= 12. * sx
                && f64::from(title[3] - title[1]) >= 12. * sy
            {
                self.region = title;
            } else if !self.clipped() {
                let (cx, cy) = self.position;
                let (rx, ry) = if t <= 1 {
                    (3, 2)
                } else {
                    (3.max(x(14)), 2.max(y(8)))
                };
                self.region = [
                    l.max(cx - rx),
                    t.max(cy - ry),
                    r.min(cx + rx + 1),
                    b.min(cy + ry + 1),
                ];
            }
        }
        let [l, t, r, b] = self.region;
        self.region = [l.max(0), t.max(0), r.min(width), b.min(height)];
        self.click = (
            (self.region[0] + self.region[2]) / 2,
            (self.region[1] + self.region[3]) / 2,
        );
    }
    fn clipped(&self) -> bool {
        let [l, t, r, b] = self.bounds;
        l <= 1 || t <= 1 || r >= 1918 || b >= 1078
    }
    pub(super) fn matches(&self, other: &Self) -> bool {
        if self.house != other.house {
            return false;
        }
        let dx = self.anchor.0.abs_diff(other.anchor.0);
        let dy = self.anchor.1.abs_diff(other.anchor.1);
        if self.crowded || other.crowded {
            return dx < 12 && dy < 12;
        }
        if dx >= 22 || dy > 48 {
            return false;
        }
        let [l, t, r, b] = self.bounds;
        let [x, y, u, v] = other.bounds;
        let overlap = (r.min(u) - l.max(x)).max(0) * (b.min(v) - t.max(y)).max(0);
        let union = (r - l) * (b - t) + (u - x) * (v - y) - overlap;
        union > 0 && 4 * overlap >= union
    }
}
fn add(out: &mut Vec<Stall>, st: Stall) {
    if (1..1919).contains(&st.click.0)
        && (1..1079).contains(&st.click.1)
        && !out
            .iter()
            .any(|t| t.anchor.0.abs_diff(st.anchor.0) < 25 && t.anchor.1.abs_diff(st.anchor.1) < 25)
    {
        out.push(st);
    }
}
fn rect((x, y): Point, [l, t, r, b]: Rect) -> Rect {
    [
        (x + l).max(0),
        (y + t).max(0),
        (x + r).min(1919),
        (y + b).min(1079),
    ]
}
fn blocked(f: &Rgba, x: i32, y: i32, h: usize) -> bool {
    let mut mask = [0u64; 32];
    for (dy, row) in mask.iter_mut().enumerate().take(h - 1).skip(2) {
        let py = y + dy as i32;
        if !(0..f.height as i32).contains(&py) {
            continue;
        }
        for px in (x + 105).max(0)..(x + 160).min(f.width as i32) {
            let (r, g, b) = f.rgb(px as usize, py as usize);
            if r > 175 && g < 220 && r.saturating_sub(g) > 35 && r.saturating_sub(b) > 15 {
                *row |= 1 << (px - x - 105);
            }
        }
    }
    preparing(mask, false)
}
struct Coin {
    patch: Patch,
    offsets: Rect,
    threshold: f64,
    house: bool,
}
impl Coin {
    fn inspect(
        &self,
        f: &Rgba,
        source: &Rgba,
        offset: Point,
        controls: &[Control],
        out: &mut Vec<Stall>,
    ) {
        let p = &self.patch;
        let mut hits = p.coin_hits(source);
        hits.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
        for ((u, v), score) in hits {
            let anchor = (u + offset.0, v + offset.1);
            let (ax, ay) = anchor;
            let (x, y) = (ax - p.w as i32 / 2, ay - p.h as i32 / 2);
            if score < self.threshold {
                let strip = [
                    (x + 80) as usize,
                    (y - 4).max(0) as usize,
                    (x + 190) as usize,
                    (y + 36) as usize,
                ];
                if !self.house
                    || !controls
                        .iter()
                        .any(|c| !c.lower.hits(f, strip, 0.93).is_empty())
                {
                    continue;
                }
            }
            let bounds = rect((x, y), self.offsets);
            let [l, t, r, b] = bounds;
            let click = if l <= 1 || t <= 1 || r >= 1918 || b >= 1078 {
                anchor
            } else {
                ((l + r) / 2, (t + b) / 2)
            };
            let mut s = Stall::new(
                anchor,
                bounds,
                click,
                self.house,
                blocked(f, x, y, p.h),
                x + 160 > 1920,
            );
            s.region = [x, y, x + p.w as i32, y + p.h as i32];
            s.coin = true;
            add(out, s);
        }
    }
}
struct Control {
    full: Pattern,
    top: Pattern,
    border: Pattern,
    lower: Pattern,
    inner: Pattern,
    narrow: Pattern,
    dx: i32,
    coin: usize,
}
impl Control {
    fn new(bytes: &[u8], dx: i32, coin: usize) -> Result<Self> {
        let p = Patch::new(bytes)?;
        let w = if coin == 0 { p.w } else { 28 };
        let h = p.h;
        let header = if coin == 0 { 20 } else { 18 };
        Ok(Self {
            top: Pattern::new(p.crop(0, 0, w, header)),
            border: Pattern::new(p.crop(22, 0, w - 22, h)),
            lower: Pattern::new(if coin == 0 {
                p.crop(0, h - 6, w, 6)
            } else {
                p.crop(0, 18, w, h - 18)
            }),
            inner: Pattern::new(p.crop(2, 2, w - 4, h - 4)),
            narrow: Pattern::new(p.crop(22, 2, 4, h - 4)),
            full: Pattern::new(p.crop(0, 0, w, h)),
            dx,
            coin,
        })
    }
    fn inspect(
        &self,
        f: &Rgba,
        coins: &[Coin],
        resized: bool,
        frame: [usize; 4],
        out: &mut Vec<Stall>,
    ) {
        let (w, h) = (self.full.patch.w, self.full.patch.h);
        let dialogue = self.coin == 0;
        let mut peaks = self.top.hits(f, frame, 0.93);
        if !dialogue {
            if resized {
                peaks.extend(
                    self.narrow
                        .hits(f, frame, 0.94)
                        .into_iter()
                        .map(|(x, y)| (x - 22, y - 2)),
                );
            } else {
                peaks.extend(
                    self.full
                        .hits(f, [0, 0, self.dx as usize + w, f.height], 0.94),
                );
            }
        }
        let coin = &coins[self.coin];
        for (px, py) in peaks {
            let mut best = None;
            for y in (py - 2).max(0)..=(py + 2).min(1080 - h as i32) {
                let delta = if dialogue { 2 } else { 3 };
                for x in (px - delta).max(0)..=(px + delta).min(1920 - w as i32) {
                    let mut top = self.top.score(f, x, y);
                    let border = if dialogue {
                        self.lower.score(f, x, y + h as i32 - 6)
                    } else if resized {
                        self.narrow.score(f, x + 22, y + 2)
                    } else {
                        self.border.score(f, x + 22, y)
                    };
                    if border < 0.94 || (dialogue && top < 0.93) {
                        continue;
                    }
                    let cy = y + if dialogue { 20 } else { 18 };
                    let closed = blocked(f, x - self.dx, cy, coin.patch.h);
                    let scaled = resized && !dialogue;
                    let full = if scaled {
                        let mut error = 0usize;
                        for yy in 2..16 {
                            for xx in 2..26 {
                                let (r, g, b) = f.rgb(x as usize + xx, y as usize + yy);
                                let c = self.full.patch.rgb[yy * w + xx];
                                error += usize::from(r.abs_diff(c[0]))
                                    + usize::from(g.abs_diff(c[1]))
                                    + usize::from(b.abs_diff(c[2]));
                            }
                        }
                        if error > 18 * 14 * 24 * 3 {
                            continue;
                        }
                        self.inner.score(f, x + 2, y + 2)
                    } else {
                        self.full.score(f, x, y)
                    };
                    if !scaled && !dialogue && top < 0.93 {
                        let lower = self.lower.score(f, x, y + 18);
                        if x >= self.dx || full < 0.94 || lower < 0.96 {
                            continue;
                        }
                        top = lower;
                    }
                    if !closed && full < (if scaled { 0.91 } else { 0.94 }) {
                        continue;
                    }
                    let score = top.min(border).min(if closed { 1. } else { full });
                    let entry = (score, x, y, closed);
                    if best.is_none_or(|b| entry > b) {
                        best = Some(entry);
                    }
                }
            }
            if let Some((_, x, y, closed)) = best {
                if dialogue {
                    add(
                        out,
                        Stall::new(
                            (x - 100, y + 32),
                            rect((x, y), [-121, -33, 36, 48]),
                            (x + (w as i32 - 3) / 2, y + 10),
                            false,
                            closed,
                            false,
                        )
                        .area([x, y + 2, x + w as i32 - 3, y + 18]),
                    );
                } else {
                    let origin = (x - self.dx, y + 18);
                    add(
                        out,
                        Stall::new(
                            (
                                origin.0 + coin.patch.w as i32 / 2,
                                origin.1 + coin.patch.h as i32 / 2,
                            ),
                            rect(origin, coin.offsets),
                            (x + 13, y + 9),
                            true,
                            closed,
                            false,
                        )
                        .area([x + 2, y + 2, x + 24, y + 16]),
                    );
                }
            }
        }
        if dialogue || resized || frame != FRAME {
            return;
        }
        // Fractional camera offsets change the sharp control border near the
        // left viewport edge. Only the three independent blurred strips may
        // recover a missing coin here, as in _right_edge_houses.
        let screen = blur(Patch::from_frame(f, 0, 0, self.dx as usize + w, 1080).unwrap());
        let screen_width = screen.w;
        let data: Vec<_> = screen
            .rgb
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect();
        let area = Rgba::new(&data, screen_width, 1080).expect("blurred strip dimensions");
        let pattern = blur(self.full.patch.crop(0, 0, w, h));
        for (ix, iy) in Pattern::new(pattern.crop(1, 1, w - 2, h - 2)).hits(&area, FRAME, 0.96) {
            let (x, y) = (ix - 1, iy - 1);
            if x < 0 || x >= self.dx || y < 0 || y + h as i32 > 1080 {
                continue;
            }
            if [
                (1, 1, w - 2, 17, 0.97),
                (22, 1, w - 23, h - 2, 0.97),
                (1, 18, w - 2, h - 19, 0.95),
            ]
            .iter()
            .any(|&(a, b, u, v, min)| {
                Pattern::new(pattern.crop(a, b, u, v)).score(&area, x + a as i32, y + b as i32)
                    < min
            }) {
                continue;
            }
            let origin = (x - self.dx, y + 18);
            add(
                out,
                Stall::new(
                    (
                        origin.0 + coin.patch.w as i32 / 2,
                        origin.1 + coin.patch.h as i32 / 2,
                    ),
                    rect(origin, coin.offsets),
                    (x + 13, y + 9),
                    true,
                    blocked(f, origin.0, origin.1, coin.patch.h),
                    true,
                )
                .area([x + 2, y + 2, x + 24, y + 16]),
            );
        }
        // A post at the literal left viewport edge: require both control
        // halves and the surviving right border independently.
        for cut in 1..=w - 15 {
            let width = w - cut;
            let strip = Pattern::new(self.full.patch.crop(cut, 0, width, h));
            for (_, y) in strip.hits(f, [0, 0, width, 1080], 0.97) {
                if self.border.score(f, 22 - cut as i32, y) < 0.97
                    || Pattern::new(strip.patch.crop(0, 0, width, 18)).score(f, 0, y) < 0.96
                    || Pattern::new(strip.patch.crop(0, 18, width, h - 18)).score(f, 0, y + 18)
                        < 0.96
                {
                    continue;
                }
                let origin = (-(cut as i32) - self.dx, y + 18);
                add(
                    out,
                    Stall::new(
                        (
                            origin.0 + coin.patch.w as i32 / 2,
                            origin.1 + coin.patch.h as i32 / 2,
                        ),
                        rect(origin, coin.offsets),
                        ((width as i32 - 1) / 2, y + 9),
                        true,
                        false,
                        true,
                    )
                    .area([1, y + 2, width as i32 - 2, y + 16]),
                );
            }
        }
    }
}

fn blur(mut p: Patch) -> Patch {
    let mut tmp = vec![[0u16; 3]; p.rgb.len()];
    for y in 0..p.h {
        for x in 0..p.w {
            let i = y * p.w + x;
            let l = if x == 0 { i + 1 } else { i - 1 };
            let r = if x + 1 == p.w { i - 1 } else { i + 1 };
            tmp[i] = std::array::from_fn(|k| {
                u16::from(p.rgb[l][k]) + 2 * u16::from(p.rgb[i][k]) + u16::from(p.rgb[r][k])
            });
        }
    }
    for y in 0..p.h {
        for x in 0..p.w {
            let i = y * p.w + x;
            let t = if y == 0 { i + p.w } else { i - p.w };
            let b = if y + 1 == p.h { i - p.w } else { i + p.w };
            p.rgb[i] =
                std::array::from_fn(|k| ((tmp[t][k] + 2 * tmp[i][k] + tmp[b][k] + 8) >> 4) as u8);
        }
    }
    Patch::from_pixels(p.w, p.h, p.rgb)
}
pub(super) struct Detector {
    size: Point,
    coins: Vec<Coin>,
    houses: [Control; 3],
    dialogue: Control,
    partial: fragments::Fragments,
}
impl Detector {
    pub fn set_size(&mut self, size: Point) -> Result<()> {
        super::check_size(size, false)?;
        // Learned base templates are always in reference pixels.
        self.size = size;
        Ok(())
    }
    pub fn for_client(size: Point) -> Result<Self> {
        super::check_size(size, false)?;
        let mut coins = Vec::new();
        let templates = Vision::coin_images()
            .into_iter()
            .map(Patch::new)
            .collect::<Result<Vec<_>>>()?;
        for (index, cut, threshold, offsets) in [
            (0, 0, 0.90, [-3, -53, 154, 28]),
            (1, 0, 0.88, [-17, -89, 184, 133]),
            (2, 0, 0.90, [-9, -89, 206, 133]),
            (3, 0, 0.90, [-9, -89, 188, 133]),
            (4, 0, 0.88, [-12, -88, 210, 140]),
            (1, 8, 0.94, [-25, -89, 176, 133]),
            (5, 0, 0.94, [-9, -89, 206, 133]),
            (6, 0, 0.94, [-33, -89, 168, 133]),
            (0, 2, 0.94, [-5, -53, 152, 28]),
            (1, 12, 0.96, [-29, -89, 172, 133]),
        ] {
            let p = &templates[index];
            coins.push(Coin {
                patch: p.crop(cut, 0, p.w - cut, p.h),
                offsets,
                threshold,
                house: index != 0,
            });
        }
        Ok(Self {
            size,
            coins,
            houses: [
                Control::new(asset!("house_pink_right_status_1920"), 126, 1)?,
                Control::new(asset!("house_yellow_right_status_1920"), 140, 6)?,
                Control::new(asset!("house_beige_right_status_1920"), 138, 4)?,
            ],
            dialogue: Control::new(asset!("dialogue_right_status_1920"), 118, 0)?,
            partial: fragments::Fragments::new()?,
        })
    }
    // At 1366x768 the thin right border can land between reference rows.
    // Check two more sampling phases, equivalent to shifting the native
    // image up one or down two rows and undoing the rounded displacement.
    // Keep original hits (including preparing stalls) authoritative.
    fn native_houses(&self, raw: &Rgba, out: &mut Vec<Stall>) -> Result<()> {
        let phase = |dy| -> Result<Vec<Stall>> {
            let pixels = stall_match::reference(raw, dy);
            let frame = Rgba::new(&pixels, 1920, 1080)?;
            let mut hits = Vec::new();
            for c in &self.houses {
                c.inspect(&frame, &self.coins, true, FRAME, &mut hits);
            }
            Ok(hits)
        };
        let scale = raw.height as f64 / 1080.;
        let first = phase(1. - scale)?;
        if first.iter().any(|p| Self::missing_house(out, p)) {
            let second = phase(3. * scale - 2.)?;
            Self::merge_native_houses(out, &first, &second);
        }
        Ok(())
    }
    fn missing_house(out: &[Stall], p: &Stall) -> bool {
        p.house
            && !p.blocked
            && p.bounds[1] > 0
            && p.bounds[3] < 1079
            && !out.iter().any(|q| {
                q.matches(p)
                    || (p.anchor.0.abs_diff(q.anchor.0) < 25
                        && p.anchor.1.abs_diff(q.anchor.1) < 25)
            })
    }
    fn merge_native_houses(out: &mut Vec<Stall>, first: &[Stall], second: &[Stall]) {
        for &p in first {
            if Self::missing_house(out, &p)
                && second.iter().any(|q| {
                    q.house
                        && !q.blocked
                        && q.anchor.0.abs_diff(p.anchor.0) <= 2
                        && q.anchor.1.abs_diff(p.anchor.1) <= 2
                        && q.click.0.abs_diff(p.click.0) <= 2
                        && q.click.1.abs_diff(p.click.1) <= 2
                })
            {
                add(out, p);
            }
        }
    }
    pub fn inspect(&mut self, raw: &Rgba, learn: bool) -> Result<Vec<Stall>> {
        self.inspect_for(raw, learn, None)
    }
    fn inspect_for(
        &mut self,
        raw: &Rgba,
        learn: bool,
        expected: Option<Stall>,
    ) -> Result<Vec<Stall>> {
        let resized = self.size != super::FULL;
        let data;
        let reference;
        let f = if self.size == super::NATIVE {
            data = stall_match::reference(raw, 0.);
            reference = Rgba::new(&data, 1920, 1080)?;
            &reference
        } else if (raw.width, raw.height) == (1920, 1080) {
            raw
        } else {
            return Err("不支持的扫描尺寸".into());
        };
        let mut out = Vec::new();
        // Independent template passes share one immutable frame. Preserve
        // template order when merging, then learn fragments from coins only.
        let coins = &self.coins;
        let houses = &self.houses;
        let (groups, controls) = std::thread::scope(|scope| -> Result<_> {
            let workers: Vec<_> = coins
                .chunks(coins.len().div_ceil(4))
                .map(|chunk| {
                    scope.spawn(move || {
                        let mut group = Vec::new();
                        for c in chunk {
                            let mut hits = Vec::new();
                            c.inspect(f, f, (0, 0), houses, &mut hits);
                            group.extend(hits);
                        }
                        group
                    })
                })
                .collect();
            let mut controls = Vec::new();
            for c in houses {
                c.inspect(f, coins, resized, FRAME, &mut controls);
            }
            self.dialogue
                .inspect(f, coins, resized, FRAME, &mut controls);
            let groups = workers
                .into_iter()
                .map(|w| w.join().map_err(|_| "摊位识别失败"))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok((groups, controls))
        })?;
        for p in groups.into_iter().flatten() {
            add(&mut out, p);
        }
        let complete = out.len();
        for p in controls {
            add(&mut out, p);
        }
        self.partial.inspect(f, complete, resized, learn, &mut out);
        // When rechecking one target, a fresh exact match already takes
        // precedence over both additional phases. They can only add houses.
        if self.size == super::NATIVE
            && expected.is_none_or(|s| {
                s.house
                    && !out
                        .iter()
                        .any(|p| p.house && p.anchor == s.anchor && p.bounds == s.bounds)
            })
        {
            self.native_houses(raw, &mut out)?;
        }
        let crowded: Vec<_> = out
            .iter()
            .enumerate()
            .map(|(i, p)| out.iter().enumerate().any(|(j, q)| i != j && p.matches(q)))
            .collect();
        for (p, c) in out.iter_mut().zip(crowded) {
            p.crowded = c;
        }
        out.sort_by_key(|p| (p.position.1.div_euclid(60), p.position.0));
        for p in &mut out {
            p.map_to_client(self.size);
        }
        out.retain(|p| p.region[0] < p.region[2] && p.region[1] < p.region[3]);
        Ok(out)
    }
    fn reacquire(&mut self, f: &Rgba, expected: Stall) -> Result<Option<Stall>> {
        let resized = self.size != super::FULL;
        if expected.coin || !expected.single {
            let pixels;
            let reference;
            let frame = if self.size == super::NATIVE {
                pixels = stall_match::reference(f, 0.);
                reference = Rgba::new(&pixels, 1920, 1080)?;
                &reference
            } else {
                f
            };
            let (x, y) = expected.anchor;
            let mut nearby = Vec::new();
            if expected.coin {
                let (dx, dy) = if expected.crowded { (11, 11) } else { (21, 48) };
                for coin in self.coins.iter().filter(|c| c.house == expected.house) {
                    let (w, h) = (coin.patch.w as i32, coin.patch.h as i32);
                    let (l, t) = ((x - w / 2 - dx).max(0), (y - h / 2 - dy).max(0));
                    let crop = frame.cut([
                        l as usize,
                        t as usize,
                        (x + w + dx).min(1920) as usize,
                        (y + h + dy).min(1080) as usize,
                    ]);
                    coin.inspect(frame, &crop.view(), (l, t), &self.houses, &mut nearby);
                }
            } else {
                // Locate the visible right-hand control, retaining the original
                // anchor and global geometry even along the viewport edges.
                let band = [
                    (x - 90).max(0) as usize,
                    (y - 125).max(0) as usize,
                    (x + 215).max(0) as usize,
                    (y + 100).max(0) as usize,
                ];
                if expected.house {
                    for c in &self.houses {
                        c.inspect(frame, &self.coins, resized, band, &mut nearby);
                    }
                } else {
                    self.dialogue
                        .inspect(frame, &self.coins, resized, band, &mut nearby);
                }
            }
            let mut matches = nearby.into_iter().filter(|p| p.matches(&expected));
            if let Some(mut one) = matches.next() {
                if matches.next().is_none() {
                    one.crowded = expected.crowded;
                    one.map_to_client(self.size);
                    return Ok(Some(one));
                }
            }
        }
        let all = self.inspect_for(f, false, Some(expected))?;
        let mut valid = all.into_iter().filter(|p| p.matches(&expected));
        Ok(valid.next().filter(|_| valid.next().is_none()))
    }
}

#[derive(Default)]
pub(super) struct Queue {
    pending: Vec<Stall>,
    attempts: Vec<(Stall, u8, bool)>,
    selected: Option<usize>,
    learned: bool,
}
impl Queue {
    // Exact (kind,x,y) wins over the non-transitive animation tolerance.
    // A sign between two former neighbours cannot inherit either record.
    fn record(&self, stall: Stall) -> Option<Option<usize>> {
        let mut exact = self
            .attempts
            .iter()
            .enumerate()
            .filter(|(_, r)| r.0.house == stall.house && r.0.position == stall.position);
        if let Some((i, _)) = exact.next() {
            if exact.next().is_none() {
                return Some(Some(i));
            }
        }
        let mut near = self
            .attempts
            .iter()
            .enumerate()
            .filter(|(_, r)| r.0.matches(&stall));
        let selected = near.next().map(|(i, _)| i);
        near.next().is_none().then_some(selected)
    }
    fn take(&mut self, seen: &[Point]) -> Option<Point> {
        let last = self.selected.map(|i| self.attempts[i].0.position);
        let (idx, existing) = self
            .pending
            .iter()
            .enumerate()
            .filter_map(|(i, &s)| {
                if s.blocked || seen.iter().any(|&p| super::close(p, s.click)) {
                    return None;
                }
                let existing = self.record(s)?;
                let tries = if let Some(k) = existing {
                    let (_, attempts, complete) = self.attempts[k];
                    if complete || attempts >= if s.single { 1 } else { 3 } {
                        return None;
                    }
                    attempts
                } else {
                    0
                };
                let distance = last.map_or(0, |(x, y)| {
                    (s.position.0 - x).pow(2) + (s.position.1 - y).pow(2)
                });
                Some((i, existing, (tries, distance)))
            })
            .min_by_key(|v| v.2)
            .map(|(idx, ex, _)| (idx, ex))?;
        let target = self.pending.remove(idx);
        let index = existing.unwrap_or_else(|| {
            self.attempts.push((target, 0, false));
            self.attempts.len() - 1
        });
        self.selected = Some(index);
        self.attempts[index].0 = target;
        self.attempts[index].1 += 1;
        Some(target.click)
    }
    pub fn next(
        &mut self,
        detector: &mut Detector,
        f: &Rgba,
        seen: &[Point],
    ) -> Result<(Option<Point>, bool)> {
        if let Some(p) = self.take(seen) {
            return Ok((Some(p), true));
        }
        // Re-checks are reads. Repeatedly training on a stationary frame
        // can evict the base that produced the selected edge fragment.
        self.pending = detector.inspect(f, !self.learned)?;
        self.learned |= self.pending.iter().any(|s| s.coin && s.house && !s.blocked);
        let signs = !self.pending.is_empty() || !self.attempts.is_empty();
        Ok((self.take(seen), signs))
    }
    pub fn selected(&self) -> Result<Stall> {
        Ok(self.attempts[self.selected.ok_or("缺少摊位定位")?].0)
    }
    pub fn defer(&mut self) {
        if let Some(i) = self.selected {
            self.attempts[i].1 = self.attempts[i].1.saturating_sub(1);
        }
        self.failed();
    }
    pub fn recheck(&mut self, detector: &mut Detector, f: &Rgba) -> Result<Option<Point>> {
        let i = self.selected.ok_or("缺少摊位定位")?;
        if let Some(s) = detector.reacquire(f, self.attempts[i].0)? {
            if s.blocked {
                self.defer();
                return Ok(None);
            }
            if s.region[0] >= s.region[2] || s.region[1] >= s.region[3] {
                self.failed();
                return Ok(None);
            }
            self.attempts[i].0 = s;
            Ok(Some(s.click))
        } else {
            self.pending.clear();
            Ok(None)
        }
    }
    pub fn failed(&mut self) {
        self.pending.clear();
    }
    pub fn complete(&mut self) {
        if let Some(i) = self.selected {
            self.attempts[i].2 = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn house(x: i32, y: i32, single: bool) -> Stall {
        Stall::new(
            (x, y),
            rect((x, y), [-40, -120, 150, 80]),
            (x + 65, y - 28),
            true,
            false,
            single,
        )
    }
    #[test]
    fn client_strip_uses_rounded_bounds_and_never_crosses_owner() {
        let mut base = Stall::new((750, 0), [733, 0, 934, 54], (833, 41), true, false, true)
            .area([778, 34, 889, 48]);
        base.base = true;
        let mut obscured = base.area([813, 34, 866, 48]);
        base.map_to_client((1600, 900));
        assert_eq!(base.region, [648, 28, 657, 40]);
        obscured.map_to_client((1600, 900));
        assert_eq!(obscured.region, [0; 4]);
    }
    #[test]
    fn native_house_requires_two_hits_and_respects_preparing() {
        let p = house(500, 400, false);
        let near = house(500, 401, false);
        let closed = Stall {
            blocked: true,
            ..near
        };
        let mut out = Vec::new();
        for second in [house(500, 405, false), closed] {
            Detector::merge_native_houses(&mut out, &[p], &[second]);
            assert!(out.is_empty());
        }
        out.push(closed);
        Detector::merge_native_houses(&mut out, &[p], &[near]);
        assert_eq!(out, [closed]);
        out.clear();
        Detector::merge_native_houses(&mut out, &[p], &[near]);
        Detector::merge_native_houses(&mut out, &[near], &[p]);
        assert_eq!(out, [p]);
    }
    #[test]
    fn queue_does_not_charge_preparing_or_pick_ambiguous_neighbours() {
        let mut q = Queue::default();
        let a = house(500, 400, true);
        let b = house(530, 400, true);
        q.pending.push(a);
        assert_eq!(q.take(&[]), Some(a.click));
        q.defer();
        q.pending.push(a);
        assert_eq!(q.take(&[]), Some(a.click));
        q.complete();
        q.pending.push(b);
        assert_eq!(q.take(&[]), Some(b.click));
        q.complete();
        let middle = house(515, 400, false);
        assert_eq!(q.record(middle), None);
        q.pending.push(middle);
        assert_eq!(q.take(&[]), None);
    }
    #[test]
    fn retries_are_per_stall_and_never_hide_unvisited_neighbours() {
        let mut q = Queue::default();
        let a = house(500, 350, false);
        let b = house(780, 350, false);
        q.pending = vec![a, b];
        assert_eq!(q.take(&[]), Some(a.click));
        q.failed();
        q.pending = vec![a, b];
        assert_eq!(q.take(&[]), Some(b.click));
        q.complete();
        assert_eq!(q.take(&[]), Some(a.click));
        q.failed();
        q.pending = vec![a, b];
        assert_eq!(q.take(&[]), Some(a.click));
        q.failed();
        q.pending = vec![a, b];
        assert_eq!(q.take(&[]), None);
    }
    #[test]
    fn clipped_once_and_strict_when_crowded() {
        let mut q = Queue::default();
        let a = house(60, 320, true);
        let mut b = house(60, 352, true);
        assert!(a.matches(&b));
        q.pending = vec![a];
        assert_eq!(q.take(&[]), Some(a.click));
        q.pending = vec![b];
        assert_eq!(q.take(&[]), None);
        b.crowded = true;
        assert!(!a.matches(&b));
        q.pending = vec![b];
        assert_eq!(q.take(&[]), Some(b.click));
    }
}
