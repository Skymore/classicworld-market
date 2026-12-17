//! Last-resort shop_field_recovery.py fallback. Only ordinary scanning may
//! use it, and only after a saved visitor receipt. No pixels go to disk.
use super::{
    recovery::{components, Overlay},
    stall_match, Point, Result, Rgba,
};
use crate::route::{Feed, Ticket, Visitor};
use std::time::{Duration, Instant};

/// Ordinary visits only. Purchases always require a visible window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fast {
    Wait(Duration),
    Escape,
    Closed,
    Capture,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Visual {
    Wait(Duration),
    Escape(Duration),
    Leave(Point),
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attempt {
    Keyboard,
    DismissedMenu,
    Button,
    Retry,
}
struct VisualClose {
    attempt: Attempt,
    since: Instant,
    clear: u8,
}

#[derive(Default)]
pub(super) struct Field {
    visual: Option<VisualClose>,
    before: Vec<u8>,
    // Lazy: the packet path never needs field downsampling.
    reference: Option<Vec<u8>>,
    clear: u8,
    late_clear: u8,
    vanished: bool,
    checking: Option<Instant>,
    pub escape_sent: bool,
    pub retried_leave: bool,
}
impl Field {
    /// Poll before and after capture. The packet head start is an upper bound,
    /// never a mandatory delay after a complete 0x57a/0x57b pair.
    pub(super) fn preflight(&self, feed: &Feed, ticket: Ticket, elapsed: Duration) -> Result<Fast> {
        const HEAD_START: Duration = Duration::from_millis(300);
        let state = feed.lock().unwrap().visitor(ticket)?;
        Ok(match state {
            Some(Visitor::Closed) => Fast::Closed,
            Some(Visitor::Open) if !self.escape_sent => Fast::Escape,
            _ if !self.escape_sent && elapsed < HEAD_START => {
                Fast::Wait((HEAD_START - elapsed).min(Duration::from_millis(25)))
            }
            _ => Fast::Capture,
        })
    }
    pub(super) fn visual_active(&self) -> bool {
        self.visual.is_some()
    }

    /// Use only with a saved visit and a fresh full-frame check. A late
    /// acknowledgement on the same ticket takes priority over every action.
    pub(super) fn visual_close(&mut self, overlay: Option<Overlay>) -> Result<Visual> {
        self.visual_at(overlay, Instant::now())
    }

    fn visual_at(&mut self, overlay: Option<Overlay>, now: Instant) -> Result<Visual> {
        const POLL: Duration = Duration::from_millis(20);
        let Some(state) = self.visual.as_mut() else {
            if !matches!(overlay, Some(Overlay::Visitor(_))) {
                return Err("未找到唯一访客窗口，已保留进度".into());
            }
            self.visual = Some(VisualClose {
                attempt: Attempt::Keyboard,
                since: now,
                clear: 0,
            });
            return Ok(Visual::Escape(POLL));
        };
        let button = match overlay {
            None => {
                state.clear += 1;
                if state.clear == 2 {
                    self.visual = None;
                    return Ok(Visual::Closed);
                }
                return Ok(Visual::Wait(POLL));
            }
            Some(Overlay::Visitor(p)) => p,
            Some(Overlay::Menu) if state.attempt == Attempt::Keyboard => {
                // Escape may have reached the game after the visitor closed.
                // Never count disappearance of the menu itself as a close.
                state.clear = 0;
                state.attempt = Attempt::DismissedMenu;
                state.since = now;
                return Ok(Visual::Escape(Duration::from_millis(120)));
            }
            Some(_) => return Err("离店时窗口已变化，已保留进度".into()),
        };
        state.clear = 0;
        let elapsed = now.saturating_duration_since(state.since);
        state.attempt = match state.attempt {
            Attempt::Keyboard if elapsed < Duration::from_millis(1200) => {
                return Ok(Visual::Wait(POLL));
            }
            Attempt::Keyboard | Attempt::DismissedMenu => Attempt::Button,
            Attempt::Button | Attempt::Retry if elapsed < Duration::from_secs(3) => {
                return Ok(Visual::Wait(POLL));
            }
            Attempt::Button => {
                self.retried_leave = true;
                Attempt::Retry
            }
            Attempt::Retry => return Err("离店按钮重试后访客窗口仍在，已保留进度".into()),
        };
        state.since = now;
        // The input adapter must recapture and verify this exact button again.
        Ok(Visual::Leave(button))
    }

    pub fn arm(&mut self, before: Vec<u8>) {
        *self = Self {
            before,
            ..Self::default()
        };
    }
    /// Valid only on this frame: another recognized stall is still rendered
    /// and the clicked stall cannot be reacquired at its original position.
    pub(super) fn stall_vanished(&mut self, vanished: bool) {
        self.vanished = vanished;
    }

    /// A saved list may arrive long before its UI in a busy VM. Never infer
    /// closure from an early field frame or a single disappearance.
    pub(super) fn late_entry(
        &mut self,
        f: &Rgba,
        blocked: bool,
        elapsed: Duration,
    ) -> Result<bool> {
        let vanished = std::mem::take(&mut self.vanished);
        if elapsed < Duration::from_millis(1600 + 6000) {
            self.late_clear = 0;
            return Ok(false);
        }
        if blocked
            || self.before.len() != f.width * f.height * 4
            || !(vanished || self.matches(f)?)
        {
            self.late_clear = 0;
            return Err("未确认店铺是否关闭，已保留进度".into());
        }
        self.late_clear = self.late_clear.saturating_add(1);
        Ok(self.late_clear >= 2)
    }

    fn matches(&mut self, f: &Rgba) -> Result<bool> {
        let old = Rgba::new(&self.before, f.width, f.height)?;
        if !matches!((f.width, f.height), (1920, 1080) | (1366, 768)) {
            return Ok(false);
        }
        let reference = self.reference.get_or_insert_with(|| {
            let pixels = stall_match::field(&old);
            if textured(&pixels) {
                pixels
            } else {
                Vec::new()
            }
        });
        Ok(!reference.is_empty() && same(&old, f, reference))
    }

    pub fn observe(&mut self, f: &Rgba, blocked: bool) -> Result<bool> {
        self.checking.get_or_insert_with(Instant::now);
        self.clear =
            if !blocked && self.before.len() == f.width * f.height * 4 && self.matches(f)? {
                self.clear.saturating_add(1)
            } else {
                0
            };
        if self.clear >= 2 {
            return Ok(true);
        }
        if self
            .checking
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(4))
        {
            return Err("等待离店确认超时，已保留进度".into());
        }
        Ok(false)
    }
}
fn textured(rgb: &[u8]) -> bool {
    let mut sum = 0_u64;
    let mut squares = 0_u64;
    for p in rgb.as_chunks::<4>().0 {
        for &channel in &p[..3] {
            let c = u64::from(channel);
            sum += c;
            squares += c * c;
        }
    }
    let n = 3 * (rgb.len() / 4) as u64;
    squares * n >= sum * sum + 625 * n * n
}
fn anchored(a: &Rgba, b: &Rgba) -> bool {
    let left = a.width / 2 - 386;
    let mut n = [0; 3];
    for y in a.height - 58..a.height - 48 {
        for x in left..left + 43 {
            let p = a.rgb(x, y);
            let q = b.rgb(x, y);
            let blue = |(r, g, b): (u8, u8, u8)| {
                r.abs_diff(51) < 8 && g.abs_diff(85) < 8 && b.abs_diff(119) < 8
            };
            n[0] += i32::from(blue(p));
            n[1] += i32::from(blue(q));
            n[2] += i32::from(
                p.0.abs_diff(q.0) > 40 || p.1.abs_diff(q.1) > 40 || p.2.abs_diff(q.2) > 40,
            );
        }
    }
    n[0] > 301 && n[1] > 301 && n[2] * 100 < 860
}
fn same(a: &Rgba, b: &Rgba, old: &[u8]) -> bool {
    let (w, h) = (a.width, a.height);
    if (w, h) != (b.width, b.height) || !matches!((w, h), (1920, 1080) | (1366, 768)) {
        return false;
    }
    let mask = anchored(a, b);
    let chat_x = (w / 2 - 398) * 960 / w..(w / 2 + 155) * 960 / w;
    let chat_y = (h - 134) * 540 / h..(h - 64) * 540 / h;
    let new = stall_match::field(b);
    if !textured(&new) {
        return false;
    }
    // INTER_AREA from 960x540 to 60x34. Rows may overlap two tiles;
    // integer weights in 1/34ths keep the 25% boundary exact.
    let mut tiles = vec![0usize; 60 * 34];
    let mut changed = 0;
    for (i, (p, q)) in old
        .as_chunks::<4>()
        .0
        .iter()
        .zip(new.as_chunks::<4>().0)
        .enumerate()
    {
        if !(0..3).any(|j| p[j].abs_diff(q[j]) > 40) {
            continue;
        }
        let (x, y) = (i % 960, i / 960);
        if mask && chat_x.contains(&x) && chat_y.contains(&y) {
            continue;
        }
        changed += 1;
        let tile = (y * 34 / 540) * 60 + x / 16;
        let portion = (540 - y * 34 % 540).min(34);
        tiles[tile] += portion;
        if portion < 34 {
            tiles[tile + 60] += 34 - portion;
        }
    }
    changed * 100 < 960 * 540 * 8
        && !components(
            tiles.into_iter().map(|v| 4 * v > 16 * 540).collect(),
            60,
            |_, _, w, h, area| {
                area > 16 && !(area <= 64 && w <= 10 && h <= 10 && area * 10 < w * h * 7)
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn visual_escape_requires_a_visitor_and_two_consecutive_clear_frames() -> Result<()> {
        let mut field = Field::default();
        let at = Instant::now();
        let ms = Duration::from_millis;
        let visitor = Some(Overlay::Visitor((4, 8)));
        for unexpected in [
            None,
            Some(Overlay::Menu),
            Some(Overlay::Notice),
            Some(Overlay::Profile((4, 8))),
        ] {
            assert!(field.visual_at(unexpected, at).is_err());
            assert!(!field.visual_active());
        }
        assert_eq!(field.visual_at(visitor, at)?, Visual::Escape(ms(20)));
        assert!(field.visual_active());
        assert_eq!(field.visual_at(None, at + ms(20))?, Visual::Wait(ms(20)));
        assert_eq!(field.visual_at(visitor, at + ms(40))?, Visual::Wait(ms(20)));
        assert_eq!(field.visual_at(None, at + ms(60))?, Visual::Wait(ms(20)));
        assert_eq!(field.visual_at(None, at + ms(80))?, Visual::Closed);
        assert!(!field.visual_active());
        Ok(())
    }
    #[test]
    fn visual_close_rechecks_the_latest_button_and_retries_only_once() -> Result<()> {
        let mut field = Field::default();
        let at = Instant::now();
        let ms = Duration::from_millis;
        let visitor = Some(Overlay::Visitor((4, 8)));
        let moved = Some(Overlay::Visitor((21, 15)));
        assert_eq!(field.visual_at(visitor, at)?, Visual::Escape(ms(20)));
        assert_eq!(
            field.visual_at(visitor, at + ms(1199))?,
            Visual::Wait(ms(20))
        );
        assert_eq!(
            field.visual_at(moved, at + ms(1200))?,
            Visual::Leave((21, 15))
        );
        assert_eq!(field.visual_at(moved, at + ms(4199))?, Visual::Wait(ms(20)));
        assert_eq!(
            field.visual_at(visitor, at + ms(4200))?,
            Visual::Leave((4, 8))
        );
        assert!(field.retried_leave);
        assert!(field.visual_at(visitor, at + ms(7200)).is_err());
        Ok(())
    }
    #[test]
    fn dismissing_a_game_menu_neither_confirms_exit_nor_repeats_escape() -> Result<()> {
        let mut field = Field::default();
        let at = Instant::now();
        let ms = Duration::from_millis;
        let visitor = Some(Overlay::Visitor((4, 8)));
        assert_eq!(field.visual_at(visitor, at)?, Visual::Escape(ms(20)));
        assert_eq!(
            field.visual_at(Some(Overlay::Menu), at + ms(20))?,
            Visual::Escape(ms(120))
        );
        assert!(field.visual_at(Some(Overlay::Menu), at + ms(140)).is_err());
        field.arm(Vec::new());
        assert!(!field.visual_active());
        field.visual_at(visitor, at)?;
        field.visual_at(Some(Overlay::Menu), at + ms(20))?;
        assert_eq!(
            field.visual_at(visitor, at + ms(140))?,
            Visual::Leave((4, 8))
        );
        Ok(())
    }
    #[test]
    fn preflight_skips_capture_on_receipt_and_never_repeats_escape() -> Result<()> {
        let mut field = Field::default();
        let feed = Feed::default();
        let ticket = {
            let mut t = feed.lock().unwrap();
            t.enter("a", Some((1, 80002002)), true);
            t.ticket()
        };
        let ms = Duration::from_millis;
        assert_eq!(field.preflight(&feed, ticket, ms(0))?, Fast::Wait(ms(25)));
        assert_eq!(field.preflight(&feed, ticket, ms(295))?, Fast::Wait(ms(5)));
        assert_eq!(field.preflight(&feed, ticket, ms(300))?, Fast::Capture);
        {
            let mut t = feed.lock().unwrap();
            let mut open = [0; 23];
            open[..3].copy_from_slice(&[0x7a, 5, 2]);
            open[18] = 1;
            open[20] = b'A';
            t.shop_signal(&open);
            t.shops += 1;
            t.listing = serde_json::json!({"complete":true,"items":[]});
            t.shop_signal(&[0x7b, 5, 0, 0, 0, 0, 0, 0]);
        }
        // Both the pre-render and delayed post-render polls recognize an opening.
        assert_eq!(field.preflight(&feed, ticket, ms(8))?, Fast::Escape);
        assert_eq!(field.preflight(&feed, ticket, ms(330))?, Fast::Escape);
        field.escape_sent = true;
        assert_eq!(field.preflight(&feed, ticket, ms(1600))?, Fast::Capture);
        feed.lock()
            .unwrap()
            .shop_signal(&[0x7a, 5, 3, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(field.preflight(&feed, ticket, ms(1650))?, Fast::Closed);
        assert_eq!(
            Field::default().preflight(&feed, ticket, ms(20))?,
            Fast::Closed
        );
        feed.lock().unwrap().receipt_gap();
        assert!(field.preflight(&feed, ticket, ms(1700)).is_err());
        assert!(field.reference.is_none());
        Ok(())
    }
    #[test]
    fn late_entry_requires_two_post_grace_frames_and_never_reuses_disappearance() -> Result<()> {
        let mut field = Field::default();
        let data = vec![0; 1366 * 768 * 4];
        field.arm(data.clone());
        let f = Rgba::new(&data, 1366, 768)?;
        let ms = Duration::from_millis;
        field.stall_vanished(true);
        assert!(!field.late_entry(&f, false, ms(7599))?);
        field.stall_vanished(true);
        assert!(!field.late_entry(&f, false, ms(7600))?);
        assert!(field.late_entry(&f, false, ms(7750)).is_err());
        field.stall_vanished(true);
        assert!(field.late_entry(&f, true, ms(7900)).is_err());
        for elapsed in [8050, 8200] {
            field.stall_vanished(true);
            assert_eq!(field.late_entry(&f, false, ms(elapsed))?, elapsed == 8200);
        }
        field.checking = Some(Instant::now() - Duration::from_secs(4));
        assert!(field.observe(&f, false).is_err());
        Ok(())
    }
    #[test]
    fn only_two_clear_field_frames_can_resolve_the_fallback() -> Result<()> {
        let (w, h) = (1366, 768);
        let mut data = vec![0; w * h * 4];
        for (i, p) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            p.fill(if i % w < 600 { 40 } else { 200 });
        }
        let mut proof = Field::default();
        proof.arm(data.clone());
        let f = Rgba::new(&data, w, h)?;
        assert!(!proof.observe(&f, false)?);
        assert!(!proof.observe(&f, true)?);
        assert!(!proof.observe(&f, false)?);
        assert!(proof.observe(&f, false)?);
        // Opaque dialog under 8% of the screen still invalidates the field.
        for y in 200..360 {
            data[4 * (y * w + 730)..4 * (y * w + 920)].fill(0);
        }
        assert!(!proof.observe(&Rgba::new(&data, w, h)?, false)?);
        data.fill(0);
        proof.arm(data.clone());
        assert!(!proof.observe(&Rgba::new(&data, w, h)?, false)?);
        assert_eq!(proof.clear, 0);
        Ok(())
    }
}
