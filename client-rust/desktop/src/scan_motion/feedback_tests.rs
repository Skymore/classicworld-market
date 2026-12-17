//! Deterministic 20 ms ticks from scanner/test_continuous_movement.py.
//! They exercise the live state machine without a window or a keyboard.
use super::super::next;
use super::*;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}
fn begin(m: &mut Motion, room: u8, target: u8, point: Point) -> Result<Instant> {
    let step = next(room, target, point).ok_or("missing route")?;
    // Simulate an idle position from before the shop was read.
    m.begin(room, target, 1, (point, Instant::now() - ms(10_000)), step)?;
    Ok(m.pending.unwrap().started)
}
fn release(m: &mut Motion, at: Instant, ack: Duration) {
    let p = m.pending.as_mut().unwrap();
    p.releasing = Some(at);
    p.released = at + ack;
}

#[test]
fn tap_radius_and_correction_follow_the_latest_position() -> Result<()> {
    for (x, long) in [
        (280, true),
        (790, true),
        (495, false),
        (552, false),
        (464, false),
        (463, true),
    ] {
        let mut m = Motion::default();
        begin(&mut m, 0, 1, (x, 3))?;
        assert_eq!(m.tap_ms()?.is_none(), long);
        assert_eq!(m.poll_ms(), 25);
    }
    let mut m = Motion::default();
    assert!(m
        .begin(0, 1, 1, ((552, 3), Instant::now()), Step::Right)
        .is_err());
    assert!(m
        .begin(0, 1, 1, ((250, -135), Instant::now()), Step::Right)
        .is_err());
    assert_eq!(pulse_ms(11., 500., 0.82), 40);
    assert_eq!(pulse_ms(60., 220., 0.885), 221);
    assert_eq!(pulse_ms(1000., 100., 0.95), 650);
    for _ in 0..64 {
        let mut m = Motion::default();
        begin(&mut m, 0, 1, (464, 3))?;
        assert!((205..=238).contains(&m.tap_ms()?.unwrap()));
    }
    Ok(())
}
#[test]
fn portal_and_drop_have_separate_distributions_and_receipt_intervals() -> Result<()> {
    for _ in 0..64 {
        let mut m = Motion::default();
        begin(&mut m, 0, 1, (524, 3))?;
        assert!((110..=260).contains(&m.tap_ms()?.unwrap()));
        assert_eq!(m.poll_ms(), 100);
        assert!(m.ready(1, 2, None, false)?);
        begin(&mut m, 7, 8, (50, 1200))?;
        assert!((110..=240).contains(&m.tap_ms()?.unwrap()));
        assert_eq!(m.poll_ms(), 80);
        assert!((3..=5).contains(&m.drop_limit));
        assert!(begin(&mut m, 7, 8, (50, 1200)).is_err());
    }
    Ok(())
}

#[test]
fn no_retry_during_portal_backoff_and_only_after_same_floor_receipt() -> Result<()> {
    let mut m = Motion::default();
    for delay in [350, 700] {
        begin(&mut m, 0, 1, (524, 3))?;
        let p = m.pending.as_mut().unwrap();
        p.started -= ms(6000);
        p.released -= ms(5050);
        let current = Some(((524, 3), Instant::now()));
        assert!(!m.ready(0, 1, current, true)?);
        m.pending.as_mut().unwrap().released -= ms(delay);
        assert!(m.ready(0, 1, current, true)?);
    }
    begin(&mut m, 0, 1, (524, 3))?;
    m.pending.as_mut().unwrap().released -= ms(7000);
    assert!(m
        .ready(0, 1, Some(((524, 3), Instant::now())), true)
        .is_err());
    Ok(())
}

