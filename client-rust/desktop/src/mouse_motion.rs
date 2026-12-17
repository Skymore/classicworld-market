//! Pointer geometry and timing from scanner/mouse_motion.py. All points and
//! half-open rectangles are in client coordinates; no system input here.
use super::{Point, Result};
use std::{
    cell::Cell,
    hash::{BuildHasher, RandomState},
    time::Duration,
};
type Rect = [i32; 4];

thread_local! {
    // Local, non-security-sensitive jitter. No account entropy or global lock.
    static STATE: Cell<u64> = Cell::new(RandomState::new().hash_one(0_u8));
    static TEMPO: Cell<f64> = Cell::new(choose_tempo());
}
fn next(state: &mut u64) -> f64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut n = *state;
    n = (n ^ (n >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    n = (n ^ (n >> 27)).wrapping_mul(0x94d049bb133111eb);
    ((n ^ (n >> 31)) >> 11) as f64 / (1_u64 << 53) as f64
}
pub(crate) fn draw() -> f64 {
    let mut state = STATE.get();
    let value = next(&mut state);
    STATE.set(state);
    value
}
fn choose_tempo() -> f64 {
    [0.48, 0.56, 0.66][(3. * draw()) as usize]
}
pub(crate) fn reset_tempo() {
    TEMPO.set(choose_tempo());
}
fn mix(low: f64, high: f64, u: f64) -> f64 {
    low + (high - low) * u
}
fn triangle(low: f64, high: f64, mode: f64, u: f64) -> f64 {
    if low == high {
        return low;
    }
    let c = (mode - low) / (high - low);
    if u > c {
        mix(high, low, ((1. - u) * (1. - c)).sqrt())
    } else {
        mix(low, high, (u * c).sqrt())
    }
}
pub(crate) fn uniform(low: f64, high: f64) -> Duration {
    Duration::from_secs_f64(mix(low, high, draw()))
}
pub(crate) fn triangular(low: f64, high: f64, mode: f64) -> Duration {
    Duration::from_secs_f64(triangle(low, high, mode, draw()))
}
pub(crate) fn human_delay(low: f64, high: f64, mode: Option<f64>) -> Duration {
    // Legacy run_live never enables the optional long-delay branch.
    let center = mode.unwrap_or_else(|| mix(low, high, 0.38));
    Duration::from_secs_f64(triangle(low, high, center, draw()) * TEMPO.get())
}
pub(super) fn contains([l, t, r, b]: Rect, (x, y): Point) -> bool {
    (l..r).contains(&x) && (t..b).contains(&y)
}
pub(super) fn pick_point(region: Rect) -> Result<Point> {
    pick_with(region, draw)
}
fn pick_with([l, t, r, b]: Rect, mut sample: impl FnMut() -> f64) -> Result<Point> {
    if l >= r || t >= b {
        return Err("摊位没有可用的点击区域".into());
    }
    let mut axis = |low: i32, high: i32| {
        let (low, high) = (f64::from(low), f64::from(high));
        let inset = ((high - low - 1.) / 2.).min((high - low) * 0.18);
        triangle(
            low + inset,
            high - 1. - inset,
            (low + high - 1.) / 2.,
            sample(),
        )
        .round_ties_even() as i32
    };
    Ok((axis(l, r), axis(t, b)))
}
pub(super) fn clear_hover((x, y): Point, (w, h): Point) -> Option<Point> {
    let (w, h) = (f64::from(w), f64::from(h));
    let (rx, ry) = (f64::from(x) / w, f64::from(y) / h);
    if (0.64..=0.87).contains(&rx) && (0.70..=0.83).contains(&ry) {
        Some(((w * mix(0.56, 0.62, draw())).round_ties_even() as i32, y))
    } else if (0.28..=0.73).contains(&rx) && (0.34..=0.66).contains(&ry) {
        Some((
            (w * mix(0.04, 0.10, draw())).round_ties_even() as i32,
            (h * mix(0.40, 0.55, draw())).round_ties_even() as i32,
        ))
    } else {
        None
    }
}

type Path = Vec<(Duration, Point)>;
pub(super) fn plan_motion(start: Point, end: Point, bounds: Rect, scale: f64) -> Result<Path> {
    plan_with(start, end, bounds, scale, draw)
}
fn plan_with(
    start: Point,
    end: Point,
    bounds: Rect,
    scale: f64,
    mut sample: impl FnMut() -> f64,
) -> Result<Path> {
    if !scale.is_finite() || scale <= 0. || !contains(bounds, end) {
        return Err("鼠标目标或移动时间无效".into());
    }
    let (sx, sy) = (f64::from(start.0), f64::from(start.1));
    let (ex, ey) = (f64::from(end.0), f64::from(end.1));
    let (dx, dy) = (ex - sx, ey - sy);
    let distance = dx.hypot(dy);
    if distance < 1. {
        return Ok(Vec::new());
    }
    let duration = (0.07 + distance / triangle(700., 1900., 1150., sample())).clamp(0.10, 1.25)
        * mix(0.88, 1.15, sample())
        * scale;
    let bend =
        (distance * mix(0.07, 0.21, sample())).min(95.) * if sample() < 0.5 { -1. } else { 1. };
    let (nx, ny) = (-dy / distance, dx / distance);
    let (a, b) = (mix(0.18, 0.36, sample()), mix(0.64, 0.83, sample()));
    let [l, t, r, bottom] = bounds;
    let bounded = |x: f64, y: f64| {
        (
            x.clamp(f64::from(l), f64::from(r - 1)),
            y.clamp(f64::from(t), f64::from(bottom - 1)),
        )
    };
    let c1 = bounded(sx + dx * a + nx * bend, sy + dy * a + ny * bend);
    let c2 = bounded(
        sx + dx * b + nx * bend * 0.65,
        sy + dy * b + ny * bend * 0.65,
    );
    let (accel, decel) = (mix(1.6, 2.7, sample()), mix(1.6, 2.7, sample()));
    let steps = 8.max((duration * 60.).ceil() as usize);
    let mut path = Vec::with_capacity(steps);
    for i in 1..steps {
        let f = i as f64 / steps as f64;
        let power = f.powf(accel);
        let u = power / (power + (1. - f).powf(decel));
        let v = 1. - u;
        let cubic = |s, c1, c2, e| {
            v * v * v * s + 3. * v * v * u * c1 + 3. * v * u * u * c2 + u * u * u * e
        };
        let (x, y) = bounded(cubic(sx, c1.0, c2.0, ex), cubic(sy, c1.1, c2.1, ey));
        path.push((
            Duration::from_secs_f64(duration * f),
            (x.round_ties_even() as i32, y.round_ties_even() as i32),
        ));
    }
    path.push((Duration::from_secs_f64(duration), end));
    Ok(path)
}
pub(super) fn travel(
    path: Path,
    mut check: impl FnMut() -> Result<()>,
    mut wait_until: impl FnMut(Duration),
    mut move_to: impl FnMut(Point) -> Result<()>,
) -> Result<()> {
    for (offset, p) in path {
        check()?;
        wait_until(offset);
        check()?;
        move_to(p)?;
    }
    Ok(())
}
pub(super) struct Timing {
    settle: Duration,
    hold: Duration,
    gap: Duration,
}
impl Timing {
    pub(super) fn random() -> Self {
        Self::sample(draw)
    }
    fn sample(mut sample: impl FnMut() -> f64) -> Self {
        Self {
            settle: Duration::from_secs_f64(mix(0.04, 0.055, sample())),
            hold: Duration::from_secs_f64(mix(0.04, 0.055, sample())),
            gap: Duration::from_secs_f64(mix(0.07, 0.095, sample())),
        }
    }
    // press() returns a release guard. Even an interrupted hold runs Drop.
    pub(super) fn double_click<T>(
        &self,
        mut press: impl FnMut() -> Result<T>,
        mut pause: impl FnMut(Duration) -> Result<()>,
    ) -> Result<()> {
        pause(self.settle)?;
        for n in 0..2 {
            if n == 1 {
                pause(self.gap)?;
            }
            let held = press()?;
            pause(self.hold)?;
            drop(held);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::HashSet};
    fn stream(mut seed: u64) -> impl FnMut() -> f64 {
        move || next(&mut seed)
    }
    fn fixed() -> impl FnMut() -> f64 {
        let mut values = [0.22, 0.37, 0.86, 0.2, 0.77, 0.43, 0.98, 0.16].into_iter();
        move || values.next().unwrap()
    }
    #[test]
    fn python_reference_sample_matches_all_fast_points_and_duration() -> Result<()> {
        // Captured from scanner/mouse_motion.py with fixed() supplying
        // random() and choice(). The distributions match, not the PRNG.
        let replay = |scale| plan_with((100, 200), (800, 200), [0, 0, 1000, 600], scale, fixed());
        let path = replay(0.2)?;
        assert_eq!(path.last().unwrap().0.as_nanos(), 145_038_066);
        assert_eq!(
            path.iter().map(|p| p.1).collect::<Vec<_>>(),
            [
                (102, 199),
                (118, 193),
                (167, 176),
                (272, 152),
                (436, 141),
                (608, 155),
                (727, 179),
                (784, 195),
                (800, 200)
            ]
        );
        let normal = replay(1.)?;
        assert_eq!(normal.len(), 44);
        assert_eq!(normal.last().unwrap().0.as_nanos(), 725_190_329);
        assert_eq!(pick_with([1840, 604, 1919, 620], fixed())?, (1871, 611));
        Ok(())
    }
    #[test]
    fn half_open_clicks_respect_tiny_regions_and_vary() -> Result<()> {
        assert!(pick_point([1, 1, 1, 2]).is_err());
        for region in [
            [0, 0, 1, 1],
            [3, 5, 5, 8],
            [10, 20, 120, 60],
            [1840, 604, 1919, 620],
        ] {
            let mut outcomes = HashSet::new();
            for seed in 0..100 {
                let p = pick_with(region, stream(seed))?;
                assert!(contains(region, p));
                outcomes.insert(p);
            }
            if region[2] - region[0] > 50 {
                assert!(outcomes.len() > 30);
            }
        }
        Ok(())
    }
    #[test]
    fn path_is_bounded_asymmetric_and_scales_only_duration() -> Result<()> {
        let mut durations = HashSet::new();
        for seed in 0..20 {
            let bounds = [1, 1, 1000, 600];
            for end in [(1, 1), (999, 1), (1, 599), (999, 599)] {
                let p = plan_with((-25, -600), end, bounds, 1., stream(seed))?;
                assert!(p.iter().all(|v| contains(bounds, v.1)));
                assert_eq!(p.last().unwrap().1, end);
            }
            let run = |scale| plan_with((100, 200), (800, 200), bounds, scale, stream(seed));
            let normal = run(1.)?;
            let fast = run(0.5)?;
            let duration = normal.last().unwrap().0;
            durations.insert(duration);
            assert!(duration.abs_diff(fast.last().unwrap().0 * 2) <= Duration::from_nanos(1));
            for p in [normal, fast] {
                assert!(p.iter().any(|v| v.1 .1.abs_diff(200) > 8));
                assert_eq!(p.last().unwrap().1, (800, 200));
                let mut max = f64::MIN;
                let mut min = f64::MAX;
                for pair in p.windows(2) {
                    let [(start, (a, _)), (end, (b, _))] = pair else {
                        unreachable!()
                    };
                    assert!(end > start);
                    let speed = f64::from(b - a) / (*end - *start).as_secs_f64();
                    max = max.max(speed);
                    min = min.min(speed);
                }
                assert!(max > min + 100.);
            }
        }
        assert!(durations.len() > 15);
        Ok(())
    }
    #[test]
    fn invalid_destinations_cannot_emit_and_zero_distance_is_empty() -> Result<()> {
        let bounds = [0, 0, 1000, 600];
        assert!(plan_motion((1, 1), (1000, 600), bounds, 1.).is_err());
        for invalid in [0., -1., f64::NAN, f64::INFINITY] {
            assert!(plan_motion((1, 1), (20, 30), bounds, invalid).is_err());
        }
        assert!(plan_motion((5, 6), (5, 6), bounds, 1.)?.is_empty());
        Ok(())
    }
    #[test]
    fn every_waypoint_checks_before_and_after_wait_including_the_last() -> Result<()> {
        for cancel in [true, false] {
            let p = plan_with((100, 200), (800, 200), [0, 0, 1000, 600], 1., fixed())?;
            let total = p.len();
            let (moves, waits) = (RefCell::new(Vec::new()), Cell::new(0));
            let result = travel(
                p,
                || {
                    if cancel && waits.get() == 4 {
                        Err("stopped".into())
                    } else {
                        Ok(())
                    }
                },
                |_| waits.set(waits.get() + 1),
                |pt| {
                    moves.borrow_mut().push(pt);
                    Ok(())
                },
            );
            assert_eq!(result.is_err(), cancel);
            assert_eq!(moves.borrow().len(), if cancel { 3 } else { total });
            assert_eq!(moves.borrow().last() == Some(&(800, 200)), !cancel);
        }
        Ok(())
    }
    #[test]
    fn double_click_is_observable_at_every_30fps_sampling_phase() {
        for seed in 0..40 {
            let t = Timing::sample(stream(seed));
            let first = t.settle;
            let second = first + t.hold + t.gap;
            for phase in 0..34 {
                let mut at = Duration::from_millis(phase);
                let mut changes = Vec::new();
                let mut previous = false;
                while at < second + t.hold + Duration::from_millis(100) {
                    let pressed = (first..first + t.hold).contains(&at)
                        || (second..second + t.hold).contains(&at);
                    if previous != pressed {
                        changes.push(pressed);
                        previous = pressed;
                    }
                    at += Duration::from_secs_f64(1. / 30.);
                }
                assert_eq!(changes, [true, false, true, false]);
            }
        }
    }
    #[test]
    fn stop_before_during_or_between_presses_never_leaves_a_button_down() {
        struct Release<'a>(&'a RefCell<Vec<bool>>);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().push(false);
            }
        }
        for stop in 0..=4 {
            let events = RefCell::new(Vec::new());
            let mut step = 0;
            let result = Timing::random().double_click(
                || {
                    events.borrow_mut().push(true);
                    Ok(Release(&events))
                },
                |_| {
                    let cancel = step == stop;
                    step += 1;
                    if cancel {
                        Err("stopped".into())
                    } else {
                        Ok(())
                    }
                },
            );
            assert_eq!(result.is_err(), stop < 4);
            let wanted: &[bool] = match stop {
                0 => &[],
                1 | 2 => &[true, false],
                _ => &[true, false, true, false],
            };
            assert_eq!(&*events.borrow(), wanted);
        }
    }
    #[test]
    fn channel_tempo_changes_only_run_delays() {
        for _ in 0..30 {
            reset_tempo();
            let tempo = TEMPO.get();
            assert!([0.48, 0.56, 0.66].contains(&tempo));
            for _ in 0..20 {
                let value = human_delay(0.2, 0.45, None).as_secs_f64();
                assert!((0.2 * tempo..=0.45 * tempo).contains(&value));
                let t = Timing::random();
                assert!((40..=55).contains(&t.hold.as_millis()));
                assert!((70..=95).contains(&t.gap.as_millis()));
            }
            assert_eq!(TEMPO.get(), tempo);
        }
    }
}
