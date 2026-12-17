//! Offline visual checks for visitor windows, failed entry notices and
//! accidental character profiles. No input is generated from an absent shop.
use super::{Point, Result, Rgba, View, Vision};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Overlay {
    Visitor(Point),
    Profile(Point),
    Notice,
    Menu,
    Selector,
}

#[derive(Debug, PartialEq)]
pub(super) enum Step {
    Observe,
    Wait,
    Dismiss,
    Clear,
}

#[derive(Default)]
pub(super) struct Recovery {
    previous: Option<Overlay>,
    closing: Option<Instant>,
    frames: u8,
    clear: u8,
}

impl Recovery {
    pub(super) fn active(&self) -> bool {
        self.previous.is_some()
    }
    pub(super) fn poll_delay(&self) -> Duration {
        Duration::from_millis(match self.previous {
            Some(Overlay::Notice) => 30,
            Some(Overlay::Profile(_) | Overlay::Visitor(_)) => 20,
            _ => 120,
        })
    }

    pub(super) fn step(&mut self, current: Option<Overlay>) -> Result<Step> {
        self.step_at(current, Instant::now())
    }

    fn step_at(&mut self, current: Option<Overlay>, now: Instant) -> Result<Step> {
        if !self.active() && current.is_none() {
            return Ok(Step::Observe);
        }
        self.frames = self.frames.saturating_add(1);
        if let Some(sent) = self.closing {
            if current.is_some() && current != self.previous {
                return Err("关闭窗口时画面发生变化，已保留进度".into());
            }
            // shop_window_control.py has distinct post-Esc budgets. A profile
            // or visitor needs two full clear frames, even on a fast machine.
            let notice = self.previous == Some(Overlay::Notice);
            self.clear = if current.is_none() { self.clear + 1 } else { 0 };
            if self.clear >= if notice { 1 } else { 2 } {
                *self = Self::default();
                return Ok(Step::Clear);
            }
            let expired = match self.previous {
                Some(Overlay::Notice) => self.frames >= 12,
                Some(Overlay::Visitor(_) | Overlay::Profile(_)) => {
                    now.saturating_duration_since(sent) >= Duration::from_millis(1200)
                }
                _ => self.frames >= 14,
            };
            if expired {
                return Err("未确认窗口已关闭，已保留进度".into());
            }
            return Ok(Step::Wait);
        }
        if self.frames > 16 {
            return Err("未确认当前窗口，已保留进度".into());
        }
        if current.is_some() && self.previous == current {
            self.closing = Some(now);
            self.frames = 0;
            return Ok(Step::Dismiss);
        }
        self.previous = current;
        if current.is_none() {
            self.frames = 0;
        }
        Ok(Step::Wait)
    }
}

pub(super) fn detect(
    vision: &Vision,
    f: &Rgba,
    view: &View,
    leaves: usize,
    failed_entry: bool,
) -> Result<Option<Overlay>> {
    if leaves > 1 || !vision.owner.locate(f).is_empty() {
        return Err("检测到店主窗口或多个离店按钮，已保留进度".into());
    }
    if view.shop || leaves != 0 {
        if view.menu || view.channel.is_some() || !view.shop || leaves != 1 {
            return Err("无法确认访客窗口，已保留进度".into());
        }
        return Ok(view.leave.map(Overlay::Visitor));
    }
    if view.menu && view.channel.is_some() {
        return Err("无法确认当前菜单".into());
    }
    if view.menu {
        return Ok(Some(Overlay::Menu));
    }
    if view.channel.is_some() {
        return Ok(Some(Overlay::Selector));
    }
    if failed_entry {
        if single_button_notice(f) {
            return Ok(Some(Overlay::Notice));
        }
        if let [p] = vision.profile.locate(f).as_slice() {
            return Ok(Some(Overlay::Profile(*p)));
        }
    }
    Ok(None)
}

// Port of scanner/shop_window_control.py. The message body, grey footer and
// exactly one orange button at the right must all be present in the same frame.
pub(super) fn single_button_notice(f: &Rgba) -> bool {
    let (w, h) = (f.width, f.height);
    let (left, top) = (w * 36 / 100, h * 38 / 100);
    let width = w * 65 / 100 - left;
    let height = h * 58 / 100 - top;
    let mut blue = Vec::with_capacity(width * height);
    for y in top..top + height {
        for x in left..left + width {
            let (r, g, b) = f.rgb(x, y);
            blue.push(b > 150 && g > 105 && r < 110 && b.saturating_sub(r) > 65);
        }
    }
    components(blue, width, |x, y, bw, bh, area| {
        let x = x + left;
        let y = y + top;
        if !(bw * 100 > 16 * w
            && bw * 100 < 21 * w
            && bh * 1000 > 45 * h
            && bh * 1000 < 75 * h
            && area * 100 > bw * bh * 65
            && x * 100 > 38 * w
            && x * 100 < 45 * w
            && y * 100 > 40 * h
            && y * 100 < 50 * h)
        {
            return false;
        }
        let mut grey = 0;
        let mut orange = Vec::with_capacity(bw * (h / 20));
        for row in y + bh + 2..(y + bh + h / 20).min(h) {
            for col in x..x + bw {
                let (r, g, b) = f.rgb(col, row);
                grey += usize::from(r.abs_diff(g) < 12 && g.abs_diff(b) < 12 && r > 175 && r < 245);
                orange.push(r > 180 && g > 65 && g < 190 && b < 110 && r.saturating_sub(g) > 35);
            }
        }
        if orange.is_empty() || grey * 100 < orange.len() * 45 {
            return false;
        }
        let mut buttons = 0;
        let mut right = false;
        components(orange, bw, |bx, _, sw, sh, area| {
            if sw * 1000 > 23 * w
                && sw * 100 < 5 * w
                && sh * 1000 > 9 * h
                && sh * 1000 < 33 * h
                && area * 4 > sw * sh
            {
                buttons += 1;
                right = bx * 100 > 72 * bw;
            }
            buttons > 1
        });
        buttons == 1 && right
    })
}