fn walk(from: i32, period: u64, speed: impl Fn(u64) -> f64) -> Result<(i32, u64, usize)> {
    let mut m = Motion::default();
    let started = begin(&mut m, 0, 5, (from, 3))?;
    assert_eq!(m.tap_ms()?, None);
    let mut pos = m.pending.unwrap().origin;
    let mut x = f64::from(from);
    let mut clock = 0;
    let mut count = 0;
    let sign = if from > 1189 { -1. } else { 1. };
    loop {
        clock += 20;
        assert!(clock < 12_100);
        x += speed(clock) * 0.02 * sign;
        let current = started + ms(clock);
        if clock % period == 0 {
            pos = ((x.round() as i32, 3), current);
            count += 1;
        }
        if !m.holding_at(Some(pos), true, current)? {
            break;
        }
    }
    let key_up = started + ms(clock);
    release(&mut m, key_up, ms(150));
    assert!(!m.ready(0, 1, Some(pos), true)?);
    // Simulate a single frame of drift before actual key-up, with the
    // final position arriving well before transport acknowledgement.
    x += speed(clock) * 0.02 * sign;
    let mut stopped = x.round() as i32;
    let first = stopped;
    assert!(m.ready(0, 1, Some(((stopped, 3), key_up + ms(20))), true)?);
    assert!(count >= 2);
    let mut adjustments = 0;
    while stopped.abs_diff(1189) > 10 {
        assert!(adjustments < 3);
        let distance = f64::from(stopped.abs_diff(1189));
        assert!(
            distance <= 60_f64.max(m.speed() * 0.25),
            "reverse hold required: x={stopped}"
        );
        let tap = pulse_ms(distance, m.speed(), 0.9);
        stopped += (1189 - stopped).signum() * (speed(clock) * tap as f64 / 1000.).round() as i32;
        adjustments += 1;
    }
    Ok((first, clock, adjustments))
}

#[test]
fn a_single_hold_then_bounded_corrections_in_both_directions() -> Result<()> {
    for from in [589, 1789] {
        let (_, duration, taps) = walk(from, 80, |_| 220.)?;
        assert!(duration > 2000);
        assert!(taps <= 1);
    }
    let (_, _, taps) = walk(589, 80, |t| if t < 1000 { 140. } else { 380. })?;
    assert!(taps <= 3);
    Ok(())
}
#[test]
fn sparse_updates_predict_release_instead_of_a_reverse_hold() -> Result<()> {
    for period in [320, 600, 640] {
        let (first, duration, taps) = walk(627, period, |_| 140.)?;
        assert!(first.abs_diff(1189) <= 15);
        assert!(duration > 3000 && !duration.is_multiple_of(period));
        assert!(taps <= 2);
    }
    Ok(())
}

#[test]
fn prediction_requires_two_new_reports_and_a_later_stopped_packet() -> Result<()> {
    let mut m = Motion::default();
    let start = begin(&mut m, 0, 1, (420, 3))?;
    let first = Some(((460, 3), start + ms(200)));
    assert!(m.holding_at(first, true, start + ms(200))?);
    assert!(m.holding_at(first, true, start + ms(490))?);
    assert_eq!(m.speed(), 220.);
    let second = Some(((490, 3), start + ms(500)));
    assert!(m.holding_at(second, true, start + ms(500))?);
    assert_eq!(m.speed(), 160.);
    assert!(!m.holding_at(second, true, start + ms(730))?);
    release(&mut m, start + ms(730), Duration::ZERO);
    assert!(!m.ready(0, 1, second, true)?);
    m.pending.as_mut().unwrap().released = Instant::now() - FINAL_WAIT;
    assert!(m.ready(0, 1, second, true).is_err());
    Ok(())
}
#[test]
fn ignored_interim_packet_cannot_be_a_stop_even_inside_key_up_grace() -> Result<()> {
    let mut m = Motion::default();
    let start = begin(&mut m, 0, 1, (420, 3))?;
    let stop = Some(((515, 3), start + ms(400)));
    assert!(!m.holding_at(stop, true, start + ms(400))?);
    release(&mut m, start + ms(401), ms(15));
    assert!(!m.ready(0, 1, stop, true)?);
    assert!(m.ready(0, 1, Some(((521, 3), start + ms(410))), true)?);
    Ok(())
}

#[test]
fn lost_stale_reordered_and_blocked_reports_bound_the_hold() -> Result<()> {
    let mut m = Motion::default();
    let start = begin(&mut m, 0, 1, (200, 3))?;
    let idle = m.pending.unwrap().origin;
    assert!(m.holding_at(Some(idle), true, start + ms(640))?);
    assert!(!m.holding_at(Some(idle), true, start + ms(660))?);
    assert!(m.holding_at(None, true, start + ms(660)).is_err());
    let stale = Some(((201, 3), start + ms(1)));
    assert!(m.holding_at(stale, true, start + ms(660)).is_err());
    let mut m = Motion::default();
    let start = begin(&mut m, 0, 1, (200, 3))?;
    assert!(m.holding_at(Some(((220, 3), start + ms(80))), true, start + ms(80))?);
    assert!(m
        .holding_at(Some(((210, 3), start + ms(40))), true, start + ms(90))
        .is_err());
    for (room, target, at) in [(0, 1, (200, 3)), (12, 13, (-45, 1513))] {
        let mut m = Motion::default();
        let start = begin(&mut m, room, target, at)?;
        for t in [200, 400, 600, 800, 1000] {
            assert!(m.holding_at(Some((at, start + ms(t))), true, start + ms(t))?);
        }
        assert!(m
            .holding_at(Some((at, start + ms(1200))), true, start + ms(1200))
            .is_err());
    }
    Ok(())
}

