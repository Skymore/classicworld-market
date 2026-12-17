//! Explicitly armed foreground-only scanner. No purchase controls. Detection
//! and decisions have no input side effects; the Win32 adapter is separate.
use crate::{
    scanner::{foreground, pixels},
    Result,
};
use market_core::reader::{channel::find_channel_menu, Rgba, Session};
use std::{
    io::Cursor,
    thread::sleep,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::ClientToScreen,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
#[path = "channel_retry.rs"]
mod channel_retry;
#[path = "checkout.rs"]
mod checkout;
#[path = "purchase.rs"]
mod purchase;
#[path = "scan_input.rs"]
pub(crate) mod scan_input;
#[cfg(test)]
#[path = "scan_sim.rs"]
pub(crate) mod simulation;
pub use scan_input::Target;
#[path = "scan_recovery.rs"]
mod recovery;
#[path = "scan_field.rs"]
mod scan_field;
#[path = "startup.rs"]
mod startup;
type Point = (i32, i32);
macro_rules! asset {
    ($name:literal) => {
        include_bytes!(concat!(
            "../../../scanner/tools/market_bot_templates/",
            $name,
            ".png"
        ))
    };
}
#[path = "scan_stalls.rs"]
mod scan_stalls;
#[path = "stall_match.rs"]
mod stall_match;
struct Patch {
    w: usize,
    h: usize,
    rgb: Vec<[u8; 3]>,
    anchors: [usize; 4],
}
impl Patch {
    fn new(bytes: &[u8]) -> Result<Self> {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info()?;
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf)?;
        let (w, h) = (info.width as usize, info.height as usize);
        let channels = info.color_type.samples();
        if channels < 3 || w < 4 || h < 4 {
            return Err("模板格式错误".into());
        }
        let rgb: Vec<_> = buf[..info.buffer_size()]
            .chunks_exact(channels)
            .map(|b| [b[0], b[1], b[2]])
            .collect();
        Ok(Self::from_pixels(w, h, rgb))
    }
    fn from_pixels(w: usize, h: usize, rgb: Vec<[u8; 3]>) -> Self {
        let brightness = |i: usize| rgb[i].iter().map(|x| *x as i32).sum::<i32>();
        let anchors = [
            (0..w * h).min_by_key(|i| brightness(*i)).unwrap(),
            (0..w * h).max_by_key(|i| brightness(*i)).unwrap(),
            w * h / 2 + w / 2,
            w * h / 3,
        ];
        Self { w, h, rgb, anchors }
    }
    // Scale the small reference patches once. Keep OCR and all actions in
    // actual client pixels, so a resized screenshot cannot shift a click.
    fn native(&self) -> Self {
        let w = (self.w * 1366 + 960) / 1920;
        let h = (self.h * 768 + 540) / 1080;
        let mut rgb = Vec::with_capacity(w * h);
        for j in 0..h {
            let y = (j as f64 + 0.5) * self.h as f64 / h as f64 - 0.5;
            for i in 0..w {
                let x = (i as f64 + 0.5) * self.w as f64 / w as f64 - 0.5;
                let pos = y as usize * self.w + x as usize;
                let row = |p: usize, k: usize| {
                    f64::from(self.rgb[p][k]) * (1. - x.fract())
                        + f64::from(self.rgb[p + 1][k]) * x.fract()
                };
                rgb.push(std::array::from_fn(|k| {
                    (row(pos, k) * (1. - y.fract()) + row(pos + self.w, k) * y.fract()).round()
                        as u8
                }));
            }
        }
        Self::from_pixels(w, h, rgb)
    }
    // Native sprites have sharper edges than the scaled reference. Compare
    // contrast, as in the original scanner, instead of requiring equal pixels.
    fn coins(&self, f: &Rgba) -> Vec<Point> {
        self.coin_hits(f).into_iter().map(|(p, _)| p).collect()
    }
    fn coin_hits(&self, f: &Rgba) -> Vec<(Point, f64)> {
        let mut hits = Vec::new();
        if f.width < self.w || f.height < self.h {
            return hits;
        }
        let anchor = (0..self.rgb.len())
            .filter(|i| {
                let (x, y) = (i % self.w, i / self.w);
                x > 0 && x + 1 < self.w && y > 0 && y + 1 < self.h
            })
            .max_by_key(|i| {
                [i - self.w, *i, i + self.w]
                    .into_iter()
                    .flat_map(|p| p - 1..=p + 1)
                    .map(|p| {
                        let [r, g, b] = self.rgb[p];
                        i32::from(r) + i32::from(g) - i32::from(b)
                    })
                    .sum::<i32>()
            })
            .unwrap();
        let ax = anchor % self.w;
        let ay = anchor / self.w;
        let energy = stall_match::Energy::new(self);
        // Reject unrelated yellow scenery before computing full correlation.
        let probes: [(usize, [u8; 3]); 32] = std::array::from_fn(|i| {
            let p = (i * 2 + 1) * self.rgb.len() / 64;
            ((p / self.w * f.width + p % self.w) * 4, self.rgb[p])
        });
        for y in 0..=f.height - self.h {
            'candidate: for x in 0..=f.width - self.w {
                let (r, g, b) = f.rgb(x + ax, y + ay);
                if r < 200 || g < 145 || b > 90 {
                    continue;
                }
                // Bound the expensive correlation pass even for large flat
                // yellow regions. A coin must have both a highlight and ink.
                for &i in &self.anchors[..2] {
                    let (xx, yy) = (x + i % self.w, y + i / self.w);
                    let dark = i == self.anchors[0];
                    if !(yy.saturating_sub(1)..=(yy + 1).min(f.height - 1)).any(|py| {
                        (xx.saturating_sub(1)..=(xx + 1).min(f.width - 1)).any(|px| {
                            let (r, g, b) = f.rgb(px, py);
                            let brightness = u16::from(r) + u16::from(g) + u16::from(b);
                            if dark {
                                brightness < 350
                            } else {
                                brightness > 480
                            }
                        })
                    }) {
                        continue 'candidate;
                    }
                }
                let first = (y * f.width + x) * 4;
                let mut error = 0;
                for &(off, c) in &probes {
                    let p = first + off;
                    error += u32::from(f.data[p].abs_diff(c[0]))
                        + u32::from(f.data[p + 1].abs_diff(c[1]))
                        + u32::from(f.data[p + 2].abs_diff(c[2]));
                    if error > 32 * 3 * 45 {
                        continue 'candidate;
                    }
                }
                let Some((corr, norm)) = energy.correlation(self, f, x, y) else {
                    continue;
                };
                if corr >= 0.88 * norm {
                    hits.push((
                        ((x + self.w / 2) as i32, (y + self.h / 2) as i32),
                        corr / norm,
                    ));
                    if hits.len() >= 80 {
                        return hits;
                    }
                }
            }
        }
        hits
    }
    fn locate(&self, f: &Rgba) -> Vec<Point> {
        let mut out = vec![];
        if f.width < self.w || f.height < self.h {
            return out;
        }
        let offsets = self
            .anchors
            .map(|i| 4 * (i / self.w * f.width + i % self.w));
        for y in 0..=f.height - self.h {
            'candidate: for x in 0..=f.width - self.w {
                let start = (y * f.width + x) * 4;
                for (j, off) in offsets.iter().enumerate() {
                    let c = self.rgb[self.anchors[j]];
                    if (0..3).any(|k| f.data[start + off + k].abs_diff(c[k]) > 21) {
                        continue 'candidate;
                    }
                }
                let mut error = 0;
                for (i, c) in self.rgb.iter().enumerate() {
                    let p = start + (i / self.w * f.width + i % self.w) * 4;
                    error += (0..3)
                        .map(|k| usize::from(f.data[p + k].abs_diff(c[k])))
                        .sum::<usize>();
                    if error > self.rgb.len() * 3 * 9 {
                        continue 'candidate;
                    }
                }
                out.push(((x + self.w / 2) as i32, (y + self.h / 2) as i32));
                if out.len() >= 80 {
                    return out;
                }
            }
        }
        out
    }
}
struct Vision {
    native: bool,
    coins: Vec<Patch>,
    leave: Patch,
    profile: Patch,
    owner: Patch,
}
fn close(a: Point, b: Point) -> bool {
    (a.0 - b.0).abs() < 25 && (a.1 - b.1).abs() < 26
}
impl Vision {
    fn coin_images() -> [&'static [u8]; 7] {
        [
            asset!("coin_dialogue_1920"),
            asset!("coin_house_pink_1920"),
            asset!("coin_house_yellow_1920"),
            asset!("coin_house_beige_1920"),
            asset!("coin_house_beige_lower_1920"),
            asset!("coin_house_yellow_variant_1920"),
            asset!("coin_house_beige_visible_1920"),
        ]
    }
    fn new(native: bool) -> Result<Self> {
        let images = Self::coin_images();
        let scaled = |bytes: &[u8]| -> Result<Patch> {
            let p = Patch::new(bytes)?;
            Ok(if native { p.native() } else { p })
        };
        Ok(Self {
            native,
            profile: scaled(asset!("character_actions_1920"))?,
            owner: scaled(asset!("owner"))?,
            coins: images.into_iter().map(scaled).collect::<Result<_>>()?,
            leave: if native {
                Patch::new(asset!("leave_store_native"))?
            } else {
                Patch::new(asset!("leave_store_1920"))?
            },
        })
    }
    fn detect(&self, f: &Rgba) -> (Vec<Point>, bool) {
        let dx = |n: i32| {
            if self.native {
                (n * 1366 + 960) / 1920
            } else {
                n
            }
        };
        let dy = |n: i32| {
            if self.native {
                (n * 768 + 540) / 1080
            } else {
                n
            }
        };
        let mut signs = false;
        let mut targets = vec![];
        let mut houses = vec![];
        for (i, pat) in self.coins.iter().enumerate() {
            let hits = pat.coins(f);
            for (ax, ay) in hits {
                let x = ax - pat.w as i32 / 2;
                let y = ay - pat.h as i32 / 2;
                if x + dx(160) >= f.width as i32 || y < dy(60) || ay > f.height as i32 - dy(95) {
                    continue;
                }
                signs = true;
                let mut mask = [0u64; 32];
                let left = dx(105);
                for (dy, row) in mask.iter_mut().enumerate().take(pat.h - 1).skip(2) {
                    for dx in left..dx(160) {
                        let (r, g, b) = f.rgb((x + dx) as usize, y as usize + dy);
                        if r > 175
                            && g < 220
                            && r.saturating_sub(g) > 35
                            && r.saturating_sub(b) > 15
                        {
                            *row |= 1 << (dx - left);
                        }
                    }
                }
                if preparing(mask, self.native) {
                    continue;
                }
                let p = if i == 0 {
                    (x + dx(75), y - dy(26))
                } else {
                    (ax + dx(65), ay - dy(28))
                };
                if !targets.iter().any(|t| close(*t, p)) {
                    targets.push(p);
                    if i != 0 {
                        houses.push((x, y, i));
                    }
                }
            }
        }
        self.add_bases(f, houses, &mut targets, dx, dy);
        targets.sort_unstable();
        (targets, signs)
    }
    fn add_bases(
        &self,
        f: &Rgba,
        houses: Vec<(i32, i32, usize)>,
        targets: &mut Vec<Point>,
        dx: impl Fn(i32) -> i32,
        dy: impl Fn(i32) -> i32,
    ) {
        // Only learn the visible plinth from complete houses in this frame.
        // Keep the click in its outer strip, clear of the owner's feet.
        if (f.width, f.height) == (1366, 768) || (f.width, f.height) == (1920, 1080) {
            let Ok(top) = Rgba::new(
                &f.data[..f.width * dy(240) as usize * 4],
                f.width,
                dy(240) as usize,
            ) else {
                return;
            };
            let mut seen = std::collections::HashSet::new();
            for (x, y, i) in houses {
                let (l, r, b) = match i {
                    1 => (17, 184, 133),
                    2 | 5 => (9, 206, 133),
                    3 => (9, 188, 133),
                    4 => (12, 210, 140),
                    6 => (33, 168, 133),
                    _ => continue,
                };
                let left = x - dx(l) + dx(40);
                let bottom = y + dy(b);
                let w = dx(r + l - 80) as usize;
                let h = dy(24) as usize;
                let sy = bottom - dy(25);
                if left < 0
                    || left as usize + w >= f.width
                    || bottom >= f.height as i32 - 5
                    || sy < 0
                    || y < dy(110)
                {
                    continue;
                }
                let mut samples = Vec::with_capacity(w * h);
                let mut dark = 0;
                let mut sum = 0.;
                let mut squares = 0.;
                for py in sy as usize..sy as usize + h {
                    for px in left as usize..left as usize + w {
                        let (r, g, b) = f.rgb(px, py);
                        let gray = (299. * r as f64 + 587. * g as f64 + 114. * b as f64) / 1000.;
                        if gray < 75. {
                            dark += 1;
                        }
                        sum += gray;
                        squares += gray * gray;
                        samples.push([r, g, b]);
                    }
                }
                let n = (w * h) as f64;
                if dark * 40 < w * h || squares / n - (sum / n).powi(2) < 24. * 24. {
                    continue;
                }
                // Limit matching work for repeated signs with the same artwork.
                if seen.len() >= 16
                    || !seen.insert((w, samples[w / 3], samples[w * h / 2], samples[w * h - 1]))
                {
                    continue;
                }
                let base = Patch::from_pixels(w, h, samples);
                for (mx, my) in base.locate(&top) {
                    let px = mx - w as i32 / 2;
                    let py = my - h as i32 / 2;
                    if px < dx(210) || py - dy(b - 25) + self.coins[i].h as i32 / 2 >= dy(60) {
                        continue;
                    }
                    let landing = (px + dx(9), my);
                    if !targets.iter().any(|t| close(*t, landing)) {
                        targets.push(landing);
                    }
                }
            }
        }
    }
    #[cfg(test)]
    fn stalls(&self, f: &Rgba) -> Vec<Point> {
        self.detect(f).0
    }
}
// The pink and gold sign borders also contain red pixels. Only reject a
// compact status marker, not an entire border or a neighbouring roof.
fn preparing(mut mask: [u64; 32], native: bool) -> bool {
    let span = if native { 7..=15 } else { 10..=20 };
    for y in 0..mask.len() {
        while mask[y] != 0 {
            let x = mask[y].trailing_zeros() as usize;
            let mut stack = vec![(x, y)];
            mask[y] &= !(1 << x);
            let (mut l, mut r, mut b, mut count) = (x, x, y, 0);
            while let Some((px, py)) = stack.pop() {
                l = l.min(px);
                r = r.max(px);
                b = b.max(py);
                count += 1;
                let neighbours = if px == 0 { 3 } else { 7u64 << (px - 1) };
                for ny in py.saturating_sub(1)..=(py + 1).min(mask.len() - 1) {
                    while mask[ny] & neighbours != 0 {
                        let nx = (mask[ny] & neighbours).trailing_zeros() as usize;
                        mask[ny] &= !(1 << nx);
                        stack.push((nx, ny));
                    }
                }
            }
            let (w, h) = (r + 1 - l, b + 1 - y);
            if span.contains(&w)
                && span.contains(&h)
                && w * 10 >= 7 * h
                && w * 10 <= 14 * h
                && count * 100 >= 15 * w * h
                && count * 100 <= 80 * w * h
            {
                return true;
            }
        }
    }
    false
}
fn menu(f: &Rgba) -> bool {
    // Same 8-connected colour test and crop as market_channel_vision.py
    // Sample only the menu crop in reference coordinates at either size.
    const X: usize = 1266;
    const Y: usize = 776;
    const W: usize = 1634 - X;
    const H: usize = 871 - Y;
    let mut mask = vec![false; W * H];
    for (i, v) in mask.iter_mut().enumerate() {
        let (r, g, b) = f.rgb((X + i % W) * f.width / 1920, (Y + i / W) * f.height / 1080);
        *v = r < 100 && g > 115 && b > 155 && b - r > 75;
    }
    let mut found = 0;
    recovery::components(mask, W, |left, top, w, h, area| {
        if left + w < W
            && top + h < H
            && (1268..=1459).contains(&(X + left))
            && (778..=820).contains(&(Y + top))
            && (87..=172).contains(&w)
            && (18..=48).contains(&h)
            && area * 100 >= w * h * 35
        {
            found += 1;
        }
        found > 1
    });
    found == 1
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Search,
    Opening(Point),
    Reading(Point),
    Closing(Point),
    Menu,
    Select,
    Confirm(u8, u8),
    Changing(u8),
    Verify(u8),
    Done,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Wait,
    Open(Point),
    Leave(Point),
    Scroll(Point),
    Key(u16),
    Done,
}
#[derive(Default)]
struct View {
    queued: bool,
    stalls: Vec<Point>,
    shop: bool,
    leave: Option<Point>,
    saved: bool,
    scroll: Option<Point>,
    menu: bool,
    channel: Option<(u8, Option<u8>, usize)>,
    room: Option<u8>,
}
struct Plan {
    phase: Phase,
    seen: Vec<Point>,
    candidate: Option<Point>,
    quiet: u8,
    cycle: bool,
    scrolls: u8,
    room: Option<u8>,
}
impl Plan {
    fn new(cycle: bool) -> Self {
        Self {
            phase: Phase::Search,
            seen: vec![],
            candidate: None,
            quiet: 0,
            cycle,
            scrolls: 0,
            room: None,
        }
    }
    fn closed(&mut self, p: Point) {
        self.seen.push(p);
        self.phase = Phase::Search;
    }
    fn save_visit(
        &self,
        queue: &mut scan_stalls::Queue,
        tour: &mut crate::priority::Navigation,
        size: Point,
    ) -> Result<bool> {
        tour.current.checkpoint(size, &self.seen)?;
        tour.save()?;
        queue.complete();
        crate::desktop::room_progress((tour.current.channel, tour.current.room), self.seen.len());
        Ok(crate::ui::scan_update_pending())
    }
    fn decide(&mut self, v: View) -> Result<Action> {
        use Phase::*;
        match self.phase {
            Search => {
                if v.shop || v.menu || v.channel.is_some() || v.leave.is_some() {
                    return Err("请先关闭商店或菜单".into());
                }
                let Some(room) = v.room.filter(|x| (1..=22).contains(x)) else {
                    return Ok(Action::Wait);
                };
                if self.room.is_some_and(|r| r != room) {
                    return Err("房间已改变".into());
                }
                self.room = Some(room);
                if let Some(t) = v
                    .stalls
                    .into_iter()
                    .find(|t| v.queued || !self.seen.iter().any(|s| close(*s, *t)))
                {
                    self.quiet = 0;
                    if self.candidate.replace(t).is_some_and(|p| close(t, p)) {
                        self.phase = Opening(t);
                        self.candidate = None;
                        return Ok(Action::Open(t));
                    }
                } else {
                    self.candidate = None;
                    self.quiet += 1;
                    if self.quiet >= 3 {
                        if self.cycle && !self.seen.is_empty() {
                            self.phase = Menu;
                            return Ok(Action::Key(VK_ESCAPE));
                        }
                        self.phase = Done;
                        return Ok(Action::Done);
                    }
                }
            }
            Opening(p) if v.shop => {
                self.phase = Reading(p);
                self.scrolls = 0;
            }
            Reading(p) => {
                if !v.shop {
                    return Err("商店意外关闭".into());
                }
                if let (true, Some(button)) = (v.saved, v.leave) {
                    self.phase = Closing(p);
                    return Ok(Action::Leave(button));
                }
                if let Some(at) = v.scroll {
                    if self.scrolls >= 12 {
                        return Err("商品列表末端未确认".into());
                    }
                    self.scrolls += 1;
                    return Ok(Action::Scroll(at));
                }
            }
            Closing(p) if !v.shop && v.leave.is_none() && !v.menu && v.channel.is_none() => {
                self.closed(p);
            }
            Menu | Select | Confirm(_, _) | Changing(_) | Verify(_)
                if v.shop
                    || v.leave.is_some()
                    || v.room.is_some_and(|room| Some(room) != self.room) =>
            {
                return Err("切换频道时画面发生变化".into())
            }
            Menu if v.menu && v.channel.is_none() => {
                self.phase = Select;
                return Ok(Action::Key(VK_RETURN));
            }
            Select => {
                if let Some((ch, None, n)) = v.channel {
                    if usize::from(ch) >= n || ch == u8::MAX {
                        return Err("已经是最后一个频道".into());
                    }
                    self.phase = Confirm(ch, ch + 1);
                    return Ok(Action::Key(VK_RIGHT));
                }
            }
            Confirm(old, target)
                if v.channel
                    .is_some_and(|(ch, pick, _)| ch == old && pick == Some(target)) =>
            {
                self.phase = Changing(target);
                return Ok(Action::Key(VK_RETURN));
            }
            Changing(target) if v.channel.is_none() && v.room == self.room => {
                self.quiet += 1;
                if self.quiet >= 7 {
                    self.phase = Verify(target);
                    return Ok(Action::Key(VK_ESCAPE));
                }
            }
            Verify(target) if v.menu && v.channel.is_none() => {
                self.phase = Confirm(0, target);
                return Ok(Action::Key(VK_RETURN));
            }
            Confirm(0, target)
                if v.channel
                    .is_some_and(|(c, p, _)| c == target && p.is_none()) =>
            {
                self.cycle = false;
                self.seen.clear();
                self.quiet = 0;
                self.phase = Search;
                return Ok(Action::Key(VK_ESCAPE));
            }
            Done => return Ok(Action::Done),
            _ => {}
        }
        Ok(Action::Wait)
    }
}