pub(super) fn components(
    mut mask: Vec<bool>,
    width: usize,
    mut found: impl FnMut(usize, usize, usize, usize, usize) -> bool,
) -> bool {
    let mut stack = Vec::new();
    for i in 0..mask.len() {
        if !std::mem::take(&mut mask[i]) {
            continue;
        }
        stack.push(i);
        let (mut left, mut right, top, mut bottom, mut area) =
            (i % width, i % width, i / width, i / width, 0);
        while let Some(index) = stack.pop() {
            area += 1;
            let (x, y) = (index % width, index / width);
            left = left.min(x);
            right = right.max(x);
            bottom = bottom.max(y);
            for row in y.saturating_sub(1)..=(y + 1).min(mask.len() / width - 1) {
                for col in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                    let j = row * width + col;
                    if std::mem::take(&mut mask[j]) {
                        stack.push(j);
                    }
                }
            }
        }
        if found(left, top, right - left + 1, bottom - top + 1, area) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use market_core::reader::RgbaBuf;
    #[test]
    fn one_escape_only_for_a_stable_window_and_two_clear_frames() -> Result<()> {
        for kind in [
            Overlay::Visitor((4, 5)),
            Overlay::Profile((3, 2)),
            Overlay::Menu,
        ] {
            let mut r = Recovery::default();
            assert_eq!(r.step(None)?, Step::Observe);
            assert_eq!(r.step(Some(kind))?, Step::Wait);
            assert_eq!(r.step(Some(kind))?, Step::Dismiss);
            assert_eq!(r.step(Some(kind))?, Step::Wait);
            assert_eq!(r.step(None)?, Step::Wait);
            assert_eq!(r.step(None)?, Step::Clear);
            assert!(!r.active());
        }
        Ok(())
    }
    #[test]
    fn notice_checks_twelve_fresh_frames_and_never_repeats_escape() -> Result<()> {
        let kind = Some(Overlay::Notice);
        for clears in [false, true] {
            let mut r = Recovery::default();
            assert_eq!(r.step(kind)?, Step::Wait);
            assert_eq!(r.step(kind)?, Step::Dismiss);
            assert_eq!(r.poll_delay(), Duration::from_millis(30));
            for _ in 0..11 {
                assert_eq!(r.step(kind)?, Step::Wait);
            }
            if clears {
                assert_eq!(r.step(None)?, Step::Clear);
            } else {
                assert!(r.step(kind).is_err());
            }
        }
        Ok(())
    }
    #[test]
    fn profile_and_visitor_use_elapsed_time_and_reject_another_overlay() -> Result<()> {
        let start = Instant::now();
        for kind in [
            Some(Overlay::Visitor((5, 6))),
            Some(Overlay::Profile((7, 8))),
        ] {
            let mut r = Recovery::default();
            assert_eq!(r.step_at(kind, start)?, Step::Wait);
            assert_eq!(r.step_at(kind, start)?, Step::Dismiss);
            assert_eq!(r.poll_delay(), Duration::from_millis(20));
            for tick in 1..60 {
                assert_eq!(
                    r.step_at(kind, start + Duration::from_millis(tick * 20))?,
                    Step::Wait
                );
            }
            assert!(r
                .step_at(Some(Overlay::Menu), start + Duration::from_millis(1199))
                .is_err());
            assert!(r
                .step_at(kind, start + Duration::from_millis(1200))
                .is_err());
        }
        Ok(())
    }
    #[test]
    fn profile_and_owner_are_distinct() -> Result<()> {
        let v = Vision::new(false)?;
        let mut f = RgbaBuf::filled(500, 300, [0; 3]);
        for (y, p) in [(70, &v.profile), (140, &v.owner)] {
            for (i, c) in p.rgb.iter().enumerate() {
                f.set(100 + i % p.w, y + i / p.w, *c);
            }
            let result = detect(&v, &f.view(), &View::default(), 0, true);
            if y == 70 {
                assert!(matches!(result, Ok(Some(Overlay::Profile(_)))));
            } else {
                assert!(result.is_err());
            }
        }
        Ok(())
    }
    #[test]
    fn only_a_single_button_at_the_right_is_a_notice() {
        let mut image = RgbaBuf::filled(1920, 1080, [0; 3]);
        for y in 455..565 {
            for x in 780..1140 {
                image.set(x, y, if y < 515 { [45, 160, 222] } else { [201; 3] });
            }
        }
        assert!(!single_button_notice(&image.view()));
        for left in [1060, 870] {
            for y in 525..545 {
                for x in left..left + 58 {
                    image.set(x, y, [232, 125, 33]);
                }
            }
            assert_eq!(single_button_notice(&image.view()), left == 1060);
        }
    }
}