#[test]
fn ladder_ignores_airborne_near_target_and_requires_no_extra_idle_packet() -> Result<()> {
    for room in [7, 11, 12, 17, 20] {
        let mut m = Motion::default();
        let start = begin(&mut m, room, 1, (-38, 1513))?;
        assert_eq!(m.tap_ms()?, None);
        for (t, y) in [(120, 1492), (240, 1471), (360, 1449), (480, 1430)] {
            assert!(m.holding_at(Some(((-45, y), start + ms(t))), false, start + ms(t))?);
        }
        let landed = Some(((-45, 1425), start + ms(560)));
        assert!(!m.holding_at(landed, true, start + ms(560))?);
        release(&mut m, start + ms(560), Duration::ZERO);
        assert_eq!(m.poll_ms(), 0);
        assert!(m.ready(room, 1, landed, true)?);
        assert_eq!(next(room, 1, (-45, 1425)), Some(Step::Right));
    }
    Ok(())
}
#[test]
fn ladder_gap_resumes_only_from_a_new_report_on_the_same_ladder() -> Result<()> {
    let mut m = Motion::default();
    let start = begin(&mut m, 12, 13, (-45, 1513))?;
    let last = Some(((-45, 1480), start + ms(200)));
    assert!(m.holding_at(last, false, start + ms(200))?);
    assert!(!m.holding_at(last, false, start + ms(860))?);
    release(&mut m, start + ms(860), Duration::ZERO);
    assert!(!m.ready(12, 1, last, false)?);
    assert!(!m.ready(12, 1, Some(((30, 1470), start + ms(880))), false)?);
    assert!(m.ready(12, 1, Some(((-45, 1460), start + ms(900))), false)?);
    begin(&mut m, 12, 13, (-45, 1460))?;
    assert_eq!(
        m.pending.unwrap().hold.unwrap().deadline,
        start + CLIMB_LIMIT
    );
    Ok(())
}

#[test]
fn only_departure_repositions_and_the_short_ladder_has_ten_pixel_tolerance() {
    for room in 1..=20 {
        assert_eq!(next(room, room, (-230, 1515)), Some(Step::Scan));
    }
    for room in 7..=11 {
        assert_eq!(next(room, 1, (20, 1200)), Some(Step::Right));
        assert_eq!(next(room, 1, (50, 1200)), Some(Step::Drop));
        assert_eq!(next(room, 1, (50, 1404)), Some(Step::Drop));
        assert_eq!(next(room, 1, (50, 1405)), Some(Step::Portal));
    }
    assert_eq!(next(12, 1, (20, 1200)), Some(Step::Drop));
    for room in [7, 8, 9, 10, 11, 12, 17, 18, 19, 20] {
        for x in [-55, -51, -45, -38, -35] {
            assert_eq!(next(room, 1, (x, 1513)), Some(Step::Climb));
        }
        assert_eq!(next(room, 1, (-56, 1513)), Some(Step::Right));
        assert_eq!(next(room, 1, (-34, 1513)), Some(Step::Left));
        assert_eq!(next(room, 1, (-45, 1534)), None);
    }
    // A lower spawn without a matching entrance ladder cannot be inferred.
    assert_eq!(next(2, 1, (793, 70)), None);
}
#[test]
fn three_confirmed_stalls_stop_taps_and_an_overshoot_reverses_only_after_release() -> Result<()> {
    let mut m = Motion::default();
    let mut at = (480, 3);
    for movement in [0, 1, 0] {
        let start = begin(&mut m, 0, 1, at)?;
        assert!(m.tap_ms()?.is_some());
        at.0 += movement;
        let result = m.ready(0, 1, Some((at, start + ms(180))), true);
        if m.stalled == 3 {
            assert!(result.is_err());
        } else {
            assert!(result?);
        }
    }
    assert_eq!(m.stalled, 3);
    let mut m = Motion::default();
    let start = begin(&mut m, 0, 1, (480, 3))?;
    let end = (550, 3);
    assert!(m.ready(0, 1, Some((end, start + ms(180))), true)?);
    assert_eq!(next(0, 1, end), Some(Step::Left));
    begin(&mut m, 0, 1, end)?;
    assert!(m.tap_ms()?.is_some());
    Ok(())
}
