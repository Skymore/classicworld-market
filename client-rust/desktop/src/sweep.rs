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
#[path = "checkout.rs"]
mod checkout;
#[path = "purchase.rs"]
mod purchase;
#[path = "scan_input.rs"]
mod scan_input;
pub use scan_input::Target;
#[path = "scan_recovery.rs"]
mod recovery;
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
        let mut sum = [0i64; 3];
        let mut sum_sq = 0i64;
        for pixel in &self.rgb {
            for (k, &c) in pixel.iter().enumerate() {
                sum[k] += i64::from(c);
                sum_sq += i64::from(c) * i64::from(c);
            }
        }
        let n = self.rgb.len() as i64;
        let energy = n * sum_sq - sum.iter().map(|v| v * v).sum::<i64>();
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
                let mut sample = [0i64; 3];
                let (mut sq, mut dot) = (0i64, 0i64);
                for (j, row) in self.rgb.chunks_exact(self.w).enumerate() {
                    let pos = ((y + j) * f.width + x) * 4;
                    for (q, p) in row
                        .iter()
                        .zip(f.data[pos..pos + 4 * self.w].as_chunks::<4>().0)
                    {
                        for k in 0..3 {
                            let a = i64::from(p[k]);
                            sample[k] += a;
                            sq += a * a;
                            dot += a * i64::from(q[k]);
                        }
                    }
                }
                let strength = n * sq - sample.iter().map(|v| v * v).sum::<i64>();
                let corr = n * dot - (0..3).map(|k| sample[k] * sum[k]).sum::<i64>();
                if strength > 0 && corr as f64 >= 0.88 * (strength as f64 * energy as f64).sqrt() {
                    hits.push(((x + self.w / 2) as i32, (y + self.h / 2) as i32));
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
    fn new(native: bool) -> Result<Self> {
        let images: [&[u8]; 7] = [
            asset!("coin_dialogue_1920"),
            asset!("coin_house_pink_1920"),
            asset!("coin_house_yellow_1920"),
            asset!("coin_house_beige_1920"),
            asset!("coin_house_beige_lower_1920"),
            asset!("coin_house_yellow_variant_1920"),
            asset!("coin_house_beige_visible_1920"),
        ];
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
    let mut found = false;
    let mut stack = Vec::new();
    for i in 0..mask.len() {
        if !std::mem::take(&mut mask[i]) {
            continue;
        }
        stack.push(i);
        let (mut left, mut top, mut right, mut bottom, mut area) = (W, H, 0, 0, 0);
        while let Some(j) = stack.pop() {
            let (x, y) = (j % W, j / W);
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
            area += 1;
            for ny in y.saturating_sub(1)..=(y + 1).min(H - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(W - 1) {
                    let k = ny * W + nx;
                    if std::mem::take(&mut mask[k]) {
                        stack.push(k)
                    }
                }
            }
        }
        let (w, h) = (right - left + 1, bottom - top + 1);
        if right + 1 < W
            && bottom + 1 < H
            && (1268..=1459).contains(&(X + left))
            && (778..=820).contains(&(Y + top))
            && (87..=172).contains(&w)
            && (18..=48).contains(&h)
            && area * 100 >= w * h * 35
        {
            if found {
                return false;
            }
            found = true;
        }
    }
    found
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
                    .find(|t| !self.seen.iter().any(|s| close(*s, *t)))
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
            Closing(p) if !v.shop && v.leave.is_none() => {
                self.seen.push(p);
                self.phase = Search;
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

// Horizontal keys are only issued after a menu reading. Each following
// step requires the highlight to move by one. Map transitions require a
// fresh session/entry epoch; the old channel alone cannot prove success.
struct Change {
    old: u8,
    target: u8,
    epoch: u64,
    phase: Phase,
    at: Instant,
}
#[derive(Debug, PartialEq)]
enum ChangeStep {
    Wait,
    Key(u16),
    Accepted,
    Refused,
}
impl Change {
    fn new(old: u8, target: u8, epoch: u64) -> Self {
        Self {
            old,
            target,
            epoch,
            phase: Phase::Menu,
            at: Instant::now(),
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
        if self.at.elapsed() > Duration::from_secs(15) {
            return Err("频道确认超时，保留进度".into());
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
                return Ok(Refused);
            }
            return Ok(Wait);
        }
        if epoch != self.epoch || place != Some((self.old, room)) {
            return Err("换线前连接变化".into());
        }
        self.select(v)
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
        if let Phase::Confirm(prior, expected) = self.phase {
            if actual == prior {
                return Ok(Wait);
            }
            if actual != expected {
                return Err("频道焦点不符".into());
            }
        } else if picked.is_some() {
            return Err("频道菜单已有选择".into());
        }
        self.at = Instant::now();
        if actual == self.target {
            self.phase = Phase::Changing(self.target);
            return Ok(Key(VK_RETURN));
        }
        let (key, next) = if actual < self.target {
            (VK_RIGHT, actual + 1)
        } else {
            (VK_LEFT, actual - 1)
        };
        self.phase = Phase::Confirm(actual, next);
        Ok(Key(key))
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
    target: Option<Target>,
    size: (i32, i32),
}
const NATIVE: (i32, i32) = (1366, 768);
const FULL: (i32, i32) = (1920, 1080);
fn check_size((w, h): (i32, i32), buying: bool) -> Result<()> {
    if (w, h) == FULL || (!buying && (w, h) == NATIVE) {
        return Ok(());
    }
    let supported = if buying {
        "1920 × 1080"
    } else {
        "1366 × 768 或 1920 × 1080"
    };
    Err(format!("游戏窗口为 {w} × {h}，请调整为 {supported}").into())
}
impl Window {
    fn current(target: Option<Target>) -> Result<Self> {
        if let Some(selected) = target.as_ref() {
            let (hwnd, pid) = selected.identity()?;
            return Ok(Self {
                hwnd,
                pid,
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
    fn act(&self, a: Action) -> Result<()> {
        self.check()?;
        let post = |msg, key, pos| -> Result<()> {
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
) -> Result<String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let tracking = crate::route::Feed::default();
    let finished = AtomicBool::new(false);
    let queue = crate::sync::outbox()?;
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let r = crate::live::capture(
                u64::MAX,
                &queue,
                |_| !finished.load(Ordering::Acquire),
                None,
                Some(&tracking),
            );
            tracking.lock().unwrap().fault = true;
            r
        });
        let mut retries = 0;
        let result = loop {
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
        };
        finished.store(true, Ordering::Release);
        worker.join().map_err(|_| "采集线程异常")??;
        result
    })
}
fn scan(
    cycle: bool,
    send: &mut impl FnMut(String) -> bool,
    route: Option<&crate::route::Feed>,
    trade: Option<&crate::buyer::Trade>,
    selected: Option<Target>,
) -> Result<String> {
    let mut buyer = trade.map(purchase::Purchaser::new).transpose()?;
    let mut plan = Plan::new(cycle);
    let dir = crate::home()?.join("pending");
    let mut reader = Session::default();
    let recoverable = selected.is_some() && trade.is_none() && route.is_some();
    if selected.is_none() {
        for n in (1..=5).rev() {
            if !send(format!("请切换到游戏 · {n} 秒后开始")) {
                return Ok("已取消".into());
            }
            sleep(Duration::from_secs(1))
        }
    }
    let mut window = Window::current(selected)?;
    if recoverable {
        window.ready(send)?;
    } else {
        check_size(window.size, trade.is_some())?;
        window.check()?;
    }
    let mut vision = Vision::new(window.size == NATIVE)?;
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
    // Priority and recent-only purchases navigate their own targets.
    // A local checkpoint alone never authorizes a coordinated room scan.
    let mut assignments = (route.is_some() && trade.is_none())
        .then(crate::assignment::Session::open)
        .transpose()?;
    let initial = if let Some(service) = &mut assignments {
        let assigned = service.claim(saved_tour, send)?;
        assigned.save()?;
        assigned
    } else {
        saved_tour
            .filter(|t| t.round_id.is_none())
            .unwrap_or_default()
    };
    let mut tour = crate::priority::Navigation::new(initial, trade);
    let mut startup = route.map(|_| startup::Connect::default());
    let mut binding_retry = false;
    let mut waiting_bindings = None;
    let mut target = tour.current.room;
    let mut changing: Option<Change> = None;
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
    let mut reached = false;
    let mut portal_wait = None;
    let mut reset_until = Instant::now();
    let mut since = Instant::now();
    let mut saved = None;
    let mut count = 0;
    for _ in 0..if route.is_some() { usize::MAX } else { 2400 } {
        if let Some(service) = &assignments {
            crate::assignment::check()?;
            service.channel(tour.current.channel);
        }
        if tour.recent_done {
            return Ok("近期目标房间已核对完毕".into());
        }
        if trade.is_some_and(|t| !t.valid()) {
            return Ok("本机扫货已停止".into());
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
        if recoverable && (window.ready(send)? || interrupted) {
            interrupted = false;
            if vision.native != (window.size == NATIVE) {
                vision = Vision::new(window.size == NATIVE)?;
            }
            plan = Plan::new(false);
            reader = Session::default();
            recovery = recovery::Recovery::default();
            saved = None;
            reached = false;
            changing = None;
            waiting_bindings = None;
            portal_wait = None;
            last_pulse = None;
            startup = Some(startup::Connect::default());
            since = Instant::now();
            sleep(Duration::from_millis(200));
            continue;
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
        let f = Rgba::new(&data, w, h)?;
        let now = crate::now();
        let step = reader.push(&f, now * 1000.);
        if since.elapsed() > Duration::from_secs(if route.is_some() && !reached { 120 } else { 20 })
        {
            if matches!(plan.phase, Phase::Opening(_))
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
            let (place, pos, shops, fault, epoch, last, keys, grounded, listening, connected) = {
                let track = feed.lock().unwrap();
                (
                    track.place,
                    track.pos,
                    track.shops,
                    track.fault,
                    track.epoch,
                    track.last,
                    track.keys.motion(),
                    track.grounded,
                    track.listening,
                    track.connected,
                )
            };
            if fault {
                return Err("采集已退出".into());
            }
            if position_epoch.replace(epoch) != Some(epoch) {
                last_pulse = None;
                portal_wait = None;
                portal_retries = 0;
            }
            if recoverable {
                let unexpected = plan.phase == Phase::Search && (view.shop || !leave.is_empty());
                let check_overlay = matches!(plan.phase, Phase::Opening(_))
                    && since.elapsed() > Duration::from_millis(550)
                    && !view.shop
                    && shops == last_shop;
                let examine = unexpected
                    || check_overlay
                    || recovery.active()
                    || (startup.is_some()
                        && (view.menu || view.channel.is_some())
                        && startup
                            .as_ref()
                            .is_some_and(|s| s.needs_reset(epoch, place, &view)));
                if examine {
                    let overlay = recovery::detect(
                        &vision,
                        &f,
                        &view,
                        leave.len(),
                        check_overlay || recovery.active(),
                    )?;
                    match recovery.step(overlay)? {
                        recovery::Step::Observe => (),
                        recovery::Step::Dismiss => {
                            observed!(window.menu_key(VK_ESCAPE));
                            sleep(Duration::from_millis(130));
                            continue;
                        }
                        recovery::Step::Wait => {
                            sleep(Duration::from_millis(120));
                            continue;
                        }
                        recovery::Step::Clear => {
                            if matches!(plan.phase, Phase::Opening(_)) {
                                opening_retries += 1;
                                if opening_retries > 2 {
                                    return Err("多次未能进入同一店铺，已保留进度".into());
                                }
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
            }
            if let Some(connect) = &mut startup {
                let action = connect.step(&view, listening, connected, place, epoch)?;
                if !send(connect.status()) {
                    return Ok("已停止".into());
                }
                match action {
                    ChangeStep::Key(key) => observed!(window.menu_key(key)),
                    ChangeStep::Accepted => {
                        let (ch, _) = place.ok_or("未收到市场地图")?;
                        expected = Some(ch);
                        startup = None;
                        since = Instant::now();
                        reset_until = since + Duration::from_millis(1100);
                    }
                    ChangeStep::Wait => (),
                    ChangeStep::Refused => return Err("无法建立市场连接".into()),
                }
                sleep(Duration::from_millis(110));
                continue;
            }
            // On a missed preset snapshot the old scanner obtains exactly one
            // more handshake. Do not guess a movement key or skip this room.
            if let Some((_, room)) = place
                .filter(|(_, r)| *r != target && !reached && changing.is_none() && keys.is_none())
            {
                let started = waiting_bindings.get_or_insert_with(Instant::now);
                if started.elapsed() > Duration::from_secs(4) {
                    if binding_retry {
                        return Err("未收到完整移动键位，请检查游戏键位设置".into());
                    }
                    binding_retry = true;
                    waiting_bindings = None;
                    startup = Some(startup::Connect::recover_bindings(epoch, room));
                    since = Instant::now();
                    continue;
                }
            } else {
                waiting_bindings = None;
            }
            let progress = if changing.is_some() {
                "正在换线".to_string()
            } else if place.is_none() {
                "等待市场地图同步".to_string()
            } else if keys.is_none()
                || (pos.is_none() && place.is_some_and(|(_, room)| room != target))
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
                match change.step(&view, place, target, epoch, last)? {
                    ChangeStep::Key(key) => observed!(window.menu_key(key)),
                    ChangeStep::Wait => (),
                    ChangeStep::Accepted | ChangeStep::Refused => {
                        if place != Some((tour.current.channel, target)) {
                            tour.advance(false, true, trade)?;
                            target = tour.current.room;
                        }
                        expected = place.map(|v| v.0);
                        changing = None;
                        reached = false;
                        plan = Plan::new(false);
                        since = Instant::now();
                        reset_until = since + Duration::from_millis(1650);
                    }
                }
                sleep(Duration::from_millis(140));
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
                            observed!(window.motion(Step::Right, keys));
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
                if next == Step::Portal {
                    portal_at = Instant::now();
                    portal_wait = Some((room, coord))
                }
                let guard = feed.lock().unwrap();
                if guard.place != place
                    || guard.pos != pos
                    || guard.fault
                    || guard.keys.motion() != Some(keys)
                {
                    continue;
                }
                drop(guard);
                last_pulse = Some(stamp);
                if recoverable {
                    observed!(window.walk(feed, target, epoch, next, keys, (coord, stamp)));
                } else {
                    observed!(window.motion(next, keys));
                }
                sleep(Duration::from_millis(match next {
                    Step::Portal => 900,
                    Step::Drop => 450,
                    _ => 100,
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
                changing = Some(Change::new(ch, tour.current.channel, epoch));
                since = Instant::now();
                observed!(window.menu_key(VK_ESCAPE));
                sleep(Duration::from_millis(250));
                continue;
            }
            if tour.current.returning {
                if let Some(service) = &mut assignments {
                    observed!(window.check());
                    service.finish(true)?;
                    tour.current = service.claim(None, send)?;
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
                reached = true;
                any_sign = false;
                opening_retries = 0;
                tour.save()?;
                plan = Plan::new(false);
                if recoverable || trade.is_some() {
                    plan.seen
                        .extend_from_slice(tour.current.visited(window.size));
                }
                reader = Session::default();
                since = Instant::now();
                reset_until = since + Duration::from_secs(2);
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
                        && buyer.visit(&window, feed, shops, epoch, &f, p)?
                    {
                        plan.phase = Phase::Reading(p);
                        since = Instant::now();
                        continue;
                    }
                }
            }
        }
        if plan.phase == Phase::Search {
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
        let a = plan.decide(view)?;
        if matches!(phase, Phase::Closing(_)) && plan.phase == Phase::Search {
            if let Some(b) = &mut buyer {
                b.closed_without_purchase();
            }
        }
        if recoverable && matches!(phase, Phase::Closing(_)) && plan.phase == Phase::Search {
            tour.current.checkpoint(window.size, &plan.seen)?;
            tour.save()?;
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
                target = tour.current.room;
                plan = Plan::new(false);
                reached = false;
                since = Instant::now();
                continue;
            }
            return Ok(format!("扫描结束    已记录 {count} 家"));
        }
        if let Action::Open((x, y)) = a {
            // Detection and motion can span multiple rendered frames. Never
            // carry an old shop or a cropped base through a window drag.
            let (latest, w, h) = observed!(window.capture());
            let frame = Rgba::new(&latest, w, h)?;
            let stable = !menu(&frame)
                && find_channel_menu(&frame).is_err()
                && vision.leave.locate(&frame).is_empty()
                && vision
                    .detect(&frame)
                    .0
                    .into_iter()
                    .any(|(px, py)| x.abs_diff(px) <= 3 && y.abs_diff(py) <= 4);
            if !stable {
                plan.phase = Phase::Search;
                plan.candidate = None;
                sleep(Duration::from_millis(100));
                continue;
            }
        }
        if a != Action::Wait {
            observed!(window.act(a))
        }
        sleep(Duration::from_millis(320))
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
    fn offline_scan_samples() -> Result<()> {
        let Some(list) = std::env::var_os("ONEBANANA_SCAN_SAMPLES") else {
            return Ok(());
        };
        let mut checked = 0;
        let mut stalls = 0;
        let mut leaves = 0;
        for path in std::fs::read_to_string(list)?.lines() {
            let (rgba, w, h) = crate::scanner::decode_png(std::path::Path::new(path))?;
            let size = (w as i32, h as i32);
            check_size(size, false)?;
            let f = Rgba::new(&rgba, w, h)?;
            let v = Vision::new(size == NATIVE)?;
            let hits = v.stalls(&f);
            let exit = v.leave.locate(&f);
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
    fn native_scan_geometry() -> Result<()> {
        assert!(check_size(NATIVE, false).is_ok());
        assert!(check_size(FULL, true).is_ok());
        assert!(check_size(NATIVE, true).is_err());
        assert!(check_size((1280, 720), false)
            .unwrap_err()
            .to_string()
            .contains("1280 × 720"));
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
        } else {
            assert!(matches!(r, ChangeStep::Key(VK_RIGHT)))
        }
    }
    v.channel = None;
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
