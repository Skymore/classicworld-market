//! Initial passive-capture synchronization. The selector supplies a candidate,
//! never a confirmed location. Only a new server map entry can finish startup.
use super::{Change, ChangeStep, Phase, Result, View, VK_ESCAPE, VK_RETURN};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Connect {
    opened: Option<Instant>,
    initial: Option<u8>,
    attempt: u8,
    reads: u8,
    selecting: Option<Change>,
    last_epoch: u64,
    expected_room: Option<u8>,
    retry_at: Option<Instant>,
    waiting_selector: bool,
}

impl Connect {
    pub(super) fn reattach(epoch: u64) -> Self {
        Self {
            last_epoch: epoch,
            ..Self::default()
        }
    }
    pub(super) fn arrows_sent(&mut self) {
        if let Some(c) = &mut self.selecting {
            c.at = Instant::now();
        }
    }
    pub(super) fn pending(&self) -> bool {
        self.selecting
            .as_ref()
            .is_some_and(|c| matches!(c.phase, Phase::Changing(_)))
    }
    fn known(&self, epoch: u64) -> bool {
        // A resident collector may have resumed on an ordinary portal
        // without observing this session's original channel handshake.
        epoch > self.last_epoch || (self.last_epoch == 0 && self.expected_room.is_none())
    }
    pub(super) fn recover_bindings(epoch: u64, room: u8) -> Self {
        Self {
            last_epoch: epoch,
            expected_room: Some(room),
            ..Self::default()
        }
    }
    pub(super) fn needs_reset(&self, epoch: u64, place: Option<(u8, u8)>, v: &View) -> bool {
        self.selecting.is_none()
            && self.opened.is_none()
            && ((self.known(epoch) && place.is_some())
                || v.channel.is_some_and(|(_, picked, _)| picked.is_some()))
    }
    pub(super) fn status(&self) -> String {
        if let Some(c) = &self.selecting {
            format!("正在连接 {} 线", c.target)
        } else if self.opened.is_some() {
            "正在识别当前频道".into()
        } else {
            "正在连接自由市场".into()
        }
    }
    fn retry(&mut self, close: bool) -> Result<ChangeStep> {
        if self.reads >= 5 {
            return Err("无法识别换线菜单，请确认已进入自由市场".into());
        }
        self.opened = None;
        self.selecting = None;
        self.waiting_selector = false;
        self.retry_at = Some(Instant::now() + Duration::from_millis(300 * u64::from(self.reads)));
        Ok(if close {
            ChangeStep::Key(VK_ESCAPE)
        } else {
            ChangeStep::Wait
        })
    }
    pub(super) fn step(
        &mut self,
        v: &View,
        listening: bool,
        connected: bool,
        place: Option<(u8, u8)>,
        epoch: u64,
    ) -> Result<ChangeStep> {
        use ChangeStep::*;
        if !listening || !connected {
            return Ok(Wait);
        }
        if v.shop || v.leave.is_some() {
            return Err("请先关闭店铺再扫描".into());
        }
        if let (Some(expected), Some((_, room))) = (self.expected_room, place) {
            if expected != room {
                return Err("同步键位时地图已变化".into());
            }
        }
        if let Some(c) = &mut self.selecting {
            if matches!(c.phase, Phase::Changing(_)) {
                if epoch > c.epoch {
                    if let Some((ch, _)) = place {
                        if ch != c.target {
                            return Err("实际频道与目标频道不一致".into());
                        }
                        if !v.menu && v.channel.is_none() {
                            return Ok(Accepted);
                        }
                    } else if c.at.elapsed() > Duration::from_secs(3) {
                        return Err("请进入自由市场后再扫描".into());
                    }
                }
                if c.at.elapsed() > Duration::from_secs(6) {
                    if epoch != c.epoch {
                        return Err("未确认换线结果，已保留扫描进度".into());
                    }
                    if self.attempt >= 3 {
                        return Err("尝试了 3 个频道，未收到新地图".into());
                    }
                    self.opened = None;
                    self.selecting = None;
                    self.waiting_selector = false;
                    self.reads = 0;
                    self.retry_at = Some(Instant::now() + Duration::from_millis(300));
                    if v.menu || v.channel.is_some() {
                        return Ok(Key(VK_ESCAPE));
                    }
                }
                return Ok(Wait);
            }
            if epoch != c.epoch {
                return Err("选择频道时连接已变化".into());
            }
            if c.selection_expired() {
                // No Return was sent, so this does not consume a channel.
                self.attempt = self.attempt.saturating_sub(1);
                return self.retry(v.menu || v.channel.is_some());
            }
            return c.select(v);
        }

        if let Some((ch, _)) = place.filter(|_| self.known(epoch)) {
            if !(1..=40).contains(&ch) {
                return Err("不支持的频道".into());
            }
            if v.menu || v.channel.is_some() {
                if self.opened.take().is_some() {
                    return Ok(Key(VK_ESCAPE));
                }
                return Ok(Wait);
            }
            return Ok(Accepted);
        }
        if epoch != self.last_epoch {
            return Err("请进入自由市场后再扫描".into());
        }
        if self.retry_at.is_some_and(|t| Instant::now() < t) {
            return Ok(Wait);
        }
        if self.opened.is_none() {
            self.reads += 1;
            self.opened = Some(Instant::now());
            if !v.menu && v.channel.is_none() {
                return Ok(Key(VK_ESCAPE));
            }
        }
        if let Some((ch, picked, n)) = v.channel {
            if picked.is_some() || !(1..=40).contains(&ch) || n < 40 {
                return Err("频道选择状态不明确，已停止".into());
            }
            // The previous connection could have changed without a decoded map.
            // Read its actual channel again; never count it as a successful scan.
            let base = *self.initial.get_or_insert(ch);
            let target = loop {
                if self.attempt >= 3 {
                    return Err("未能建立新的频道连接".into());
                }
                self.attempt += 1;
                let next = (base - 1 + self.attempt) % 40 + 1;
                if next != ch {
                    break next;
                }
            };
            let mut c = Change::new(ch, target, epoch);
            c.phase = Phase::Select;
            let step = c.select(v)?;
            self.selecting = Some(c);
            return Ok(step);
        }
        if v.menu && !self.waiting_selector {
            self.waiting_selector = true;
            self.opened = Some(Instant::now());
            return Ok(Key(VK_RETURN));
        }
        if self
            .opened
            .is_some_and(|t| t.elapsed() > Duration::from_secs(2))
        {
            return self.retry(v.menu);
        }
        Ok(Wait)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{VK_LEFT, VK_RIGHT};
    use super::*;
    use ChangeStep::*;
    fn read(c: &mut Connect, v: &View) -> Result<ChangeStep> {
        c.step(v, true, true, None, 0)
    }
    fn selector(ch: u8, pick: Option<u8>) -> View {
        View {
            channel: Some((ch, pick, 40)),
            ..Default::default()
        }
    }
    #[test]
    fn missing_panel_stale_selection_and_disconnected_handoff_retry() -> Result<()> {
        let mut c = Connect::default();
        let field = View::default();
        let menu = View {
            menu: true,
            ..Default::default()
        };
        assert!(c.needs_reset(0, None, &selector(1, Some(7))));
        assert_eq!(read(&mut c, &menu)?, Key(VK_RETURN));
        c.opened = Some(Instant::now() - Duration::from_secs(3));
        assert_eq!(read(&mut c, &field)?, Wait);
        assert_eq!(read(&mut c, &field)?, Wait);
        c.retry_at = None;
        assert_eq!(read(&mut c, &selector(1, None))?, Arrows(VK_RIGHT, 1));
        c.selecting.as_mut().unwrap().at -= Duration::from_secs(4);
        assert_eq!(read(&mut c, &selector(1, None))?, Key(VK_ESCAPE));
        c.retry_at = None;
        assert_eq!(read(&mut c, &selector(1, None))?, Arrows(VK_RIGHT, 1));
        assert_eq!(read(&mut c, &selector(1, Some(2)))?, Key(VK_RETURN));
        c.selecting.as_mut().unwrap().at -= Duration::from_secs(8);
        assert_eq!(c.step(&field, true, false, None, 0)?, Wait);
        assert_eq!(c.step(&field, true, true, Some((2, 7)), 1)?, Accepted);
        Ok(())
    }
    #[test]
    fn automatic_connection_all_channels_requires_verified_map() -> Result<()> {
        let field = View::default();
        for ch in 1..=40 {
            let mut c = Connect::default();
            assert_eq!(c.step(&field, false, true, None, 0)?, Wait);
            assert_eq!(c.step(&field, true, false, None, 0)?, Wait);
            assert_eq!(read(&mut c, &field)?, Key(VK_ESCAPE));
            let menu = View {
                menu: true,
                ..Default::default()
            };
            assert_eq!(read(&mut c, &menu)?, Key(VK_RETURN));
            assert_eq!(read(&mut c, &menu)?, Wait);
            let target = ch % 40 + 1;
            let dir = if ch < 40 { VK_RIGHT } else { VK_LEFT };
            let mut at = ch;
            assert_eq!(
                read(&mut c, &selector(ch, None))?,
                Arrows(dir, ch.abs_diff(target))
            );
            assert_eq!(read(&mut c, &selector(ch, None))?, Wait);
            while at != target {
                at = if at < target { at + 1 } else { at - 1 };
                assert_eq!(
                    read(&mut c, &selector(ch, Some(at)))?,
                    if at == target { Key(VK_RETURN) } else { Wait }
                );
            }
            assert_eq!(read(&mut c, &field)?, Wait);
            assert_eq!(c.step(&field, true, true, Some((target, 0)), 0)?, Wait);
            assert_eq!(c.step(&field, true, true, Some((target, 0)), 1)?, Accepted);
            assert!(c.step(&field, true, true, Some((ch, 0)), 1).is_err());
        }
        Ok(())
    }
    #[test]
    fn refusals_use_three_distinct_candidates_only() -> Result<()> {
        let mut c = Connect::default();
        for next in 2..=4 {
            c.retry_at = None;
            assert_eq!(read(&mut c, &View::default())?, Key(VK_ESCAPE));
            assert_eq!(
                read(&mut c, &selector(1, None))?,
                Arrows(VK_RIGHT, next - 1)
            );
            for at in 2..=next {
                assert_eq!(
                    read(&mut c, &selector(1, Some(at)))?,
                    if at == next { Key(VK_RETURN) } else { Wait }
                );
            }
            c.selecting.as_mut().unwrap().at -= Duration::from_secs(7);
            assert_eq!(read(&mut c, &View::default()).is_err(), next == 4);
        }
        Ok(())
    }
    #[test]
    fn binding_retry_must_advance_epoch_in_same_room() -> Result<()> {
        let mut c = Connect::recover_bindings(8, 9);
        assert_eq!(
            c.step(&View::default(), true, true, Some((20, 9)), 8)?,
            Key(VK_ESCAPE)
        );
        assert_eq!(
            c.step(&selector(20, None), true, true, Some((20, 9)), 8)?,
            Arrows(VK_RIGHT, 1)
        );
        assert_eq!(
            c.step(&selector(20, Some(21)), true, true, Some((20, 9)), 8)?,
            Key(VK_RETURN)
        );
        assert_eq!(
            c.step(&View::default(), true, true, Some((20, 9)), 8)?,
            Wait
        );
        assert!(c
            .step(&View::default(), true, true, Some((21, 3)), 9)
            .is_err());
        assert_eq!(
            c.step(&View::default(), true, true, Some((21, 9)), 9)?,
            Accepted
        );
        Ok(())
    }
    #[test]
    fn disconnection_requires_fresh_evidence_and_a_resident_portal_is_usable() -> Result<()> {
        let v = View::default();
        let mut c = Connect::default();
        assert_eq!(c.step(&v, true, false, Some((5, 6)), 0)?, Wait);
        assert_eq!(c.step(&v, true, true, Some((5, 6)), 0)?, Accepted);
        let mut c = Connect::reattach(7);
        assert_eq!(c.step(&v, true, true, None, 7)?, Key(VK_ESCAPE));
        assert_eq!(
            c.step(&selector(5, None), true, true, None, 7)?,
            Arrows(VK_RIGHT, 1)
        );
        assert!(!c.pending());
        assert_eq!(
            c.step(&selector(5, Some(6)), true, true, None, 7)?,
            Key(VK_RETURN)
        );
        assert!(c.pending());
        assert_eq!(c.step(&v, true, true, Some((6, 6)), 7)?, Wait);
        assert_eq!(c.step(&v, true, true, Some((6, 6)), 8)?, Accepted);
        Ok(())
    }
    #[test]
    fn no_blind_confirmation_or_unnecessary_switch() -> Result<()> {
        let mut c = Connect::default();
        assert_eq!(
            c.step(&View::default(), true, true, Some((4, 18)), 1)?,
            Accepted
        );
        assert!(read(&mut c, &selector(2, Some(3))).is_err());
        assert!(read(
            &mut c,
            &View {
                shop: true,
                ..Default::default()
            }
        )
        .is_err());
        let mut c = Connect::default();
        for attempt in 1..=5 {
            c.retry_at = None;
            assert_eq!(read(&mut c, &View::default())?, Key(VK_ESCAPE));
            c.opened = Some(Instant::now() - Duration::from_secs(3));
            assert_eq!(read(&mut c, &View::default()).is_err(), attempt == 5);
        }
        Ok(())
    }
}
