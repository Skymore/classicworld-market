//! Closed-loop motion used by the ordinary room scanner. Each action must
//! have a receipt in the corresponding map. Mirrors free_market_route.py.
use super::{exit, floor, target_floor, Point, Step, DOWN_TO, FLOORS, UP_TO};
use crate::Result;
use std::time::{Duration, Instant};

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
    epoch: u64,
    origin: (Point, Instant),
    started: Instant,
    released: Instant,
}
pub struct Motion {
    pending: Option<Pending>,
    speed: f64,
    retries: u8,
    drops: u8,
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
        let arrival = arrival(room, target, origin.0, step).ok_or("未确认移动目的地")?;
        if arrival == Arrival::Drop && self.drops >= 5 {
            return Err("下跳未抵达出口层，已保留进度".into());
        }
        if matches!(arrival, Arrival::Walk(_)) && self.pulses >= 64 {
            return Err("未能走到目标位置，已保留进度".into());
        }
        let started = Instant::now();
        self.pending = Some(Pending {
            submitted: false,
            arrival,
            room,
            epoch,
            origin,
            started,
            released: started,
        });
        Ok(())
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
                if !landed.is_some_and(|((_, ly), _)| ly.abs_diff(y) <= 16) {
                    if p.started.elapsed() >= Duration::from_secs(5) {
                        return Err("爬梯后未确认入口平台，已保留进度".into());
                    }
                    return Ok(false);
                }
                self.pulses = 0;
                self.stalled = 0;
            }
            Arrival::Walk(step) => {
                // Ignore in-flight coordinates when reversing or entering a
                // portal. As in the old scanner, allow 30ms for key-up.
                let Some(((x, _), _)) = landed.filter(|(_, t)| {
                    p.released.saturating_duration_since(*t) <= Duration::from_millis(30)
                }) else {
                    if elapsed >= Duration::from_millis(1800) {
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
                let seconds = p.released.duration_since(p.started).as_secs_f64();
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
