//! Closed-loop motion used by the ordinary room scanner. Each action must
//! have a receipt in the corresponding map. Mirrors free_market_route.py.
use super::{exit, floor, target_floor, Point, Step, DOWN_TO, FLOORS, UP_TO};
use crate::sweep::scan_input::{draw, triangular};
use crate::Result;
use std::time::{Duration, Instant};

const GAP: Duration = Duration::from_millis(650);
const FINAL_WAIT: Duration = Duration::from_millis(1800);
const CLIMB_LIMIT: Duration = Duration::from_secs(5);
const KEY_UP_GRACE: Duration = Duration::from_millis(30);

fn pulse_ms(distance: f64, speed: f64, factor: f64) -> u64 {
    (((distance - 5.) * factor / speed).clamp(0.04, 0.65) * 1000.).round() as u64
}

#[derive(Clone, Copy)]
struct Hold {
    last: (Point, Instant),
    feedback: Instant,
    progress: Instant,
    prediction: Option<f64>,
    landed: bool,
    deadline: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Arrival {
    Room(u8),
    Local(Point),
    Drop,
    Climb,
    Walk(Step),
}
fn arrival(room: u8, target: u8, at: Point, step: Step) -> Option<Arrival> {
    Some(match step {
        Step::Portal if room == 0 => {
            let index = floor(at.1)?;
            match index.cmp(&target_floor(target)?) {
                std::cmp::Ordering::Less => Arrival::Local((UP_TO[index], FLOORS[index + 1])),
                std::cmp::Ordering::Greater => {
                    Arrival::Local((DOWN_TO[index - 1], FLOORS[index - 1]))
                }
                std::cmp::Ordering::Equal => Arrival::Room(target),
            }
        }
        Step::Portal => Arrival::Room(0),
        Step::Climb => Arrival::Climb,
        Step::Drop => Arrival::Drop,
        Step::Left | Step::Right => Arrival::Walk(step),
        Step::Scan => return None,
    })
}
#[derive(Clone, Copy)]
struct Pending {
    submitted: bool,
    arrival: Arrival,
    room: u8,
    target: u8,
    epoch: u64,
    origin: (Point, Instant),
    started: Instant,
    released: Instant,
    releasing: Option<Instant>,
    distance: Option<f64>,
    hold: Option<Hold>,
}
pub struct Motion {
    pending: Option<Pending>,
    speed: f64,
    retries: u8,
    drops: u8,
    drop_limit: u8,
    climb_since: Option<Instant>,
    stalled: u8,
    pulses: u8,
}
impl Default for Motion {
    fn default() -> Self {
        Self {
            pending: None,
            speed: 220.,
            retries: 0,
            drops: 0,
            drop_limit: 0,
            climb_since: None,
            stalled: 0,
            pulses: 0,
        }
    }
}
impl Motion {
    pub fn speed(&self) -> f64 {
        self.speed
    }
    pub fn begin(
        &mut self,
        room: u8,
        target: u8,
        epoch: u64,
        origin: (Point, Instant),
        step: Step,
    ) -> Result<()> {
        if self.pending.is_some() {
            return Err("上一移动动作尚未确认".into());
        }
        if super::next(room, target, origin.0) != Some(step) {
            return Err("移动目标已改变".into());
        }
        let arrival = arrival(room, target, origin.0, step).ok_or("未确认移动目的地")?;
        if arrival == Arrival::Drop {
            if self.drops == 0 {
                self.drop_limit = 3 + (draw() * 3.) as u8;
            }
            if self.drops >= self.drop_limit {
                return Err("下跳未抵达出口层，已保留进度".into());
            }
        }
        if matches!(arrival, Arrival::Walk(_)) && self.pulses >= 64 {
            return Err("未能走到目标位置，已保留进度".into());
        }
        let started = Instant::now();
        if arrival != Arrival::Climb {
            self.climb_since = None;
        }
        let distance = match arrival {
            Arrival::Walk(direction) => {
                Some(super::distance(room, target, origin.0, direction).ok_or("未确认移动距离")?)
            }
            _ => None,
        };
        let deadline = if arrival == Arrival::Climb {
            let limit = *self.climb_since.get_or_insert(started) + CLIMB_LIMIT;
            if limit <= started {
                return Err("爬梯后未确认入口平台，已保留进度".into());
            }
            Some(limit)
        } else {
            distance
                .filter(|&d| d > 60_f64.max(self.speed() * 0.25))
                .map(|d| started + Duration::from_secs_f64((d * 0.015).clamp(1., 12.)))
        };
        let hold = deadline.map(|deadline| Hold {
            last: origin,
            feedback: started,
            progress: started,
            prediction: None,
            landed: false,
            deadline,
        });
        self.pending = Some(Pending {
            submitted: false,
            arrival,
            room,
            target,
            epoch,
            origin,
            started,
            released: started,
            releasing: None,
            distance,
            hold,
        });
        Ok(())
    }
    /// free_market_route.Motion distinguishes short horizontal corrections
    /// from long feedback-controlled holds. Randomness changes duration only.
    pub(crate) fn tap_ms(&self) -> Result<Option<u64>> {
        let p = self.pending.ok_or("未确认移动动作")?;
        Ok(match p.arrival {
            Arrival::Room(_) | Arrival::Local(_) => {
                Some(triangular(0.11, 0.26, 0.16).as_millis() as u64)
            }
            Arrival::Drop => Some(triangular(0.11, 0.24, 0.16).as_millis() as u64),
            Arrival::Climb => None,
            Arrival::Walk(_) if p.hold.is_some() => None,
            Arrival::Walk(_) => Some(pulse_ms(
                p.distance.ok_or("未确认移动距离")?,
                self.speed(),
                0.82 + draw() * 0.13,
            )),
        })
    }
    pub(crate) fn poll_ms(&self) -> u64 {
        match self.pending.map(|p| p.arrival) {
            Some(Arrival::Room(_) | Arrival::Local(_)) => 100,
            Some(Arrival::Drop) => 80,
            Some(Arrival::Climb)
                if self
                    .pending
                    .is_some_and(|p| p.hold.is_some_and(|h| h.landed)) =>
            {
                0
            }
            _ => 25,
        }
    }
    pub(crate) fn holding(
        &mut self,
        pos: Option<(Point, Instant)>,
        grounded: bool,
    ) -> Result<bool> {
        self.holding_at(pos, grounded, Instant::now())
    }
    fn holding_at(
        &mut self,
        pos: Option<(Point, Instant)>,
        grounded: bool,
        now: Instant,
    ) -> Result<bool> {
        let p = self.pending.as_mut().ok_or("未确认移动动作")?;
        let h = p.hold.as_mut().ok_or("未确认持续移动动作")?;
        let (point, stamp) = pos.ok_or("移动坐标中断，已松开按键")?;
        if stamp < h.last.1 {
            return Err("移动坐标顺序异常，已松开按键".into());
        }
        let sign = match p.arrival {
            Arrival::Walk(Step::Left) => -1,
            Arrival::Walk(Step::Right) => 1,
            Arrival::Climb => 0,
            _ => return Err("移动目标已改变".into()),
        };
        let remaining =
            |pt: Point| p.distance.unwrap_or_default() - f64::from((pt.0 - (p.origin.0).0) * sign);
        if stamp > h.last.1 {
            let age = now.saturating_duration_since(stamp);
            if age > GAP {
                return Err("移动坐标反馈过期，已松开按键".into());
            }
            let gain = if sign == 0 {
                (h.last.0).1 - point.1
            } else {
                (point.0 - (h.last.0).0) * sign
            };
            let dt = stamp.duration_since(h.last.1).as_secs_f64();
            // The initial coordinate may have stood still while a shop was
            // open. Never extrapolate until two new reports agree.
            h.prediction =
                (sign != 0 && h.last.1 != p.origin.1 && gain > 1 && (0.02..=0.65).contains(&dt))
                    .then(|| (f64::from(gain) / dt).min(500.));
            if let Some(measured) = h.prediction {
                self.speed = (self.speed + measured) * 0.5;
            }
            h.feedback = now;
            h.last = (point, stamp);
            if sign == 0 {
                let y = exit(p.room).ok_or("未识别入口层")?.1;
                if grounded && point.1.abs_diff(y) <= 16 {
                    h.landed = true;
                    return Ok(false);
                }
            } else if !grounded
                || remaining(point) <= (self.speed * (age.as_secs_f64() + 0.06)).clamp(12., 60.)
            {
                return Ok(false);
            }
            if gain > 1 {
                h.progress = now;
            }
            if now.duration_since(h.progress) >= Duration::from_millis(1200) {
                return Err("移动受阻，已保留进度".into());
            }
        }
        if now >= h.deadline || now.duration_since(h.feedback) >= GAP {
            return Ok(false);
        }
        // Prediction is a key-up signal only. A fresh stopped position
        // still has to arrive before making another route decision.
        Ok(!h.prediction.is_some_and(|v| {
            remaining(h.last.0) - v * now.saturating_duration_since(h.last.1).as_secs_f64()
                <= (v * 0.06).max(12.)
        }))
    }
    pub(crate) fn releasing(&mut self) {
        if let Some(p) = self.pending.as_mut() {
            p.releasing = Some(Instant::now());
        }
    }
    pub fn submitted(&mut self) {
        if let Some(pending) = &mut self.pending {
            pending.submitted = true;
        }
    }
    pub fn released(&mut self) {
        if let Some(pending) = &mut self.pending {
            pending.released = Instant::now();
        }
    }
    pub fn cancel(&mut self) {
        self.pending = None;
    }
    pub fn interrupted(&mut self) {
        // A drag or focus change must not allow another down+jump while
        // the prior landing is still unverified.
        if self
            .pending
            .is_some_and(|p| !p.submitted || matches!(p.arrival, Arrival::Walk(_) | Arrival::Climb))
        {
            self.pending = None;
            self.climb_since = None;
        }
    }
    pub fn ready(
        &mut self,
        room: u8,
        epoch: u64,
        pos: Option<(Point, Instant)>,
        grounded: bool,
    ) -> Result<bool> {
        let Some(p) = self.pending else {
            return Ok(true);
        };
        let elapsed = p.released.elapsed();
        let (origin, stamp) = p.origin;
        let fresh = pos.filter(|(_, t)| *t > stamp && *t >= p.started);
        let landed = fresh.filter(|_| grounded);
        // Continuous holds can produce several packets. Neither the last
        // one we used for braking nor any older observation proves key-up.
        let stopped = fresh.filter(|(_, at)| {
            p.hold.is_none_or(|h| *at > h.last.1)
                && p.releasing
                    .unwrap_or(p.released)
                    .saturating_duration_since(*at)
                    <= KEY_UP_GRACE
        });
        if let Arrival::Room(expected) = p.arrival {
            if epoch > p.epoch && room == expected {
                self.pending = None;
                self.retries = 0;
                self.drops = 0;
                self.stalled = 0;
                self.pulses = 0;
                return Ok(true);
            }
        }
        if room != p.room || epoch != p.epoch {
            return Err("移动期间进入非预期地图，已保留进度".into());
        }
        match p.arrival {
            Arrival::Room(_) | Arrival::Local(_) => {
                let confirmed = matches!(p.arrival,Arrival::Local((x,y)) if landed.is_some_and(|((lx,ly),_)|
                    lx.abs_diff(x)<=45 && ly.abs_diff(y)<=20 && (origin.0.abs_diff(x)>45||origin.1.abs_diff(y)>20)));
                if confirmed {
                    self.retries = 0;
                } else {
                    if elapsed < Duration::from_secs(5) {
                        return Ok(false);
                    }
                    // Retry from a freshly observed position on the same
                    // floor only. A different destination is never inferred.
                    if !landed.is_some_and(|((_, y), _)| y.abs_diff(origin.1) <= 20)
                        || self.retries >= 2
                    {
                        return Err("传送点未确认，已保留进度".into());
                    }
                    // full_market_scan.retry_step waits 350 ms, then
                    // 700 ms. Keep observing the map during this delay so
                    // a late arrival cannot result in another Up press.
                    let retry_after =
                        Duration::from_millis(5000 + 350 * (u64::from(self.retries) + 1));
                    if elapsed < retry_after {
                        return Ok(false);
                    }
                    self.retries += 1;
                }
                self.pulses = 0;
                self.stalled = 0;
            }
            Arrival::Drop => {
                if !landed.is_some_and(|((_, y), _)| y > origin.1 + 16) {
                    if elapsed >= Duration::from_secs(3) {
                        return Err("未能确认落地，已停止下跳".into());
                    }
                    return Ok(false);
                }
                self.drops += 1;
                self.pulses = 0;
                self.stalled = 0;
            }
            Arrival::Climb => {
                let y = exit(room).ok_or("未识别入口层")?.1;
                if landed.is_some_and(|((_, ly), at)| ly.abs_diff(y) <= 16 && at.elapsed() <= GAP) {
                    // Ground contact stops a ladder automatically. Do not
                    // wait for another idle packet that may never be sent.
                    self.climb_since = None;
                } else {
                    if p.hold
                        .is_some_and(|h| h.landed || Instant::now() >= h.deadline)
                        || elapsed >= FINAL_WAIT
                    {
                        return Err("爬梯后未确认入口平台，已保留进度".into());
                    }
                    // A gap may break the hold. Only a new position on the
                    // same short ladder permits another hold, sharing its
                    // original five-second deadline.
                    if !stopped.is_some_and(|(point, _)| {
                        super::next(room, p.target, point) == Some(Step::Climb)
                    }) {
                        return Ok(false);
                    }
                }
                self.pulses = 0;
                self.stalled = 0;
            }
            Arrival::Walk(step) => {
                // Ignore in-flight coordinates when reversing or entering a
                // portal. As in the old scanner, allow 30ms for key-up.
                let Some(((x, _), at)) = stopped.filter(|_| grounded) else {
                    if elapsed >= FINAL_WAIT {
                        return Err("未收到停步位置，已保留进度".into());
                    }
                    return Ok(false);
                };
                let gain = if step == Step::Left {
                    origin.0 - x
                } else {
                    x - origin.0
                };
                self.pulses += 1;
                self.stalled = if gain <= 1 { self.stalled + 1 } else { 0 };
                if self.stalled >= 3 {
                    return Err("移动受阻，已保留进度".into());
                }
                let end = if p.hold.is_some() {
                    p.released.max(at)
                } else {
                    p.released
                };
                let seconds = end.duration_since(p.started).as_secs_f64();
                if gain > 1 && seconds >= 0.08 {
                    let measured = (f64::from(gain) / seconds).clamp(100., 500.);
                    self.speed = (self.speed + measured) * 0.5;
                }
            }
        }
        self.pending = None;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(at: Point) -> Option<(Point, Instant)> {
        Some((at, Instant::now()))
    }
    #[test]
    fn historical_portal_sources() -> Result<()> {
        let Some(path) = std::env::var_os("ONEBANANA_PORTAL_SAMPLES") else {
            return Ok(());
        };
        let rows: Vec<(u8, u8, i32, i32, u8)> = serde_json::from_slice(&std::fs::read(path)?)?;
        let mut matches = [0; 3];
        let mut totals = [0; 3];
        let mut corrections = [0; 3];
        for (room, target, x, y, destination) in rows {
            let kind = if room > 0 {
                0
            } else if destination > 0 {
                1
            } else {
                2
            };
            totals[kind] += 1;
            let Some(step) = super::super::next(room, target, (x, y)) else {
                return Err("未识别旧版传送点".into());
            };
            if step != Step::Portal {
                // Early versions sometimes pressed Up at 12–14px from
                // center. v0.8.31 walk_to_x requires a correction above 10.
                let distance = super::super::distance(room, target, (x, y), step)
                    .ok_or("传送点出现非水平动作")?;
                assert!((11.0..=14.0).contains(&distance));
                let aligned = if step == Step::Right {
                    x + distance as i32
                } else {
                    x - distance as i32
                };
                assert_eq!(
                    super::super::next(room, target, (aligned, y)),
                    Some(Step::Portal)
                );
                corrections[kind] += 1;
                continue;
            }
            match arrival(room, target, (x, y), Step::Portal) {
                Some(Arrival::Room(n)) if n == destination => matches[kind] += 1,
                Some(Arrival::Local(_)) if kind == 2 => matches[kind] += 1,
                _ => return Err("传送目标与旧版记录不一致".into()),
            }
        }
        eprintln!("historical portals exit/entry/local {matches:?} / {totals:?}, horizontal corrections {corrections:?}");
        assert!(totals.iter().sum::<i32>() > 0);
        for i in 0..3 {
            assert_eq!(matches[i] + corrections[i], totals[i]);
        }
        Ok(())
    }
    #[test]
    fn every_local_portal_requires_the_grounded_destination() -> Result<()> {
        let mut m = Motion::default();
        for (i, ((up, down), (to_up, to_down))) in super::super::UP
            .into_iter()
            .zip(super::super::DOWN)
            .zip(UP_TO.into_iter().zip(DOWN_TO))
            .enumerate()
        {
            for (from, to, target) in [
                ((up, FLOORS[i]), (to_up, FLOORS[i + 1]), 20),
                ((down, FLOORS[i + 1]), (to_down, FLOORS[i]), 1),
            ] {
                let prev = (from, Instant::now() - Duration::from_secs(1));
                m.begin(0, target, 1, prev, Step::Portal)?;
                assert!(!m.ready(0, 1, Some((to, prev.1)), true)?);
                assert!(!m.ready(0, 1, sample(from), true)?);
                assert!(!m.ready(0, 1, sample(to), false)?);
                assert!(!m.ready(0, 1, sample((to.0 + 46, to.1)), true)?);
                assert!(m.ready(0, 1, sample(to), true)?);
            }
        }
        Ok(())
    }
    #[test]
    fn drops_never_repeat_on_interruption_or_midair_feedback() -> Result<()> {
        let mut m = Motion::default();
        m.begin(7, 8, 2, ((50, 1200), Instant::now()), Step::Drop)?;
        m.interrupted();
        assert!(m.ready(7, 2, None, false)?);
        m.begin(7, 8, 2, ((50, 1200), Instant::now()), Step::Drop)?;
        m.submitted();
        m.interrupted();
        assert!(!m.ready(7, 2, sample((50, 1216)), true)?);
        assert!(!m.ready(7, 2, sample((50, 1421)), false)?);
        assert!(m.ready(7, 2, sample((50, 1421)), true)?);
        m.begin(7, 8, 2, ((50, 1200), Instant::now()), Step::Drop)?;
        m.pending.as_mut().unwrap().released -= Duration::from_secs(3);
        assert!(m.ready(7, 2, None, false).is_err());
        Ok(())
    }
    #[test]
    fn cannot_scan_a_different_room_after_crossing() -> Result<()> {
        let mut m = Motion::default();
        m.begin(0, 2, 3, ((674, 3), Instant::now()), Step::Portal)?;
        assert!(m.ready(3, 4, None, false).is_err());
        assert!(m.ready(2, 3, None, false).is_err());
        assert!(m.ready(2, 4, None, false)?);
        Ok(())
    }
    #[test]
    fn in_flight_samples_do_not_allow_a_reversal() -> Result<()> {
        let mut m = Motion::default();
        m.begin(0, 2, 3, ((560, 3), Instant::now()), Step::Right)?;
        let p = m.pending.as_mut().unwrap();
        p.started -= Duration::from_secs(1);
        let stale = p.released - Duration::from_millis(50);
        assert!(!m.ready(0, 3, Some(((668, 3), stale)), true)?);
        assert!(m.ready(0, 3, sample((650, 3)), true)?);
        assert!(m.speed() < 220.);
        Ok(())
    }
}

#[cfg(test)]
#[path = "scan_motion/feedback_tests.rs"]
mod feedback_tests;