// Read the current channel once, send the horizontal sequence and require
// the final highlight before Enter. Only a fresh map entry proves success.
struct Change {
    old: u8,
    target: u8,
    epoch: u64,
    phase: Phase,
    at: Instant,
    retries_left: Option<u8>,
    resetting: bool,
    exhausted: bool,
    deferred: bool,
}
#[derive(Debug, PartialEq)]
enum ChangeStep {
    Wait,
    Arrows(u16, u8),
    UiExhausted,
    Key(u16),
    Accepted,
    Refused,
}
// The old room scanner can make one short horizontal correction on
// landing. Never use a menu key or a hard-coded binding in its place.
fn landing(keys: Option<[u8; 5]>, seed: u64) -> Option<(u8, u64)> {
    let [_, left, right, _, _] = keys?;
    let chance = f64::from(seed as u32) / 4294967296.;
    if chance >= 0.18 {
        return None;
    }
    let key = if seed & (1 << 32) == 0 { left } else { right };
    let u = (seed >> 33) as f64 / 2147483648.;
    let ms = if u < 0.25 {
        30. + (u * 80. * 20.).sqrt()
    } else {
        110. - ((1. - u) * 80. * 60.).sqrt()
    };
    (key != 0).then_some((key, ms.round() as u64))
}
#[test]
fn landing_requires_known_binding_and_never_jumps() {
    let keys = Some([50, 61, 62, 63, 64]);
    assert_eq!(landing(None, 0), None);
    assert_eq!(landing(keys, 0), Some((61, 30)));
    assert_eq!(landing(keys, (1u64 << 32) | (1u64 << 62)), Some((62, 50)));
    assert_eq!(landing(keys, u64::MAX), None);
    assert_eq!(landing(keys, u64::MAX ^ u32::MAX as u64), Some((62, 110)));
}
impl Change {
    fn new(old: u8, target: u8, epoch: u64) -> Self {
        Self {
            old,
            target,
            epoch,
            phase: Phase::Menu,
            at: Instant::now(),
            retries_left: None,
            resetting: false,
            exhausted: false,
            deferred: false,
        }
    }
    fn room(old: u8, target: u8, epoch: u64, recoverable: bool) -> Self {
        Self {
            retries_left: recoverable.then_some(2),
            ..Self::new(old, target, epoch)
        }
    }
    fn step(
        &mut self,
        v: &View,
        place: Option<(u8, u8)>,
        room: u8,
        epoch: u64,
        last: Option<Instant>,
    ) -> Result<ChangeStep> {
        use ChangeStep::*;
        if v.shop
            || v.leave.is_some()
            || v.room.is_some_and(|r| r != room)
            || place.is_some_and(|(_, r)| r != room)
        {
            return Err("换线时房间或窗口改变".into());
        }
        if matches!(self.phase, Phase::Changing(_)) {
            if place == Some((self.target, room))
                && epoch > self.epoch
                && v.channel.is_none()
                && !v.menu
            {
                return Ok(Accepted);
            }
            if epoch > self.epoch && place.is_some() && place != Some((self.target, room)) {
                return Err("报文确认了非目标频道".into());
            }
            if self.at.elapsed() > Duration::from_secs(3)
                && epoch == self.epoch
                && place == Some((self.old, room))
                && last.is_some_and(|t| t > self.at)
                && v.channel.is_none()
                && !v.menu
            {
                if self.deferred && self.retries_left.is_some_and(|n| n > 0) {
                    self.retries_left = self.retries_left.map(|n| n - 1);
                    self.resetting = true;
                    self.phase = Phase::Menu;
                    self.at = Instant::now();
                    return Ok(Wait);
                }
                return Ok(Refused);
            }
            if self.at.elapsed() > Duration::from_secs(15) {
                return Err("未能确认换线结果，已保留进度".into());
            }
            return Ok(Wait);
        }
        if epoch != self.epoch || place != Some((self.old, room)) {
            return Err("换线前连接变化".into());
        }
        if v.menu && v.channel.is_some() {
            return Err("无法确认当前换线菜单".into());
        }
        let Some(remaining) = self.retries_left else {
            if self.at.elapsed() > Duration::from_secs(15) {
                return Err("频道确认超时，保留进度".into());
            }
            return self.select(v);
        };
        if self.resetting {
            // Close a positively identified selector once. Wait for the
            // field to return before reopening, never press Return here.
            if self.at.elapsed() > Duration::from_secs(3) {
                return Err("频道菜单仍未关闭，已保留进度".into());
            }
            if v.menu
                || v.channel.is_some()
                || self.at.elapsed() < Duration::from_millis(200 * u64::from(2 - remaining))
            {
                return Ok(Wait);
            }
            self.at = Instant::now();
            self.resetting = false;
            return Ok(if self.exhausted {
                UiExhausted
            } else {
                Key(VK_ESCAPE)
            });
        }
        if self.selection_expired() {
            if v.channel.is_some_and(|(ch, _, _)| ch != self.old) {
                return Err("频道菜单和当前频道不一致".into());
            }
            self.exhausted = remaining == 0;
            if self.exhausted && !v.menu && v.channel.is_none() {
                return Ok(UiExhausted);
            }
            self.retries_left = Some(remaining.saturating_sub(1));
            self.resetting = true;
            self.phase = Phase::Menu;
            self.at = Instant::now();
            return Ok(if v.menu || v.channel.is_some() {
                Key(VK_ESCAPE)
            } else {
                Wait
            });
        }
        self.select(v)
    }
    fn selection_expired(&self) -> bool {
        self.at.elapsed()
            > if matches!(self.phase, Phase::Confirm(..)) {
                Duration::from_millis(450)
            } else {
                Duration::from_secs(2)
            }
    }
    fn select(&mut self, v: &View) -> Result<ChangeStep> {
        use ChangeStep::*;
        if self.phase == Phase::Menu && v.channel.is_some() && !v.menu {
            self.phase = Phase::Select;
        }
        if self.phase == Phase::Menu && v.menu && v.channel.is_none() {
            self.phase = Phase::Select;
            self.at = Instant::now();
            return Ok(Key(VK_RETURN));
        }
        if !matches!(self.phase, Phase::Select | Phase::Confirm(..)) {
            return Ok(Wait);
        }
        let Some((current, picked, n)) = v.channel else {
            return Ok(Wait);
        };
        if current != self.old || usize::from(self.target) > n || !(1..=40).contains(&current) {
            return Err("频道菜单和当前频道不一致".into());
        }
        let actual = picked.unwrap_or(current);
        if let Phase::Confirm(_, expected) = self.phase {
            if actual != expected {
                return Ok(Wait);
            }
        } else if picked.is_some() {
            return Err("频道菜单已有选择".into());
        }
        self.at = Instant::now();
        if actual == self.target {
            self.phase = Phase::Changing(self.target);
            return Ok(Key(VK_RETURN));
        }
        let key = if actual < self.target {
            VK_RIGHT
        } else {
            VK_LEFT
        };
        self.phase = Phase::Confirm(actual, self.target);
        Ok(Arrows(key, actual.abs_diff(self.target)))
    }
}
fn client_size(hwnd: HWND) -> Result<(i32, i32)> {
    let mut rect = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0 {
        return Err("无法读取游戏窗口尺寸".into());
    }
    Ok((rect.right, rect.bottom))
}
struct Window {
    hwnd: HWND,
    pid: u32,
    buying: bool,
    monitor: Option<std::sync::Arc<crate::route::Feed>>,
    target: Option<Target>,
    size: (i32, i32),
}
const NATIVE: (i32, i32) = (1366, 768);
const FULL: (i32, i32) = (1920, 1080);
fn scan_size((w, h): Point) -> bool {
    (1024..=8192).contains(&w) && (600..=4320).contains(&h)
}
fn check_size((w, h): Point, buying: bool) -> Result<()> {
    if (w, h) == FULL || (!buying && scan_size((w, h))) {
        return Ok(());
    }
    let supported = if buying {
        "1920 × 1080"
    } else {
        "1024 × 600 至 8192 × 4320"
    };
    Err(format!("游戏窗口为 {w} × {h}，请调整为 {supported}").into())
}
// Preserve native control templates. Other sizes use a single reference
// image shared by menu, stall, field and visitor detection for this frame.
fn frame_size(size: Point) -> Point {
    if size == NATIVE {
        NATIVE
    } else {
        FULL
    }
}
fn scan_frame(data: Vec<u8>, w: usize, h: usize) -> Result<(Vec<u8>, usize, usize)> {
    let size = (w as i32, h as i32);
    check_size(size, false)?;
    if size == frame_size(size) {
        return Ok((data, w, h));
    }
    let pixels = stall_match::reference(&Rgba::new(&data, w, h)?, 0.);
    Ok((pixels, 1920, 1080))
}
fn client_point((x, y): Point, size: Point) -> Point {
    let (w, h) = frame_size(size);
    let scale = |v: i32, n: i32, d: i32| {
        (f64::from(v) * (f64::from(n) / f64::from(d))).round_ties_even() as i32
    };
    (scale(x, size.0, w), scale(y, size.1, h))
}
fn visitor_region(button: Point, (w, h): Point, size: Point) -> [i32; 4] {
    // Legacy _map_state rounds origin and extent separately.
    let (x, y) = client_point((button.0 - w / 2, button.1 - h / 2), size);
    let (dx, dy) = client_point((w, h), size);
    [x, y, x + dx.max(1), y + dy.max(1)]
}
impl Window {
    fn current(target: Option<Target>, buying: bool) -> Result<Self> {
        if let Some(selected) = target.as_ref() {
            let (hwnd, pid) = selected.identity()?;
            return Ok(Self {
                hwnd,
                pid,
                buying,
                monitor: None,
                target,
                size: client_size(hwnd)?,
            });
        }
        let hwnd = foreground()?;
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        if pid == 0 {
            return Err("前台不是选中的游戏窗口，请刷新后重试".into());
        }
        let size = client_size(hwnd)?;
        Ok(Self {
            hwnd,
            pid,
            buying,
            monitor: None,
            target,
            size,
        })
    }
    fn motion(&self, step: crate::route::Step, keys: [u8; 5]) -> Result<()> {
        use crate::route::Step;
        self.check()?;
        let [jump, left, right, up, down] = keys;
        let sequence: &[u8] = match step {
            Step::Left => &[left],
            Step::Right => &[right],
            Step::Portal | Step::Climb => &[up],
            Step::Drop => &[down, jump],
            Step::Scan => return Ok(()),
        };
        self.press(sequence, if step == Step::Climb { 160 } else { 48 })
    }
    // Input stays on the selected window thread. Only read-only pixels
    // and the visit queue cross to the recognition worker.
    fn aim_shop(
        &self,
        vision: &Vision,
        detector: &mut scan_stalls::Detector,
        queue: &mut scan_stalls::Queue,
        latest: &mut Vec<u8>,
    ) -> Result<Option<(Point, Point)>> {
        let expected = queue.selected()?;
        let size = frame_size(self.size);
        let verify = |pixels: &[u8],
                      queue: &mut scan_stalls::Queue,
                      detector: &mut scan_stalls::Detector|
         -> Result<Option<Point>> {
            let f = Rgba::new(pixels, size.0 as usize, size.1 as usize)?;
            if menu(&f)
                || find_channel_menu(&f).is_ok()
                || !vision.leave.locate(&f).is_empty()
                || !vision.owner.locate(&f).is_empty()
                || !vision.profile.locate(&f).is_empty()
            {
                return Ok(None);
            }
            queue.recheck(detector, &f)
        };
        let mut actual = std::thread::scope(|scope| -> Result<_> {
            let worker = scope.spawn(|| verify(latest, queue, detector));
            let approach = self.approach_shop(expected.region);
            let result = worker.join().map_err(|_| "复核摊位失败")?;
            approach?;
            result
        })?;
        if actual.is_none() {
            return Ok(None);
        }
        let target = queue.selected()?;
        if self.landing(target.region)?.is_none() {
            self.approach_shop(target.region)?;
        }
        // A clipped base can expose the owner's hitbox during the approach.
        // Revalidate after each move, including the final allowed correction.
        for attempt in 0..3 {
            if target.base {
                *latest = self.capture()?.0;
                actual = verify(latest, queue, detector)?;
                if actual.is_none() {
                    return Ok(None);
                }
            }
            let region = queue.selected()?.region;
            if let Some(at) = self.landing(region)? {
                return Ok(actual.map(|p| (p, at)));
            }
            if !target.base || attempt == 2 {
                break;
            }
            self.approach_shop(region)?;
        }
        Ok(None)
    }
    fn wait_listing(&self, feed: &crate::route::Feed, armed: crate::route::Ticket) -> Result<()> {
        let deadline = Instant::now() + Duration::from_millis(400);
        while Instant::now() < deadline {
            self.check()?;
            if feed.lock().unwrap().listed(armed)? {
                break;
            }
            sleep(Duration::from_millis(10));
        }
        Ok(())
    }
    fn leave_verified(&self, vision: &Vision, button: Point) -> Result<()> {
        let (data, w, h) = self.capture()?;
        let f = Rgba::new(&data, w, h)?;
        if menu(&f)
            || find_channel_menu(&f).is_ok()
            || !vision.owner.locate(&f).is_empty()
            || vision.leave.locate(&f).as_slice() != [button]
        {
            return Err("离店按钮已改变，已保留进度".into());
        }
        let (w, h) = (vision.leave.w as i32, vision.leave.h as i32);
        self.leave_shop(visitor_region(button, (w, h), self.size))
    }
    fn act(&self, a: Action) -> Result<()> {
        self.check()?;
        let post = |msg, key, pos| -> Result<()> {
            #[cfg(test)]
            assert!(
                !simulation::active(),
                "unexpected legacy input in scanner replay"
            );
            if unsafe { PostMessageW(self.hwnd, msg, key, pos) } == 0 {
                Err("窗口未接受操作".into())
            } else {
                Ok(())
            }
        };
        match a {
            Action::Key(v)
                if matches!(v, VK_ESCAPE | VK_LEFT | VK_RIGHT | VK_RETURN)
                    && self.target.is_some() =>
            {
                self.menu_key(v)?;
            }
            Action::Key(v) => {
                let scan = unsafe { MapVirtualKeyW(v.into(), MAPVK_VK_TO_VSC) } as isize;
                let param = 1
                    | (scan << 16)
                    | if matches!(v, VK_RIGHT | VK_LEFT | VK_UP) {
                        1 << 24
                    } else {
                        0
                    };
                post(WM_KEYDOWN, v.into(), param)?;
                sleep(Duration::from_millis(48));
                post(WM_KEYUP, v.into(), param | 0xc0000000)?;
            }
            Action::Open((x, y)) | Action::Leave((x, y)) | Action::Scroll((x, y)) => {
                let (x, y) = client_point((x, y), self.size);
                if !(1..self.size.0 - 1).contains(&x) || !(1..self.size.1 - 1).contains(&y) {
                    return Err("坐标越界".into());
                }
                let pt = self.point(x, y)?;
                if self.target.is_some() {
                    return self.click_shop(a, x, y);
                }
                let pos = x as isize | ((y as isize) << 16);
                if unsafe { WindowFromPoint(pt) } != self.hwnd {
                    return Err("目标被遮挡".into());
                }
                post(WM_MOUSEMOVE, 0, pos)?;
                if matches!(a, Action::Scroll(_)) {
                    post(
                        WM_MOUSEWHEEL,
                        ((-120i16) as u16 as usize) << 16,
                        (pt.x as u16 as isize) | ((pt.y as u16 as isize) << 16),
                    )?;
                } else {
                    for i in 0..if matches!(a, Action::Open(_)) { 2 } else { 1 } {
                        sleep(Duration::from_millis(if i == 0 { 50 } else { 80 }));
                        self.check()?;
                        self.point(x, y)?;
                        post(WM_LBUTTONDOWN, 1, pos)?;
                        sleep(Duration::from_millis(50));
                        post(WM_LBUTTONUP, 0, pos)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}
pub fn run(cycle: bool, mut send: impl FnMut(String) -> bool) -> Result<String> {
    scan(cycle, &mut send, None, None, None)
}
pub fn tour(
    mut send: impl FnMut(String) -> bool,
    trade: Option<std::sync::Arc<crate::buyer::Trade>>,
    selected: Option<Target>,
    tracking: std::sync::Arc<crate::route::Feed>,
) -> Result<String> {
    let mut retries = 0;
    loop {
        let started = Instant::now();
        let outcome = scan(
            false,
            &mut send,
            Some(&tracking),
            trade.as_deref(),
            selected.clone(),
        );
        if started.elapsed() >= Duration::from_secs(60) {
            retries = 0
        }
        if trade.is_some()
            || selected.is_none()
            || retries >= 5
            || !outcome
                .as_ref()
                .is_err_and(|e| e.is::<crate::assignment::Lost>())
        {
            break outcome;
        }
        if crate::ui::scan_update_pending() {
            break Ok("已停止扫描，准备更新".into());
        }
        // Lease loss ends the old input scope. Re-read the window,
        // acquire a new lease and match its round before continuing.
        retries += 1;
        for _ in 0..(1 << retries.min(4)) {
            if !send("正在重新领取扫描房间".into()) {
                break;
            }
            sleep(Duration::from_millis(250));
        }
        if !send("重新确认扫描窗口".into()) {
            break Ok("已停止".into());
        }
    }
}
fn scan(
    cycle: bool,
    send: &mut impl FnMut(String) -> bool,
    route: Option<&std::sync::Arc<crate::route::Feed>>,
    trade: Option<&crate::buyer::Trade>,
    selected: Option<Target>,
) -> Result<String> {
    let mut buyer = trade.map(purchase::Purchaser::new).transpose()?;
    let mut plan = Plan::new(cycle);
    let dir = crate::sync::outbox()?;
    let mut reader = Session::default();
    let _foreground = crate::rebuild::foreground_scan();
    let recoverable = selected.is_some() && trade.is_none() && route.is_some();
    if trade.is_some() && selected.is_none() {
        return Err("扫货需要确认唯一游戏窗口".into());
    }
    if selected.is_none() {
        for n in (1..=5).rev() {
            if !send(format!("请切换到游戏 · {n} 秒后开始")) {
                return Ok("已取消".into());
            }
            sleep(Duration::from_secs(1))
        }
    }
    let mut window = Window::current(selected, trade.is_some())?;
    if recoverable {
        window.monitor = route.cloned();
        window.ready(send, || Ok(()))?;
    } else {
        check_size(window.size, trade.is_some())?;
        window.check()?;
    }
    let mut vision = Vision::new(window.size == NATIVE)?;
    let mut detector = recoverable
        .then(|| scan_stalls::Detector::for_client(window.size))
        .transpose()?;
    let mut queue = scan_stalls::Queue::default();
    let mut recovery = recovery::Recovery::default();
    let mut interrupted = false;
    let mut frame_failures = 0;
    if !send("正在识别游戏画面".into()) {
        return Ok("已取消".into());
    }
    let saved_tour = if route.is_some() && !trade.is_some_and(|t| t.recent_only) {
        crate::channels::Tour::load()?
    } else {
        Default::default()
    };
    // Ordinary room work, including a priority run's regular pass, must
    // claim the room. Temporary revisits own no room lease. Rebind the
    // checkpoint only after a matching server-assigned round.
    let mut assignments: Option<crate::assignment::Session> = None;
    let mut leased = false;
    let mut tour = crate::priority::Navigation::new(saved_tour.unwrap_or_default(), trade);
    let reconnect = || {
        route.map(|track| {
            let feed = track.lock().unwrap();
            if feed.lost() {
                startup::Connect::reattach(feed.channel_epoch)
            } else {
                startup::Connect::default()
            }
        })
    };
    let mut startup = reconnect();
    let mut binding_retry = false;
    let mut waiting_bindings = None;
    let mut target = tour.current.room;
    let mut changing: Option<Change> = None;
    let mut channel_budget = channel_retry::Budget::default();
    let mut selector_submitted = false;
    let mut any_sign = false;
    let mut expected = None;
    let mut opening_retries = 0;
    let mut refreshed = None;
    let mut portal_retries = 0;
    let mut portal_at = Instant::now();
    let cycles = crate::settings::current().scan_cycles;
    let mut last_pulse = None;
    let mut position_epoch = None;
    let mut last_shop = 0;
    let mut ticket = None;
    let mut closed_epoch = None;
    let mut field = scan_field::Field::default();
    let mut reached = false;
    let mut portal_wait = None;
    let mut motion = crate::route::Motion::default();
    let mut reset_until = Instant::now();
    let mut pending_landing = None;
    let mut since = Instant::now();
    let mut saved = None;
    let mut count = 0;
    for _ in 0..if route.is_some() { usize::MAX } else { 2400 } {
        crate::scan_guard::progress();
        if trade.is_some_and(|t| !t.valid()) {
            return Ok("本机扫货已停止".into());
        }
        if let Some(t) = trade.filter(|_| tour.recent_done) {
            // Stay within the invitation scope while waiting for the next
            // background refresh. No movement, selector or purchase input.
            window.check()?;
            if !tour.poll_recent(t) {
                if !send("等待新的命中店铺".into()) {
                    return Ok("已停止".into());
                }
                sleep(Duration::from_millis(500));
                continue;
            }
            target = tour.current.room;
            reached = false;
            since = Instant::now();
        }
        if route.is_some() && tour.regular() {
            if !leased {
                if recoverable && crate::ui::scan_update_pending() {
                    return Ok("已停止扫描，准备更新".into());
                }
                if assignments.is_none() {
                    assignments = Some(crate::assignment::Session::open()?);
                }
                let service = assignments.as_mut().ok_or("未取得房间任务")?;
                let resume = tour.current.round_id.as_ref().map(|_| tour.current.clone());
                tour.current = service.claim(resume, &mut |text| {
                    crate::scan_guard::progress();
                    !(recoverable && crate::ui::scan_update_pending())
                        && !Target::emergency_stop()
                        && trade.is_none_or(|t| t.valid())
                        && send(text)
                })?;
                leased = true;
                channel_budget.accepted();
                target = tour.current.room;
                reached = false;
                since = Instant::now();
                tour.save()?;
            }
            crate::assignment::check()?;
            if let Some(service) = &assignments {
                service.channel(tour.current.channel);
            }
        } else if leased {
            if let Some(service) = &mut assignments {
                service.finish(false)?;
            }
            leased = false;
        }
        // Only the selected, non-purchasing scanner may recover an interrupted
        // action. Trading must never implicitly repeat an uncertain input.
        macro_rules! observed {
            ($operation:expr) => {
                match $operation {
                    Ok(output) => output,
                    Err(err) if recoverable && err.is::<scan_input::Interrupted>() => {
                        interrupted = true;
                        sleep(Duration::from_millis(160));
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            };
        }
        if recoverable
            && (window.ready(send, || {
                if leased {
                    if let Some(service) = &mut assignments {
                        service.finish(false)?;
                    }
                    leased = false;
                }
                Ok(())
            })? || interrupted)
        {
            interrupted = false;
            closed_epoch = None;
            motion.interrupted();
            pending_landing = None;
            if !leased {
                motion = crate::route::Motion::default();
                changing = None;
                startup = None;
            }
            ticket = None;
            field = scan_field::Field::default();
            if vision.native != (window.size == NATIVE) {
                vision = Vision::new(window.size == NATIVE)?;
            }
            if let Some(d) = &mut detector {
                d.set_size(window.size)?;
            }
            plan = Plan::new(false);
            reader = Session::default();
            recovery = recovery::Recovery::default();
            saved = None;
            reached = false;
            // Preserve a submitted selector during socket replacement or a
            // drag. Retrying Return from an old screenshot is never valid.
            if !selector_submitted
                || !changing
                    .as_ref()
                    .is_some_and(|c| matches!(c.phase, Phase::Changing(_)))
            {
                changing = None;
                if !selector_submitted || !startup.as_ref().is_some_and(startup::Connect::pending) {
                    startup = reconnect();
                }
            }
            waiting_bindings = None;
            portal_wait = None;
            last_pulse = None;
            since = Instant::now();
            sleep(Duration::from_millis(200));
            continue;
        }
        // During a regular channel change, poll the connection before paying
        // for another frame. Never accept a change without checking the UI.
        if let Some(feed) = route.filter(|_| recoverable) {
            if let Some(change) = changing
                .as_ref()
                .filter(|c| matches!(c.phase, Phase::Changing(_)))
            {
                let waiting = {
                    let state = feed.lock().unwrap();
                    !state.fault
                        && state.channel_epoch == change.epoch
                        && change.at.elapsed() < Duration::from_secs(3)
                        && state.place.is_none_or(|(_, r)| r == target)
                };
                if waiting {
                    observed!(window.check());
                    sleep(Duration::from_millis(50));
                    continue;
                }
            }
            if pending_landing.is_some() && Instant::now() < reset_until {
                observed!(window.check());
                sleep(
                    reset_until
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(50)),
                );
                continue;
            }
        }
        // A close receipt can arrive before the field accepts another click.
        // Wait before taking the next image, never on an already aimed target.
        if closed_epoch.is_some() {
            if let Some(delay) = Duration::from_millis(125).checked_sub(since.elapsed()) {
                observed!(window.check());
                sleep(delay.min(Duration::from_millis(25)));
                continue;
            }
        }
        // Race the visitor receipt against rendering. The 300 ms interval
        // is a maximum wait for a receipt, never a minimum shop dwell.
        let ordinary_visit = match (route, ticket, plan.phase) {
            (Some(feed), Some(armed), Phase::Opening(p) | Phase::Reading(p)) if recoverable => {
                Some((feed, armed, p))
            }
            _ => None,
        };
        if let Some((feed, armed, p)) = ordinary_visit {
            use scan_field::Fast;
            let fast = field.preflight(feed, armed, since.elapsed())?;
            match fast {
                Fast::Wait(delay) => {
                    observed!(window.check());
                    sleep(delay);
                    continue;
                }
                Fast::Escape | Fast::Closed => {
                    if matches!(fast, Fast::Escape) {
                        field.escape_sent = true;
                        if !observed!(window.close_visitor(
                            feed,
                            armed,
                            Duration::from_millis(1500)
                        )) {
                            continue;
                        }
                    }
                    // Only an exact completed visitor transaction can skip
                    // visual closing. Never commit a stale room or a newer visit.
                    observed!(window.check());
                    let same_visit = {
                        let state = feed.lock().unwrap();
                        !state.fault
                            && state.listening
                            && state.connected
                            && !state.lost()
                            && state.place == Some((tour.current.channel, target))
                            && position_epoch == Some(state.epoch)
                            && state.visitor(armed)? == Some(crate::route::Visitor::Closed)
                    };
                    if !same_visit {
                        interrupted = true;
                        continue;
                    }
                    closed_epoch = position_epoch;
                    plan.closed(p);
                    if plan.save_visit(&mut queue, &mut tour, window.size)? {
                        return Ok("已保存扫描进度，准备更新".into());
                    }
                    field = scan_field::Field::default();
                    opening_retries = 0;
                    ticket = None;
                    since = Instant::now();
                    continue;
                }
                Fast::Capture => {}
            }
        }
        let (data, w, h) = match window.capture() {
            Ok(frame) => {
                frame_failures = 0;
                frame
            }
            Err(err)
                if recoverable
                    && (err.is::<scan_input::Interrupted>()
                        || (err.is::<std::io::Error>() && frame_failures < 3)) =>
            {
                if !err.is::<scan_input::Interrupted>() {
                    frame_failures += 1;
                }
                interrupted = true;
                sleep(Duration::from_millis(180));
                continue;
            }
            Err(err) => return Err(err),
        };
        if let Some((feed, armed, _)) = ordinary_visit.filter(|_| ticket.is_some()) {
            if !matches!(
                field.preflight(feed, armed, since.elapsed())?,
                scan_field::Fast::Capture
            ) {
                continue;
            }
        }
        let f = Rgba::new(&data, w, h)?;
        let now = crate::now();
        let step = reader.push(&f, now * 1000.);
        if since.elapsed() > Duration::from_secs(if route.is_some() && !reached { 120 } else { 20 })
        {
            if !recoverable
                && matches!(plan.phase, Phase::Opening(_))
                && step.frame.window.is_none()
                && opening_retries < 2
            {
                opening_retries += 1;
                plan.phase = Phase::Search;
                since = Instant::now();
                continue;
            }
            return Err(format!("未能确认下一步，已停止。已记录 {count} 家").into());
        }
        for snap in step.snapshots.iter().filter(|_| route.is_none()) {
            crate::sync::enqueue(&dir, &snap.upload, now)?;
            saved = Some(snap.shop_id);
            count += 1;
        }
        let channel = find_channel_menu(&f)
            .ok()
            .map(|(c, _)| (c.channel, c.picked, c.buttons));
        let leave = vision.leave.locate(&f);
        let mut view = View {
            channel,
            menu: menu(&f),
            shop: step.frame.window.is_some(),
            room: step.status.room,
            leave: if leave.len() == 1 {
                Some(leave[0])
            } else {
                None
            },
            ..Default::default()
        };
        if let Some(feed) = route {
            use crate::route::Step;
            let (
                place,
                pos,
                shops,
                fault,
                epoch,
                channel_epoch,
                last,
                keys,
                grounded,
                listening,
                connected,
                lost,
            ) = {
                let track = feed.lock().unwrap();
                (
                    track.place,
                    track.pos,
                    track.shops,
                    track.fault,
                    track.epoch,
                    track.channel_epoch,
                    track.last,
                    track.keys.motion(),
                    track.grounded,
                    track.listening,
                    track.connected,
                    track.lost(),
                )
            };
            if fault {
                return Err("采集已退出".into());
            }
            if recoverable
                && (!listening || !connected || (lost && changing.is_none() && startup.is_none()))
            {
                // The old session can disappear between process table
                // refreshes even if another socket keeps the PID connected.
                interrupted = true;
                sleep(Duration::from_millis(160));
                continue;
            }
            // The close receipt can beat the compositor. Wait read-only for
            // that visitor to disappear, but never mask another map or menu.
            if closed_epoch.take() == Some(epoch)
                && recoverable
                && place == Some((tour.current.channel, target))
                && since.elapsed() < Duration::from_millis(500)
                && (view.shop || !leave.is_empty())
                && !view.menu
                && view.channel.is_none()
            {
                closed_epoch = Some(epoch);
                sleep(Duration::from_millis(25));
                continue;
            }
            let previous_epoch = position_epoch.replace(epoch);
            if previous_epoch != Some(epoch) {
                last_pulse = None;
                portal_wait = None;
                portal_retries = 0;
                if recoverable && previous_epoch.is_some() && !reached && changing.is_none() {
                    // The visual reader retains a confirmed minimap across
                    // frames. A portal can replace the map before the first
                    // channel selection, while this frame still belongs to
                    // the old room. Reacquire both images on the next tick.
                    reader = Session::default();
                    continue;
                }
                if recoverable
                    && previous_epoch.is_some()
                    && reached
                    && changing.is_none()
                    && startup.is_none()
                    && channel_epoch == epoch
                    && place == Some((tour.current.channel, target))
                {
                    // A reconnect may replace a session between table
                    // polls. Never reuse its open, listing, or click.
                    interrupted = true;
                    continue;
                }
            }
            if recoverable {
                // Ordinary collection may already have an exact visitor
                // receipt while the foreground frame is still rendering.
                // Never use this fast path for an order or an inferred exit.
                if let (Some(armed), Phase::Opening(p) | Phase::Reading(p)) = (ticket, plan.phase) {
                    use crate::route::Visitor;
                    // The visitor UI can beat the decoder. Poll this exact
                    // ticket without capturing more frames during the grace period.
                    if matches!(plan.phase, Phase::Opening(_))
                        && view.shop
                        && leave.len() == 1
                        && !field.visual_active()
                        && !field.escape_sent
                        && !view.menu
                        && view.channel.is_none()
                        && !feed.lock().unwrap().listed(armed)?
                    {
                        observed!(window.wait_listing(feed, armed));
                    }
                    let receipt = feed.lock().unwrap().visitor(armed)?;
                    if receipt == Some(Visitor::Closed) {
                        ticket = None;
                        plan.phase = Phase::Closing(p);
                        since = Instant::now();
                    } else if receipt == Some(Visitor::Open)
                        && !field.escape_sent
                        && !view.menu
                        && view.channel.is_none()
                        && leave.len() <= 1
                        && vision.owner.locate(&f).is_empty()
                    {
                        field.escape_sent = true;
                        if observed!(window.close_visitor(feed, armed, Duration::from_millis(1500)))
                        {
                            ticket = None;
                            plan.phase = Phase::Closing(p);
                            since = Instant::now();
                        }
                        // Render-state fallback must always inspect a new frame.
                        continue;
                    } else if field.visual_active()
                        || (view.shop
                            && leave.len() == 1
                            && (receipt.is_none() || field.escape_sent)
                            && feed.lock().unwrap().listed(armed)?)
                    {
                        use scan_field::Visual;
                        let overlay = recovery::detect(&vision, &f, &view, leave.len(), true)?;
                        let action = field.visual_close(overlay);
                        if feed.lock().unwrap().visitor(armed)? == Some(Visitor::Closed) {
                            ticket = None;
                            plan.phase = Phase::Closing(p);
                            since = Instant::now();
                            continue;
                        }
                        match action? {
                            Visual::Wait(delay) => sleep(delay),
                            Visual::Escape(delay) => {
                                observed!(window.press(&[1], 40));
                                sleep(delay);
                            }
                            Visual::Leave(button) => {
                                observed!(window.leave_verified(&vision, button))
                            }
                            Visual::Closed => {
                                ticket = None;
                                plan.phase = Phase::Closing(p);
                                since = Instant::now();
                            }
                        }
                        continue;
                    } else if field.escape_sent
                        && receipt == Some(Visitor::Open)
                        && !view.shop
                        && leave.is_empty()
                    {
                        // A delayed close may arrive while the UI is still
                        // rendering. Missing markers alone never prove exit.
                        if view.menu && view.channel.is_none() && !recovery.active() {
                            recovery.step(Some(recovery::Overlay::Menu))?;
                            sleep(Duration::from_millis(120));
                            continue;
                        }
                        if !recovery.active() {
                            let blocked = view.menu
                                || view.channel.is_some()
                                || !vision.owner.locate(&f).is_empty()
                                || !vision.profile.locate(&f).is_empty()
                                || recovery::single_button_notice(&f);
                            let clear = field.observe(&f, blocked);
                            let current = feed.lock().unwrap().visitor(armed)?;
                            if current == Some(Visitor::Closed) || clear? {
                                if current.is_some() {
                                    ticket = None;
                                    plan.phase = Phase::Closing(p);
                                    since = Instant::now();
                                } else {
                                    return Err("离店时店铺回执已变化，已保留进度".into());
                                }
                            } else {
                                sleep(Duration::from_millis(150));
                                continue;
                            }
                        }
                    }
                }
                if matches!(plan.phase, Phase::Closing(_))
                    && !field.retried_leave
                    && since.elapsed() > Duration::from_secs(3)
                    && view.shop
                    && !view.menu
                    && view.channel.is_none()
                    && shops == last_shop + 1
                {
                    if let Some(button) = view.leave.filter(|_| vision.owner.locate(&f).is_empty())
                    {
                        let (new, w, h) = observed!(window.capture());
                        let current = Rgba::new(&new, w, h)?;
                        if vision.leave.locate(&current).as_slice() == [button]
                            && vision.owner.locate(&current).is_empty()
                            && !menu(&current)
                            && find_channel_menu(&current).is_err()
                        {
                            field.retried_leave = true;
                            observed!(window.leave_verified(&vision, button));
                            since = Instant::now();
                            continue;
                        }
                    }
                }
                // Before switching, an explicitly open visitor must close on
                // its own receipt. A clear screen cannot supersede that state.
                if plan.phase == Phase::Search
                    && ticket.is_none()
                    && changing.is_none()
                    && startup.is_none()
                    && place.is_some_and(|(ch, r)| r == target && ch != tour.current.channel)
                {
                    let existing = feed.lock().unwrap().open_visitor();
                    if let Some(armed) = existing {
                        if view.menu
                            || view.channel.is_some()
                            || leave.len() > 1
                            || !vision.owner.locate(&f).is_empty()
                        {
                            return Err("无法确认换线前的访客窗口，已保留进度".into());
                        }
                        if !observed!(window.close_visitor(feed, armed, Duration::from_secs(4))) {
                            return Err("换线前未收到离店确认，已保留进度".into());
                        }
                        continue;
                    }
                }
                let unexpected = plan.phase == Phase::Search && (view.shop || !leave.is_empty());
                let missed = matches!(plan.phase, Phase::Reading(_))
                    && view.shop
                    && view.leave.is_some()
                    && shops == last_shop
                    && since.elapsed() >= Duration::from_secs(6);
                let check_overlay = matches!(plan.phase, Phase::Opening(_))
                    && since.elapsed() > Duration::from_millis(550)
                    && !view.shop
                    && (shops == last_shop || (ticket.is_some() && !field.escape_sent));
                let discovery = plan.phase == Phase::Search
                    && reached
                    && !view.shop
                    && !view.menu
                    && view.channel.is_none()
                    && leave.is_empty()
                    && !vision.profile.locate(&f).is_empty();
                if check_overlay
                    && !field.escape_sent
                    && !recovery.active()
                    && leave.is_empty()
                    && since.elapsed() >= Duration::from_millis(1600)
                {
                    if let Some(armed) = ticket {
                        if feed.lock().unwrap().listed(armed)? {
                            let blocked = view.menu
                                || view.channel.is_some()
                                || !vision.owner.locate(&f).is_empty()
                                || !vision.profile.locate(&f).is_empty()
                                || recovery::single_button_notice(&f);
                            if !blocked && since.elapsed() >= Duration::from_millis(7600) {
                                let selected = queue.selected()?;
                                let others = detector
                                    .as_mut()
                                    .ok_or("缺少摊位识别器")?
                                    .inspect(&f, false)?;
                                field.stall_vanished(
                                    !others.is_empty()
                                        && !others.iter().any(|p| p.matches(&selected)),
                                );
                            }
                            if !field.late_entry(&f, blocked, since.elapsed())? {
                                sleep(Duration::from_millis(150));
                                continue;
                            }
                            // The legacy late-entry path never counts a
                            // vanished or unconfirmed shop as a successful visit.
                            ticket = None;
                        }
                    }
                }
                let examine = unexpected
                    || missed
                    || discovery
                    || check_overlay
                    || recovery.active()
                    || (startup.is_some()
                        && (view.menu || view.channel.is_some())
                        && startup
                            .as_ref()
                            .is_some_and(|s| s.needs_reset(channel_epoch, place, &view)));
                if examine {
                    let overlay = recovery::detect(
                        &vision,
                        &f,
                        &view,
                        leave.len(),
                        check_overlay || recovery.active() || discovery,
                    )?;
                    match recovery.step(overlay)? {
                        recovery::Step::Observe => (),
                        recovery::Step::Dismiss => {
                            if overlay == Some(recovery::Overlay::Notice)
                                && matches!(plan.phase, Phase::Opening(_))
                            {
                                queue.defer();
                            }
                            // Profile/notice overlays are dismissed with the
                            // short close press, without moving the cursor.
                            if matches!(
                                overlay,
                                Some(recovery::Overlay::Notice | recovery::Overlay::Profile(_))
                            ) {
                                observed!(window.press(&[1], 40));
                            } else {
                                observed!(window.menu_key(VK_ESCAPE));
                            }
                            sleep(recovery.poll_delay());
                            continue;
                        }
                        recovery::Step::Wait => {
                            sleep(recovery.poll_delay());
                            continue;
                        }
                        recovery::Step::Clear => {
                            if matches!(plan.phase, Phase::Opening(_) | Phase::Reading(_))
                                && !field.escape_sent
                            {
                                ticket = None;
                                queue.failed();
                                plan.phase = Phase::Search;
                            }
                            plan.candidate = None;
                            plan.quiet = 0;
                            reader = Session::default();
                            since = Instant::now();
                            continue;
                        }
                    }
                }
                if check_overlay
                    && since.elapsed() >= Duration::from_millis(1600)
                    && leave.is_empty()
                    && !view.menu
                    && view.channel.is_none()
                {
                    queue.failed();
                    plan.phase = Phase::Search;
                    plan.candidate = None;
                    plan.quiet = 0;
                    reader = Session::default();
                    since = Instant::now();
                    continue;
                }
            }
            if let Some(connect) = &mut startup {
                let action = connect.step(&view, listening, connected, place, channel_epoch)?;
                if !send(connect.status()) {
                    return Ok("已停止".into());
                }
                match action {
                    ChangeStep::Arrows(key, count) => {
                        selector_submitted = false;
                        observed!(window.channel_keys(feed, epoch, key, count));
                        connect.arrows_sent();
                        continue;
                    }
                    ChangeStep::Key(key) => {
                        observed!(window.selector_key(key, &mut selector_submitted));
                        if recoverable {
                            continue;
                        }
                    }
                    ChangeStep::Accepted => {
                        let (ch, _) = place.ok_or("未收到市场地图")?;
                        expected = Some(ch);
                        startup = None;
                        since = Instant::now();
                        reset_until = since + Duration::from_millis(1100);
                    }
                    ChangeStep::Wait => (),
                    ChangeStep::Refused | ChangeStep::UiExhausted => {
                        return Err("无法建立市场连接".into())
                    }
                }
                sleep(Duration::from_millis(70));
                continue;
            }
            // On a missed preset snapshot the old scanner obtains exactly one
            // more handshake. Do not guess a movement key or skip this room.
            if let Some((_, room)) = place
                .filter(|(_, r)| *r != target && !reached && changing.is_none() && keys.is_none())
            {
                let started = waiting_bindings.get_or_insert_with(Instant::now);
                if started.elapsed() > Duration::from_secs(6) {
                    if binding_retry {
                        return Err("未收到完整移动键位，请检查游戏键位设置".into());
                    }
                    binding_retry = true;
                    waiting_bindings = None;
                    startup = Some(startup::Connect::recover_bindings(channel_epoch, room));
                    since = Instant::now();
                    continue;
                }
            } else {
                waiting_bindings = None;
            }
            let progress = if changing.is_some()
                || place.is_some_and(|(ch, r)| r == target && ch != tour.current.channel)
            {
                "正在换线".to_string()
            } else if place.is_none() {
                "等待市场地图同步".to_string()
            } else if (keys.is_none() || pos.is_none())
                && place.is_some_and(|(_, room)| room != target)
            {
                "正在同步角色位置和键位".to_string()
            } else {
                format!(
                    "第 {} 轮 · {} 线 · 目标 {target} 洞 · 已记录 {shops} 家",
                    tour.current.cycle, tour.current.channel
                )
            };
            if !send(progress) {
                return Ok("已停止".into());
            }
            if let Some(change) = &mut changing {
                match change.step(&view, place, target, channel_epoch, last)? {
                    ChangeStep::Arrows(key, count) => {
                        selector_submitted = false;
                        observed!(window.channel_keys(feed, epoch, key, count));
                        change.at = Instant::now();
                        continue;
                    }
                    ChangeStep::Key(key) => {
                        observed!(window.selector_key(key, &mut selector_submitted));
                        if recoverable {
                            continue;
                        }
                    }
                    ChangeStep::Wait => (),
                    result @ (ChangeStep::Accepted
                    | ChangeStep::Refused
                    | ChangeStep::UiExhausted) => {
                        let landed = result == ChangeStep::Accepted;
                        if landed {
                            channel_budget.accepted();
                        } else if recoverable {
                            let reason = if result == ChangeStep::UiExhausted {
                                channel_retry::Failure::UiExhausted
                            } else {
                                channel_retry::Failure::Refused
                            };
                            channel_budget.rejected(&mut tour.current, reason)?;
                            target = tour.current.room;
                        } else {
                            tour.advance(false, true, trade)?;
                            target = tour.current.room;
                        }
                        expected = place.map(|v| v.0);
                        let requested = change.at;
                        changing = None;
                        reached = false;
                        plan = Plan::new(false);
                        since = Instant::now();
                        reset_until = if recoverable && landed {
                            requested + scan_input::uniform(1.15, 1.75)
                        } else if recoverable {
                            since
                        } else {
                            since + Duration::from_millis(1650)
                        };
                        pending_landing = (recoverable && landed).then_some(epoch);
                    }
                }
                sleep(Duration::from_millis(70));
                continue;
            }
            let Some((ch, room)) = place else {
                if reached {
                    return Err("当前房间已失效".into());
                }
                sleep(Duration::from_millis(180));
                continue;
            };
            if expected.replace(ch).is_some_and(|old| old != ch) {
                return Err("非计划换线".into());
            }
            if recoverable && !motion.ready(room, epoch, pos, grounded)? {
                sleep(Duration::from_millis(motion.poll_ms()));
                continue;
            }
            if Instant::now() < reset_until {
                sleep(Duration::from_millis(160));
                continue;
            }
            if room != target {
                if reached
                    || view.shop
                    || view.channel.is_some()
                    || view.menu
                    || view.leave.is_some()
                {
                    return Err("地图、商店或菜单状态改变".into());
                }
                let Some((coord, stamp)) = pos else {
                    // Legacy uses a single short right pulse only for the
                    // unpositioned idle fragment after a map transition.
                    if let Some(keys) = keys {
                        let guard = feed.lock().unwrap();
                        let ready = guard.idle
                            && guard.epoch == epoch
                            && guard.place == place
                            && guard.keys.motion() == Some(keys)
                            && refreshed != Some(epoch)
                            && guard
                                .last
                                .is_some_and(|at| at.elapsed() < Duration::from_secs(2));
                        drop(guard);
                        if ready {
                            refreshed = Some(epoch);
                            observed!(window.press(&[keys[2]], 80));
                        }
                    }
                    sleep(Duration::from_millis(120));
                    continue;
                };
                if let Some((prior, at)) = portal_wait {
                    if room == prior && coord == at {
                        if portal_at.elapsed() < Duration::from_secs(3)
                            || last_pulse.is_some_and(|t| stamp <= t)
                        {
                            sleep(Duration::from_millis(120));
                            continue;
                        }
                        portal_retries += 1;
                        if portal_retries >= 3 {
                            return Err("传送点未确认，已保留进度".into());
                        }
                    } else {
                        portal_retries = 0;
                    }
                    portal_wait = None;
                }
                // The initial idle coordinate can predate menu/room settling.
                // After input always require a newer movement observation.
                let max_age = if recoverable && last_pulse.is_none() {
                    Duration::from_secs(20)
                } else {
                    Duration::from_millis(1800)
                };
                if stamp.elapsed() > max_age || last_pulse.is_some_and(|t| stamp <= t) {
                    sleep(Duration::from_millis(100));
                    continue;
                }
                let Some(next) = crate::route::next(room, target, coord) else {
                    return Err("位置不在预期楼层，已停止移动".into());
                };
                let Some(keys) = keys else {
                    sleep(Duration::from_millis(200));
                    continue;
                };
                if !grounded && next != Step::Climb {
                    sleep(Duration::from_millis(100));
                    continue;
                }
                let guard = feed.lock().unwrap();
                if guard.place != place
                    || guard.pos != pos
                    || guard.epoch != epoch
                    || guard.fault
                    || guard.keys.motion() != Some(keys)
                {
                    continue;
                }
                drop(guard);
                if recoverable {
                    motion.begin(room, target, epoch, (coord, stamp), next)?;
                    if !observed!(window.walk(
                        feed,
                        target,
                        epoch,
                        &mut motion,
                        keys,
                        (coord, stamp)
                    )) {
                        motion.cancel();
                        continue;
                    }
                    motion.released();
                } else {
                    if next == Step::Portal {
                        portal_at = Instant::now();
                        portal_wait = Some((room, coord));
                    }
                    observed!(window.motion(next, keys));
                }
                last_pulse = (!recoverable).then_some(stamp);
                sleep(Duration::from_millis(if recoverable {
                    motion.poll_ms()
                } else {
                    match next {
                        Step::Portal => 900,
                        Step::Drop => 450,
                        _ => 100,
                    }
                }));
                continue;
            }
            if tour.current.complete {
                tour.save()?;
                return Ok(format!(
                    "已返回 1 房，完成 {} 轮，共记录 {shops} 家",
                    tour.current.cycle - 1
                ));
            }
            if ch != tour.current.channel {
                if view.shop
                    || view.channel.is_some()
                    || view.menu
                    || view.leave.is_some()
                    || !(1..=40).contains(&ch)
                {
                    return Err("换线前请关闭商店和菜单".into());
                }
                let mut change = Change::room(ch, tour.current.channel, channel_epoch, recoverable);
                change.deferred = recoverable && tour.current.deferred();
                changing = Some(change);
                since = Instant::now();
                observed!(window.menu_key(VK_ESCAPE));
                continue;
            }
            if tour.current.returning {
                if let Some(service) = &mut assignments {
                    observed!(window.check());
                    service.finish(true)?;
                    leased = false;
                    // A confirmed completion is final. If the next claim is
                    // interrupted, do not send the old round as a resume hint.
                    tour.current.complete = true;
                    tour.save()?;
                    tour.current = crate::channels::Tour::default();
                    reached = false;
                    portal_wait = None;
                    continue;
                } else {
                    tour.current.depart(cycles);
                }
                target = tour.current.room;
                if !tour.current.complete {
                    tour.save()?
                }
                reached = false;
                since = Instant::now();
                portal_wait = None;
                continue;
            }
            if !reached {
                let landed = pending_landing.take() == Some(epoch);
                if landed
                    && !view.shop
                    && !view.menu
                    && view.channel.is_none()
                    && leave.is_empty()
                    && !crate::ui::scan_update_pending()
                {
                    use std::hash::BuildHasher;
                    let seed = std::collections::hash_map::RandomState::new().hash_one(());
                    if let Some((key, ms)) = landing(keys, seed) {
                        let current = {
                            let state = feed.lock().unwrap();
                            state.place == place
                                && state.epoch == epoch
                                && state.keys.motion() == keys
                                && state.connected
                                && !state.fault
                        };
                        if current {
                            observed!(window.press(&[key], ms));
                        }
                    }
                }
                reached = true;
                if recoverable {
                    scan_input::reset_tempo();
                }
                any_sign = false;
                opening_retries = 0;
                tour.save()?;
                plan = Plan::new(false);
                queue = scan_stalls::Queue::default();
                if recoverable || trade.is_some() {
                    plan.seen
                        .extend_from_slice(tour.current.visited(window.size));
                    queue.resume(window.size, &plan.seen);
                    crate::desktop::room_progress((ch, room), plan.seen.len());
                }
                reader = Session::default();
                since = Instant::now();
                // A successful channel load already waited for camera settling.
                reset_until = if landed {
                    since
                } else {
                    since + Duration::from_secs(2)
                };
            }
            if Instant::now() < reset_until {
                sleep(Duration::from_millis(180));
                continue;
            }
            if view.room.is_some_and(|r| r != room) {
                return Err("画面和地图房间不一致".into());
            }
            view.room = Some(room);
            if let Some(purchaser) = &mut buyer {
                if purchaser.after_purchase(&mut plan, &view)? {
                    if plan.phase == Phase::Search {
                        reader = Session::default();
                        opening_retries = 0;
                        since = Instant::now();
                    }
                    sleep(Duration::from_millis(150));
                    continue;
                }
                if let Some(t) = trade.filter(|_| {
                    plan.phase == Phase::Search
                        && !purchaser.pending()
                        && !view.shop
                        && leave.is_empty()
                        && !view.menu
                        && view.channel.is_none()
                }) {
                    if tour.checkpoint(t, window.size, &plan.seen)? {
                        target = tour.current.room;
                        plan = Plan::new(false);
                        reached = false;
                        since = Instant::now();
                        continue;
                    }
                }
            }
            if plan.phase == Phase::Search {
                last_shop = shops;
            } else if shops > last_shop + 1 {
                return Err("同一访问出现多份商店报文，停止以免错配".into());
            } else if shops > last_shop && view.shop {
                saved = step.frame.title_hash;
                count = shops;
                if let (Some(buyer), Phase::Opening(p) | Phase::Reading(p)) =
                    (&mut buyer, plan.phase)
                {
                    if !view.menu
                        && view.channel.is_none()
                        && leave.len() == 1
                        && saved.is_some()
                        && buyer.visit(&window, feed, shops, epoch, (&f, &vision), p)?
                    {
                        plan.phase = Phase::Reading(p);
                        since = Instant::now();
                        continue;
                    }
                }
            }
        }
        let mut use_current_frame = false;
        if let Some(ordinary) = detector.as_mut().filter(|_| plan.phase == Phase::Search) {
            if !vision.owner.locate(&f).is_empty() || !leave.is_empty() {
                return Err("摊位窗口仍在显示，已保留进度".into());
            }
            // For an existing queue the frame just captured is already the
            // fresh pre-click check. Discovery itself still needs a second image.
            let (next, signs) = if let Some(p) = queue.take(&plan.seen) {
                use_current_frame = true;
                (Some(p), true)
            } else {
                queue.next(ordinary, &f, &plan.seen)?
            };
            view.queued = true;
            plan.candidate = next;
            view.stalls = next.into_iter().collect();
            any_sign |= signs;
            saved = None;
        } else if plan.phase == Phase::Search {
            let (mut stalls, signs) = vision.detect(&f);
            if buyer
                .as_mut()
                .is_some_and(|b| b.restrict_search(&mut plan, &mut stalls))
            {
                sleep(Duration::from_millis(180));
                continue;
            }
            view.stalls = stalls;
            any_sign |= signs;
            saved = None;
        }
        if let Some(shop) = step.frame.window {
            view.saved = saved.is_some() && saved == step.frame.title_hash;
            if shop.full
                && !step.status.end_seen
                && step.frame.rejected.is_empty()
                && step.status.stable_ms > 650.
            {
                let [x, y, r, b] = shop.bbox;
                view.scroll = Some((((x + r) / 2.) as i32, ((y + b) / 2.) as i32))
            }
        }
        if route.is_none()
            && !send(format!(
                "已记录 {count} 家 · {} 线 · {} 洞",
                crate::business::show(step.status.channel),
                crate::business::show(step.status.room)
            ))
        {
            return Ok("已停止跑店".into());
        }
        let phase = plan.phase;
        let mut a = plan.decide(view)?;
        if matches!(phase, Phase::Closing(_)) && plan.phase == Phase::Search {
            if let Some(b) = &mut buyer {
                b.closed_without_purchase();
            }
        }
        if recoverable && matches!(phase, Phase::Closing(_)) && plan.phase == Phase::Search {
            field = scan_field::Field::default();
            ticket = None;
            if plan.save_visit(&mut queue, &mut tour, window.size)? {
                return Ok("已保存扫描进度，准备更新".into());
            }
        }
        if phase != plan.phase {
            if plan.phase == Phase::Search {
                opening_retries = 0
            }
            since = Instant::now()
        }
        if a == Action::Done {
            if route.is_some() {
                tour.advance(!any_sign && plan.seen.is_empty(), false, trade)?;
                if recoverable && crate::ui::scan_update_pending() {
                    return Ok("已保存扫描进度，准备更新".into());
                }
                target = tour.current.room;
                plan = Plan::new(false);
                reached = false;
                since = Instant::now();
                continue;
            }
            return Ok(format!("扫描结束    已记录 {count} 家"));
        }
        let mut landing_point = None;
        if let Action::Open((x, y)) = a {
            // Detection and motion can span multiple rendered frames. Never
            // carry an old shop or a cropped base through a window drag.
            let (mut latest, w, h) = if use_current_frame {
                (data, w, h)
            } else {
                observed!(window.capture())
            };
            let stable = if let Some(ordinary) = &mut detector {
                observed!(window.aim_shop(&vision, ordinary, &mut queue, &mut latest)).map(
                    |(actual, at)| {
                        landing_point = Some(at);
                        actual
                    },
                )
            } else {
                let frame = Rgba::new(&latest, w, h)?;
                (!menu(&frame)
                    && find_channel_menu(&frame).is_err()
                    && vision.leave.locate(&frame).is_empty()
                    && vision
                        .detect(&frame)
                        .0
                        .into_iter()
                        .any(|(px, py)| x.abs_diff(px) <= 3 && y.abs_diff(py) <= 4))
                .then_some((x, y))
            };
            if let Some(actual) = stable {
                if let Some(feed) = route.filter(|_| recoverable) {
                    let track = feed.lock().unwrap();
                    if track.place != Some((tour.current.channel, target))
                        || Some(track.epoch) != position_epoch
                        || track.fault
                        || track.shops != last_shop
                    {
                        return Err("进店前地图或店铺状态已改变".into());
                    }
                    ticket = Some(track.ticket());
                    field.arm(latest);
                }
                plan.phase = Phase::Opening(actual);
                a = Action::Open(actual);
                since = Instant::now();
            } else {
                queue.failed();
                plan.phase = Phase::Search;
                plan.candidate = None;
                sleep(Duration::from_millis(100));
                continue;
            }
        }
        match (a, landing_point) {
            (Action::Open(_), Some(at)) => {
                observed!(window.open_shop(at));
                since = Instant::now();
            }
            (Action::Leave(button), _) if recoverable => {
                observed!(window.leave_verified(&vision, button))
            }
            (Action::Wait, _) => {}
            _ => observed!(window.act(a)),
        }
        if recoverable {
            // A confirmed visit proceeds immediately to the next target.
            // Only the two extra empty-field checks wait 120 ms each.
            let ms = match (phase, plan.phase) {
                (Phase::Closing(_), Phase::Search) => 0,
                (_, Phase::Search) => 120,
                (_, Phase::Opening(_)) => 10,
                _ => 20,
            };
            if ms > 0 {
                sleep(Duration::from_millis(ms));
            }
        } else {
            sleep(Duration::from_millis(320));
        }
    }
    Err("扫描已到时间上限".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn menu_rejects_ambiguous_and_clipped_components() {
        let mut img = market_core::reader::RgbaBuf::filled(1920, 1080, [0; 3]);
        let fill = |f: &mut market_core::reader::RgbaBuf, x: usize| {
            for y in 780..805 {
                for i in x..x + 94 {
                    if i > x + 2 || y > 782 {
                        f.set(i, y, [25, 165, 231])
                    }
                }
            }
        };
        fill(&mut img, 1250);
        assert!(!menu(&img.view()));
        fill(&mut img, 1350);
        assert!(menu(&img.view()));
        fill(&mut img, 1450);
        assert!(!menu(&img.view()));
    }
    #[test]
    fn check_channel_samples() -> Result<()> {
        let Some(list) = std::env::var_os("ONEBANANA_CHANNEL_SAMPLES") else {
            return Ok(());
        };
        let mut checked = 0;
        let list = std::path::Path::new(&list);
        for row in std::fs::read_to_string(list)?.lines() {
            let parts: Vec<_> = row.split_whitespace().collect();
            assert_eq!(parts.len(), 6);
            let data = std::fs::read(list.parent().unwrap().join(parts[0]))?;
            let frame = Rgba::new(&data, parts[1].parse()?, parts[2].parse()?)?;
            assert_eq!(menu(&frame), parts[3] == "1");
            let actual = find_channel_menu(&frame)
                .ok()
                .map(|(c, _)| (c.channel, c.picked, c.buttons));
            let expected: u8 = parts[4].parse()?;
            let buttons: usize = parts[5].parse()?;
            assert_eq!(actual, (expected != 0).then_some((expected, None, buttons)));
            checked += 1;
        }
        assert!(checked > 0);
        eprintln!("Validated {checked} local channel frames");
        Ok(())
    }
    #[test]
    fn selected_channel_survives_a_split_world_header() {
        use market_core::reader::RgbaBuf;
        let mut frame = RgbaBuf::filled(1366, 768, [255; 3]);
        let mut rect = |x, y, w, h, rgb| {
            for row in y..y + h {
                for col in x..x + w {
                    frame.set(col, row, rgb);
                }
            }
        };
        // A shorter run starts on the top scanline, followed by the full bar.
        rect(478, 303, 483, 1, [54, 129, 185]);
        rect(405, 304, 556, 28, [54, 129, 185]);
        for i in 0..40 {
            let rgb = match i {
                0 => [106; 3],
                1 => [54, 170, 221],
                _ => [177; 3],
            };
            rect(405 + 70 * (i % 8), 343 + 22 * (i / 8), 68, 20, rgb);
        }
        rect(895, 464, 68, 20, [230, 141, 45]);
        let (read, bar) = find_channel_menu(&frame.view()).unwrap();
        assert_eq!((read.channel, read.picked, read.buttons), (1, Some(2), 40));
        assert_eq!(bar.x0, 405);
    }
    #[test]
    fn offline_scan_samples() -> Result<()> {
        let Some(list) = std::env::var_os("ONEBANANA_SCAN_SAMPLES") else {
            return Ok(());
        };
        let mut checked = 0;
        let mut stalls = 0;
        let mut leaves = 0;
        let mut detector = scan_stalls::Detector::for_client(FULL)?;
        for path in std::fs::read_to_string(list)?.lines() {
            let (rgba, w, h) = crate::scanner::decode_png(std::path::Path::new(path))?;
            let size = (w as i32, h as i32);
            detector.set_size(size)?;
            let (rgba, w, h) = scan_frame(rgba, w, h)?;
            let f = Rgba::new(&rgba, w, h)?;
            let v = Vision::new(size == NATIVE)?;
            // Optional comparison of the previous repeated detector and
            // the ordinary queue on the same stationary room. Include
            // revalidation and three quiet frames. No windows or input.
            if std::env::var_os("ONEBANANA_SCAN_COMPARE").is_some() {
                for queued in [false, true] {
                    let mut plan = Plan::new(false);
                    let mut queue = scan_stalls::Queue::default();
                    let start = Instant::now();
                    for _ in 0..1024 {
                        let stalls = if queued {
                            let (candidate, _) = queue.next(&mut detector, &f, &plan.seen)?;
                            plan.candidate = candidate;
                            candidate.into_iter().collect()
                        } else {
                            v.stalls(&f)
                        };
                        match plan.decide(View {
                            queued,
                            room: Some(1),
                            stalls,
                            ..View::default()
                        })? {
                            Action::Done => break,
                            Action::Wait => continue,
                            Action::Open((x, y)) => {
                                if queued {
                                    if let Some(p) = queue.recheck(&mut detector, &f)? {
                                        assert!(!plan.seen.contains(&p));
                                        plan.seen.push(p);
                                        queue.complete();
                                    }
                                } else if v
                                    .detect(&f)
                                    .0
                                    .into_iter()
                                    .any(|(u, v)| x.abs_diff(u) <= 3 && y.abs_diff(v) <= 4)
                                {
                                    plan.seen.push((x, y));
                                }
                                plan.phase = Phase::Search;
                            }
                            _ => return Err("画面样本出现非预期动作".into()),
                        }
                    }
                    assert_eq!(plan.phase, Phase::Done);
                    eprintln!(
                        "scan_compare {checked} {queued} {} {}",
                        plan.seen.len(),
                        start.elapsed().as_micros()
                    );
                }
                checked += 1;
                continue;
            }
            let hits: Vec<Point> = if std::env::var_os("ONEBANANA_SCAN_QUEUE").is_some() {
                let mut queue = scan_stalls::Queue::default();
                let mut seen = Vec::new();
                let mut regions = Vec::new();
                while let (Some(_), _) = queue.next(&mut detector, &f, &seen)? {
                    if let Some(p) = queue.recheck(&mut detector, &f)? {
                        assert!(!seen.contains(&p));
                        let region = queue.selected()?.region;
                        assert!(
                            region[0] <= p.0
                                && p.0 < region[2]
                                && region[1] <= p.1
                                && p.1 < region[3]
                        );
                        regions.push(region);
                        seen.push(p);
                        queue.complete();
                    }
                }
                if std::env::var_os("ONEBANANA_SCAN_REGIONS").is_some() {
                    eprintln!("regions {checked} {regions:?}");
                }
                seen
            } else {
                detector
                    .inspect(&f, true)?
                    .into_iter()
                    .filter(|s| !s.blocked)
                    .map(|s| s.click)
                    .collect()
            };
            let exit: Vec<_> = v
                .leave
                .locate(&f)
                .into_iter()
                .map(|p| client_point(p, size))
                .collect();
            for &(x, y) in hits.iter().chain(&exit) {
                assert!((1..size.0 - 1).contains(&x) && (1..size.1 - 1).contains(&y));
            }
            let _ = menu(&f);
            eprintln!("sample {checked} {hits:?}");
            stalls += hits.len();
            leaves += exit.len();
            checked += 1;
        }
        eprintln!("checked={checked}, stalls={stalls}, leave={leaves}");
        assert!(checked > 0);
        Ok(())
    }
    #[test]
    fn plinth_is_learned_from_visible_house_only() -> Result<()> {
        let v = Vision::new(false)?;
        let mut f = market_core::reader::RgbaBuf::filled(1920, 1080, [0; 3]);
        let base = |f: &mut market_core::reader::RgbaBuf, x: usize, y: usize| {
            for j in 0..24 {
                for i in 0..121 {
                    let c = if j == 0 || j == 23 || i % 19 == 0 {
                        0
                    } else {
                        ((i * 19 + j * 7) % 200 + 50) as u8
                    };
                    f.set(x + i, y + j, [c, c, c])
                }
            }
        };
        base(&mut f, 610, 44);
        base(&mut f, 25, 44);
        assert!(v.stalls(&f.view()).is_empty());
        let template = &v.coins[1];
        for (i, c) in template.rgb.iter().enumerate() {
            f.set(400 + i % template.w, 300 + i / template.w, *c);
        }
        base(&mut f, 423, 408);
        let hits = v.stalls(&f.view());
        assert!(hits.contains(&(619, 56)));
        assert!(!hits.contains(&(34, 56)));
        Ok(())
    }
    #[test]
    fn dense_queue_retains_a_distinct_neighbour_while_unverified_points_stay_filtered() -> Result<()>
    {
        for queued in [true, false] {
            let mut plan = Plan::new(false);
            plan.seen.push((413, 248));
            let p = (434, 248);
            plan.candidate = Some(p);
            let action = plan.decide(View {
                queued,
                room: Some(2),
                stalls: vec![p],
                ..View::default()
            })?;
            assert_eq!(
                action,
                if queued {
                    Action::Open(p)
                } else {
                    Action::Wait
                }
            );
        }
        Ok(())
    }
    #[test]
    fn native_scan_geometry() -> Result<()> {
        assert!(check_size(NATIVE, false).is_ok());
        assert!(check_size(FULL, true).is_ok());
        assert!(check_size(NATIVE, true).is_err());
        for size in [
            (1024, 600),
            (1280, 720),
            (1600, 900),
            (2560, 1440),
            (8192, 4320),
        ] {
            assert!(check_size(size, false).is_ok());
            assert!(check_size(size, true).is_err());
            assert_eq!(client_point((960, 540), size), (size.0 / 2, size.1 / 2));
        }
        for size in [(1023, 768), (1280, 599), (8193, 1080), (1920, 4321)] {
            assert!(check_size(size, false).is_err());
        }
        assert_eq!(
            visitor_region((960, 540), (61, 25), (1280, 720)),
            [620, 352, 661, 369]
        );
        assert_eq!(client_point((500, 521), NATIVE), (500, 521));
        let v = Vision::new(true)?;
        let mut f = market_core::reader::RgbaBuf::filled(1366, 768, [0; 3]);
        let draw = |f: &mut market_core::reader::RgbaBuf, p: &Patch, x: usize, y: usize| {
            for (i, c) in p.rgb.iter().enumerate() {
                f.set(x + i % p.w, y + i / p.w, *c);
            }
        };
        draw(&mut f, &v.coins[0], 220, 185);
        draw(&mut f, &v.leave, 684, 326);
        assert_eq!(v.stalls(&f.view()), [(273, 167)]);
        assert_eq!(v.leave.locate(&f.view()), [(723, 334)]);
        for y in 188..198 {
            for x in 298..308 {
                if !(300..306).contains(&x) || !(190..196).contains(&y) {
                    f.set(x, y, [255, 0, 0])
                }
            }
        }
        assert!(v.stalls(&f.view()).is_empty());
        assert!(!menu(&f.view()));
        for y in 556..578 {
            for x in 960..1030 {
                f.set(x, y, [25, 165, 231])
            }
        }
        assert!(menu(&f.view()));
        Ok(())
    }
    #[test]
    fn template_and_red_guard() -> Result<()> {
        let v = Vision::new(false)?;
        let p = &v.coins[0];
        let mut f = market_core::reader::RgbaBuf::filled(400, 300, [0, 0, 0]);
        for (i, c) in p.rgb.iter().enumerate() {
            f.set(50 + i % p.w, 100 + i / p.w, *c)
        }
        assert_eq!(v.stalls(&f.view()), [(125, 74)]);
        for x in 160..174 {
            for y in 104..118 {
                if !(163..171).contains(&x) || !(107..115).contains(&y) {
                    f.set(x, y, [255, 0, 0])
                }
            }
        }
        assert!(v.stalls(&f.view()).is_empty());
        Ok(())
    }
    #[test]
    fn receipt_closes_one_visit_and_queue_can_select_a_dense_neighbour() -> Result<()> {
        let mut plan = Plan::new(false);
        let first = (240, 200);
        let second = (244, 201);
        assert!(close(first, second));
        plan.phase = Phase::Opening(first);
        assert!(plan.seen.is_empty());
        plan.closed(first);
        let view = |queued| View {
            room: Some(1),
            stalls: vec![second],
            queued,
            ..Default::default()
        };
        assert_eq!(plan.decide(view(false))?, Action::Wait);
        assert_eq!(plan.decide(view(true))?, Action::Wait);
        assert_eq!(plan.decide(view(true))?, Action::Open(second));
        assert_eq!(plan.seen, [first]);
        plan.closed(second);
        assert_eq!(plan.seen, [first, second]);
        assert!(plan
            .decide(View {
                shop: true,
                ..view(true)
            })
            .is_err());
        Ok(())
    }
    #[test]
    fn checkpoint_does_not_mark_an_interrupted_open_as_visited() -> Result<()> {
        let mut t = crate::channels::Tour::default();
        let mut plan = Plan::new(false);
        let field = || View {
            room: Some(1),
            stalls: vec![(240, 200), (460, 260)],
            ..Default::default()
        };
        plan.decide(field())?;
        assert_eq!(plan.decide(field())?, Action::Open((240, 200)));
        assert!(plan.seen.is_empty());
        let shop = || View {
            room: Some(1),
            shop: true,
            saved: true,
            leave: Some((680, 330)),
            ..Default::default()
        };
        plan.decide(shop())?;
        assert_eq!(plan.decide(shop())?, Action::Leave((680, 330)));
        assert!(plan.seen.is_empty());
        plan.decide(field())?;
        t.checkpoint(FULL, &plan.seen)?;
        let t: crate::channels::Tour = serde_json::from_value(serde_json::to_value(t)?)?;
        let mut resumed = Plan::new(false);
        resumed.seen.extend_from_slice(t.visited(FULL));
        resumed.decide(field())?;
        assert_eq!(resumed.decide(field())?, Action::Open((460, 260)));
        Ok(())
    }
    #[test]
    fn unattended_plan_only_after_confirmation() -> Result<()> {
        let mut p = Plan::new(true);
        let s = || View {
            stalls: vec![(150, 200)],
            room: Some(2),
            ..Default::default()
        };
        assert_eq!(p.decide(s())?, Action::Wait);
        assert_eq!(p.decide(s())?, Action::Open((150, 200)));
        let shop = || View {
            shop: true,
            leave: Some((200, 240)),
            ..Default::default()
        };
        p.decide(shop())?;
        assert_eq!(p.decide(shop())?, Action::Wait);
        assert_eq!(
            p.decide(View {
                saved: true,
                ..shop()
            })?,
            Action::Leave((200, 240))
        );
        p.decide(s())?;
        p.decide(s())?;
        p.decide(s())?;
        assert_eq!(p.decide(s())?, Action::Key(VK_ESCAPE));
        assert_eq!(
            p.decide(View {
                menu: true,
                ..Default::default()
            })?,
            Action::Key(VK_RETURN)
        );
        let ch = |a, b| View {
            channel: Some((a, b, 40)),
            ..Default::default()
        };
        assert_eq!(p.decide(ch(7, None))?, Action::Key(VK_RIGHT));
        assert_eq!(p.decide(ch(7, Some(9)))?, Action::Wait);
        assert_eq!(p.decide(ch(7, Some(8)))?, Action::Key(VK_RETURN));
        for _ in 0..4 {
            p.decide(s())?;
        }
        p.decide(View {
            menu: true,
            ..Default::default()
        })?;
        assert_eq!(p.decide(ch(7, None))?, Action::Wait);
        assert_eq!(p.decide(ch(8, None))?, Action::Key(VK_ESCAPE));
        Ok(())
    }
}

#[test]
fn selector_retry_closes_once_then_waits_for_the_field() -> Result<()> {
    let mut c = Change::room(1, 2, 4, true);
    let field = View::default();
    let mut v = View {
        channel: Some((1, None, 40)),
        ..Default::default()
    };
    let at = Some((1, 7));
    for _ in 0..2 {
        assert_eq!(c.step(&v, at, 7, 4, None)?, ChangeStep::Arrows(VK_RIGHT, 1));
        c.at -= Duration::from_secs(4);
        assert_eq!(c.step(&v, at, 7, 4, None)?, ChangeStep::Key(VK_ESCAPE));
        assert_eq!(c.step(&v, at, 7, 4, None)?, ChangeStep::Wait);
        assert_eq!(c.step(&field, at, 7, 4, None)?, ChangeStep::Wait);
        c.at -= Duration::from_secs(1);
        assert_eq!(c.step(&field, at, 7, 4, None)?, ChangeStep::Key(VK_ESCAPE));
    }
    c.at -= Duration::from_secs(4);
    assert_eq!(c.step(&field, at, 7, 4, None)?, ChangeStep::UiExhausted);
    let mut c = Change::room(1, 2, 4, true);
    assert_eq!(c.step(&v, at, 7, 4, None)?, ChangeStep::Arrows(VK_RIGHT, 1));
    v.channel = Some((1, Some(2), 40));
    assert_eq!(c.step(&v, at, 7, 4, None)?, ChangeStep::Key(VK_RETURN));
    c.at -= Duration::from_secs(16);
    assert!(c.step(&field, None, 7, 4, None).is_err());
    assert_eq!(
        c.step(&field, Some((2, 7)), 7, 5, None)?,
        ChangeStep::Accepted
    );
    Ok(())
}

#[test]
fn channel_batch_waits_for_the_target_instead_of_repeating_keys() -> Result<()> {
    let mut c = Change::room(40, 1, 9, true);
    let grid = |pick| View {
        channel: Some((40, pick, 40)),
        ..Default::default()
    };
    let room = Some((40, 11));
    assert_eq!(
        c.step(&grid(None), room, 11, 9, None)?,
        ChangeStep::Arrows(VK_LEFT, 39)
    );
    for n in [39, 24, 2] {
        assert_eq!(c.step(&grid(Some(n)), room, 11, 9, None)?, ChangeStep::Wait);
    }
    assert_eq!(
        c.step(&grid(Some(1)), room, 11, 9, None)?,
        ChangeStep::Key(VK_RETURN)
    );
    assert_eq!(
        c.step(&View::default(), Some((1, 11)), 11, 10, None)?,
        ChangeStep::Accepted
    );
    Ok(())
}
#[test]
fn channel_requires_highlight_and_new_epoch() {
    let mut c = Change::new(1, 3, 1);
    let p = Some((1, 7));
    let mut v = View {
        menu: true,
        ..Default::default()
    };
    assert!(matches!(
        c.step(&v, p, 7, 1, None).unwrap(),
        ChangeStep::Key(VK_RETURN)
    ));
    v.menu = false;
    for pick in [None, Some(2), Some(3)] {
        v.channel = Some((1, pick, 40));
        let r = c.step(&v, p, 7, 1, None).unwrap();
        if pick == Some(3) {
            assert!(matches!(r, ChangeStep::Key(VK_RETURN)))
        } else if pick.is_none() {
            assert_eq!(r, ChangeStep::Arrows(VK_RIGHT, 2));
        } else {
            assert_eq!(r, ChangeStep::Wait);
        }
    }
    v.channel = None;
    v.room = Some(17);
    assert!(c.step(&v, Some((3, 7)), 7, 2, None).is_err());
    v.room = Some(7);
    assert!(matches!(
        c.step(&v, Some((3, 7)), 7, 1, None).unwrap(),
        ChangeStep::Wait
    ));
    assert!(matches!(
        c.step(&v, Some((3, 7)), 7, 2, None).unwrap(),
        ChangeStep::Accepted
    ));
    assert!(c.step(&v, Some((2, 7)), 7, 2, None).is_err());
    c.at -= Duration::from_secs(4);
    assert!(matches!(
        c.step(&v, p, 7, 1, Some(Instant::now())).unwrap(),
        ChangeStep::Refused
    ));
}
