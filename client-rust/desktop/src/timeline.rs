//! Bounded numeric history. Samples contain no session, character or party identifiers.
use crate::{
    ledger::{Event, Segment},
    prices::Book,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Sample(f64, i64, i64, Vec<(u32, i64)>, u64, u64);

impl Sample {
    fn merge(&mut self, x: Self) {
        self.1 = self.1.saturating_add(x.1);
        self.2 = self.2.saturating_add(x.2);
        for (id, n) in x.3 {
            self.item(id, n)
        }
        self.4 = self.4.saturating_add(x.4);
        self.5 = self.5.saturating_add(x.5);
    }
    fn item(&mut self, id: u32, n: i64) {
        if let Some((_, qty)) = self
            .3
            .iter_mut()
            .find(|(i, q)| *i == id && q.signum() == n.signum())
        {
            *qty = qty.saturating_add(n)
        } else if self.3.len() < 256 {
            self.3.push((id, n))
        }
    }
}
#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct Track {
    points: VecDeque<Sample>,
    // SQLite-only, never serialized. Pre-r7 charts did not have these
    // reconnect gains. Remove exact receipts only on a comparison copy.
    #[serde(skip)]
    pub(crate) replay_bridges: Vec<(f64, u64)>,
    // The per-player damage table is intentionally transient. Only the
    // first measured local attack (including a miss) is needed to retain
    // the observed DPS denominator when reopening an anonymous history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    first_measured: Option<f64>,
    // Cumulative uses each actual transaction time, even for older parts
    // of a run. Store just the wall time, item (zero for cash), and signed
    // quantity. Extremely long sessions fall back to the aggregate buckets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    transactions: Vec<(f64, u32, i64)>,
    pub recent: VecDeque<(f64, u32, u64)>,
    // Compact pickup facts for the old overlay. Stack notifications depend
    // on the biggest single pickup, not the total held after the run.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pickups: BTreeMap<u32, (f64, u64)>,
    // Time and optional index into this segment's decoded pieces. A
    // missing decode must never borrow another roll of the same item.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub equipment: Vec<(f64, u32, Option<usize>)>,
}
impl Track {
    // Historical sessions may only have compact samples. Newer sessions
    // store transactions separately until the bounded log fills.
    pub(crate) fn item_events(&self) -> impl Iterator<Item = (u32, i64)> + '_ {
        self.transactions
            .iter()
            .filter_map(|&(_, id, qty)| (id != 0).then_some((id, qty)))
            .chain(self.points.iter().flat_map(|p| p.3.iter().copied()))
    }

    pub(crate) fn remove_legacy_bridges(&mut self) -> Option<u64> {
        let mut removed = 0_u64;
        for (at, n) in self.replay_bridges.drain(..) {
            let gain = i64::try_from(n).ok()?;
            self.points.iter_mut().find(|s| s.0 == at && s.1 == gain)?.1 = 0;
            removed = removed.checked_add(n)?;
        }
        Some(removed)
    }

    pub fn push(&mut self, at: f64, event: Event) {
        let mut p = Sample(at, 0, 0, vec![], 0, 0);
        match event {
            Event::Gain(g) => p.1 = g.min(i64::MAX as u64) as i64,
            Event::Loss(g) => p.1 = -(g.min(i64::MAX as u64) as i64),
            Event::Money(n) => p.2 = n as i64,
            Event::Spent(n) => p.2 = -(n as i64),
            Event::Item(id, n) => {
                p.item(id, n as i64);
                self.recent.push_front((at, id, n));
                self.recent.truncate(8);
                let e = self.pickups.entry(id).or_default();
                e.0 = e.0.max(at);
                e.1 = e.1.max(n);
                if id / 1_000_000 == 1 && n == 1 && self.equipment.len() < 4096 {
                    self.equipment.push((at, id, None));
                }
            }
            Event::Used(id, n, _) => p.item(id, -(n as i64)),
            Event::Action(_, m)
                if m.source.is_none() && (m.measured || m.hits > 0 || m.damage > 0) =>
            {
                self.first_measured.get_or_insert(at);
                if m.damage == 0 {
                    return;
                }
                p.4 = m.damage;
            }
            Event::Kill(_) => p.5 = 1,
            _ => return,
        }
        if self.transactions.len() < 65_536 {
            if p.2 != 0 {
                self.transactions.push((at, 0, p.2));
                return;
            }
            if let Some(&(id, n)) = p.3.first() {
                self.transactions.push((at, id, n));
                return;
            }
        }
        // EXP and purchase timestamps drive the interpolated rates. Keep
        // individual gains even when several arrive in one game tick.
        if p.1 == 0 && p.2 == 0 && p.3.is_empty() {
            if let Some(last) = self.points.back_mut().filter(|x| x.0.floor() == at.floor()) {
                last.merge(p);
                return;
            }
        }
        if self.points.len() >= 2048 {
            // Older samples normally coalesce into the same ten-second
            // buckets used by the graph. At abnormally high rates coarsen
            // the older half first, retaining totals even at saturation.
            let mut merged = VecDeque::<Sample>::new();
            let mut step = 10.;
            while self.points.len() >= 2048 {
                for (i, x) in self.points.drain(..).enumerate() {
                    let width = if x.0 < at - 360. {
                        step
                    } else if i < 1024 {
                        1.
                    } else {
                        0.
                    };
                    if let Some(prev) = merged
                        .back_mut()
                        .filter(|v| width > 0. && (v.0 / width).floor() == (x.0 / width).floor())
                    {
                        prev.merge(x)
                    } else {
                        merged.push_back(x);
                    }
                }
                std::mem::swap(&mut self.points, &mut merged);
                step *= 2.;
                if step > 86400. && self.points.len() >= 2048 {
                    let mut first = self.points.pop_front().unwrap();
                    first.merge(self.points.pop_front().unwrap());
                    self.points.push_front(first);
                    break;
                }
            }
        }
        self.points.push_back(p)
    }
}
const N: usize = 6;
// Cumulative in grind_tracker.py. Interpolate each gain over at most the
// preceding minute. Sparse drops do not ramp up for hours, and combat events
// cannot change the slope of the unrelated EXP or income curves.
#[derive(Default)]
struct Curve(Vec<(f64, f64)>);
impl Curve {
    fn push(&mut self, t: f64, gain: f64) {
        self.0.push((t, gain));
    }
    fn finish(&mut self) {
        self.0
            .sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        let mut sum = 0.;
        for (_, v) in &mut self.0 {
            sum += *v;
            *v = sum;
        }
    }
    fn at(&self, t: f64, smooth: bool) -> f64 {
        let i = self
            .0
            .partition_point(|&(at, _)| if smooth { at < t } else { at <= t });
        if i == 0 {
            return 0.;
        }
        let (last, sum) = self.0[i - 1];
        if smooth {
            if let Some(&(next, end)) = self.0.get(i) {
                let start = last.max(next - 60.);
                if t > start {
                    return sum + (end - sum) * (t - start) / (next - start);
                }
            }
        }
        sum
    }
    fn window(&self, t: f64, span: f64, smooth: bool) -> f64 {
        self.at(t, smooth) - self.at(t - span, smooth)
    }
}
#[derive(Default)]
struct Index {
    curves: [Curve; N],
    walls: Vec<(f64, f64)>,
}
impl Index {
    fn window(&self, t: f64, span: f64) -> [f64; N] {
        std::array::from_fn(|i| self.curves[i].window(t, span, true))
    }
    fn wall(&self, t: f64) -> f64 {
        let n = self.walls.partition_point(|&(a, _)| a <= t);
        self.walls[n.saturating_sub(1)].1 + t
    }
    fn active(&self, t: f64) -> f64 {
        let n = self
            .walls
            .partition_point(|&(offset, origin)| offset + origin <= t);
        let elapsed = t - self.walls[n.saturating_sub(1)].1;
        self.walls
            .get(n)
            .map_or(elapsed, |(offset, _)| elapsed.min(*offset))
    }
}
pub fn fill(
    data: &mut Value,
    run: &Segment,
    parts: &[(&Segment, f64)],
    book: &Book,
    active: bool,
    now: f64,
) {
    let length = run.active;
    if length <= 0. || !length.is_finite() {
        return;
    }
    let prices = book.for_record(run);
    let book = &prices;
    let mut index = Index::default();
    let mut recent_exp = 0.;
    let mut recent_gains = 0u64;
    let mut recent_kills = 0u64;
    let mut recent_damage = 0u64;
    let mut minute_damage = 0u64;
    let mut measured_at = None;
    let mut exp_seen = false;
    let mut offset = 0.;
    let mut slots = BTreeMap::<i64, f64>::new();
    for &(s, duration) in parts {
        index.walls.push((offset, s.start - offset));
        offset += duration;
    }
    // Tracker.finish resumes a trailing pause up to the actual end.
    // Ledger::end already discards the wait when it expired. A slot's
    // midpoint may fall *after* the last gain, inside this last pause.
    if !active && parts.last().is_some_and(|(p, _)| run.last > p.last) {
        index.walls.push((offset, run.last - offset));
    }
    for &(s, _) in parts {
        if measured_at.is_none() {
            measured_at = s.track.first_measured;
        }
        let mut gear = BTreeMap::<u32, VecDeque<_>>::new();
        if s.track.equipment.is_empty() {
            // Older checkpoints have only the decoded pieces.
            for piece in &s.gear {
                gear.entry(piece.id).or_default().push_back(Some(piece))
            }
        } else {
            for &(_, id, index) in &s.track.equipment {
                gear.entry(id)
                    .or_default()
                    .push_back(index.and_then(|i| s.gear.get(i)));
            }
        }
        let mut transfer = |index: &mut Index, at: f64, id: u32, n: i64| {
            if id == 0 {
                index.curves[1].push(at, n as f64);
                if n > 0 {
                    index.curves[2].push(at, n as f64);
                }
                return;
            }
            let used = n < 0;
            let unit = book.price(id, used).unwrap_or_default();
            let mut amount = unit * n.unsigned_abs() as f64;
            if !used && id / 1_000_000 == 1 {
                if let Some(queue) = gear.get_mut(&id) {
                    for p in queue.drain(..queue.len().min(n as usize)).flatten() {
                        if let Some((roll, _)) = book.gear(p) {
                            amount += roll - unit;
                        }
                    }
                }
            }
            index.curves[1].push(at, if used { -amount } else { amount });
            let ci = if used {
                4
            } else if crate::prices::basic_drop(id) {
                3
            } else {
                5
            };
            index.curves[ci].push(at, amount);
        };
        for &(t, id, n) in &s.track.transactions {
            let at = index.active(t);
            transfer(&mut index, at, id, n);
        }
        for Sample(t, exp, cash, items, damage, kills) in &s.track.points {
            // Tracker.summarize's five-minute EXP rate uses wall time;
            // only the chart and its one-minute rate remove pauses.
            if *t >= now - 300. {
                recent_exp += *exp as f64;
                recent_gains = recent_gains.saturating_add((*exp).max(0) as u64);
                recent_kills = recent_kills.saturating_add(*kills);
                recent_damage = recent_damage.saturating_add(*damage);
                if *t >= now - 60. {
                    minute_damage = minute_damage.saturating_add(*damage);
                }
            }
            let at = index.active(*t);
            if *exp != 0 {
                exp_seen = true;
                index.curves[0].push(at, *exp as f64);
                *slots.entry((*t / 10.).floor() as i64).or_default() += *exp as f64;
            }
            if *cash != 0 {
                transfer(&mut index, at, 0, *cash);
            }
            for &(id, n) in items {
                transfer(&mut index, at, id, n);
            }
        }
    }
    if index.walls.is_empty() {
        return;
    }
    for curve in &mut index.curves {
        curve.finish();
    }
    let mut chart_exp = Curve::default();
    for (slot, amount) in slots {
        chart_exp.push(index.active(slot as f64 * 10. + 5.), amount);
    }
    chart_exp.finish();
    let mut history = vec![];
    for n in (0..=30).rev() {
        let end = length - f64::from(n * 10);
        let span = end.min(60.);
        if span < 30. {
            continue;
        }
        let scale = 3600. / span;
        let v = index.window(end, 60.);
        history.push(
            json!({"t":run.start+end,"clock":index.wall(end),"exp":v[0]*scale,"net":v[1]*scale}),
        );
    }
    if active && length >= 30. {
        if exp_seen {
            data["exp_per_hour_5m"] = json!(recent_exp * 3600. / length.min(300.));
        }
        if let Some(last) = history.last() {
            data["net_per_hour_1m"] = last["net"].clone();
            data["exp_per_hour_1m"] = last["exp"].clone();
        }
    }
    // Combat.rows uses wall-clock windows, unlike the XP and income
    // graphs. Only the local anonymous trajectory survives serialization.
    // Do not turn incomplete capture into a zero-damage reading.
    if let Some(me) = data["combat"].get_mut(0) {
        let known = me["damage"].as_u64().is_some() && me["partial"] != true;
        let age = now - measured_at.unwrap_or(run.start);
        me["dps"] = json!((active && known).then(|| minute_damage as f64 / age.clamp(1., 60.)));
        me["dps_5m"] =
            json!(known.then(|| recent_damage as f64 / (now - run.start).clamp(1., 300.)));
        me["kills_5m"] = json!(recent_kills);
        if exp_seen {
            me["exp_received_5m"] = json!(recent_gains);
        }
        if let Some(first) = measured_at.filter(|_| known) {
            me["average_dps"] =
                json!(run.combat.damage as f64 / (length - index.active(first).max(0.)).max(1.));
        }
    }
    data["rate_history"] = Value::Array(history);
    let length = if active {
        length
    } else {
        length.max(index.active(run.start + 60.))
    };
    let step = ((length / 3600.).ceil() * 10.).max(10.);
    let first = length.min(60.);
    let span = length.clamp(10., 60.);
    let mut offsets = vec![first];
    while *offsets.last().unwrap() + step < length && offsets.len() < 360 {
        offsets.push(offsets.last().unwrap() + step)
    }
    if offsets.last() != Some(&length) {
        offsets.push(length)
    }
    let mut chart =
        json!({"start":run.start,"first":run.start+first,"step":step,"window":span,"bucket":step});
    let points = offsets
        .iter()
        .map(|&a| {
            let mut values = index.window(a, span);
            values[0] = chart_exp.window(a, span, true);
            values
        })
        .collect::<Vec<_>>();
    for (i, key) in ["exp", "net", "mesos", "basic", "cost", "other"]
        .iter()
        .enumerate()
    {
        chart[*key] = json!(points
            .iter()
            .map(|v| v[i].round_ties_even() as i64)
            .collect::<Vec<_>>())
    }
    if index.walls.len() > 1 {
        chart["times"] = json!(offsets
            .iter()
            .map(|&a| (index.wall(a) * 10.).round_ties_even() / 10.)
            .collect::<Vec<_>>())
    }
    data["timeline"] = chart
}

#[test]
fn finished_pause_includes_final_slot_center_but_expired_wait_does_not() {
    // The last 10-second slot is centered at 175, after gameplay stopped.
    // Tracker.finish records a 171..180 pause only for the manual end.
    let mut part = Segment {
        start: 100.,
        last: 171.,
        active: 71.,
        ..Default::default()
    };
    part.track.push(104., Event::Gain(10));
    part.track.push(170.5, Event::Gain(60));
    let book = Book::default();
    let mut row = json!({});
    let mut run = part.clone();
    run.last = 180.;
    fill(&mut row, &run, &[(&part, 71.)], &book, false, run.last);
    assert_eq!(row["timeline"]["times"], json!([160., 170., 180.]));
    assert_eq!(row["timeline"]["exp"], json!([59, 59, 60]));
    run.last = 171.;
    fill(&mut row, &run, &[(&part, 71.)], &book, false, run.last);
    assert!(row["timeline"]["times"].is_null());
    assert_eq!(row["timeline"]["exp"], json!([55, 55, 56]));
}

#[test]
fn anonymous_history_uses_observed_damage_and_wall_clock_windows() {
    use crate::combat::Meter;
    let mut old = Segment {
        start: 10.,
        last: 60.,
        active: 50.,
        ..Default::default()
    };
    let mut new = Segment {
        start: 610.,
        last: 660.,
        active: 50.,
        ..Default::default()
    };
    for (s, at, damage) in [(&mut old, 50., 800), (&mut new, 650., 600)] {
        let hit = Meter {
            damage,
            hits: 1,
            measured: true,
            ..Default::default()
        };
        s.track.push(at, Event::Action(0, hit));
        s.track.push(at, Event::Gain(100));
        s.track.push(at, Event::Kill(1));
        s.combat = hit;
        s.kills = 1;
        s.exp = 100;
        s.mobs.insert(1, 1);
    }
    new.track.push(655., Event::Loss(20));
    let mut s = crate::business::Stats::default();
    let mut combined = Segment {
        start: old.start,
        indices: vec![0, 1],
        ..Default::default()
    };
    combined.absorb(&old);
    combined.absorb(&new);
    combined.lost = 20;
    let bytes = serde_json::to_vec(&[old, new]).unwrap();
    s.segments = serde_json::from_slice(&bytes).unwrap();
    let book = Book::default();
    let row = crate::details::row(&combined, &s, &book, "ended", None, 660.);
    let own = &row["combat"][0];
    assert_eq!(own["exp_received_5m"], 100);
    assert_eq!(own["kills_5m"], 1);
    assert!(own["kill_exp_5m"].is_null());
    assert_eq!(own["kill_exp"], 2);
    assert_eq!(own["dps_5m"], 2.);
    assert!(own["dps"].is_null());
    assert_eq!(row["average_dps"], 1400. / 60.);
    // A restored run receives new team data for only its post-restart tail.
    combined.team.push(650., Event::Gain(1));
    let row = crate::details::row(&combined, &s, &book, "active", None, 660.);
    assert_eq!(row["dps"], 10.);
    assert_eq!(row["exp_per_hour_5m"], 80. * 3600. / 100.);
    assert_eq!(row["combat"][0]["exp_received_5m"], 100);
    assert_eq!(row["combat"][0]["kill_exp"], 2);
}

#[test]
fn missing_or_incomplete_damage_is_not_a_measured_zero() {
    let mut run = Segment {
        start: 1.,
        active: 60.,
        ..Default::default()
    };
    let s = crate::business::Stats::default();
    let book = Book::default();
    for (measured, partial) in [(false, 0), (true, 1), (true, 0)] {
        run.combat.measured = measured;
        run.combat.partial = partial;
        let row = crate::details::row(&run, &s, &book, "active", None, 61.);
        let expected = (measured && partial == 0).then_some(0.);
        assert_eq!(row["dps"].as_f64(), expected);
        assert_eq!(row["combat"][0]["dps_5m"].as_f64(), expected);
        assert_eq!(row["average_dps"].as_f64(), expected);
        assert!(row["exp_per_hour_5m"].is_null());
    }
}

#[test]
fn rolling_rates_pause_and_long_trace() {
    let mut s = Segment {
        start: 1.,
        active: 7800.,
        last: 7801.,
        ..Default::default()
    };
    for n in 1..=7801 {
        s.track.push(f64::from(n), Event::Gain(1));
    }
    s.track.push(7801., Event::Loss(5));
    s.track.push(7801., Event::Money(40));
    assert!(s.track.points.len() <= 2048);
    assert_eq!(s.track.points.iter().map(|p| p.1).sum::<i64>(), 7796);
    let mut data = json!({"combat":[{}]});
    fill(
        &mut data,
        &s,
        &[(&s, s.active)],
        &Book::default(),
        true,
        7801.,
    );
    // Python bisect_left at tied final timestamps counts -5 before +1.
    assert_eq!(data["exp_per_hour_1m"], 3240.);
    assert_eq!(data["exp_per_hour_5m"], 3552.);
    // Cumulative has no preceding event over which to spread the first gain.
    assert_eq!(data["net_per_hour_1m"], 0.);
    assert!(data["timeline"]["exp"].as_array().unwrap().len() <= 361);
    let mut later = Segment {
        start: 9000.,
        active: 50.,
        ..Default::default()
    };
    later.track.push(9050., Event::Gain(25));
    let run = Segment {
        start: 1.,
        active: 7850.,
        ..Default::default()
    };
    fill(
        &mut data,
        &run,
        &[(&s, s.active), (&later, 50.)],
        &Book::default(),
        true,
        9050.,
    );
    assert_eq!(data["exp_per_hour_1m"], 1800.);
    assert_eq!(data["exp_per_hour_5m"], 300.);
    assert_eq!(
        data["timeline"]["times"]
            .as_array()
            .unwrap()
            .last()
            .unwrap(),
        9050.
    );
}

#[test]
fn cumulative_matches_the_old_boundary_and_one_minute_spread() {
    let mut curve = Curve(vec![(0., 10.), (40., 20.), (140., 100.)]);
    curve.finish();
    let times = [0., 10., 20., 40., 60., 80., 110., 140., 150.];
    assert_eq!(
        times.map(|t| curve.at(t, true)),
        [0., 15., 20., 30., 30., 30., 80., 130., 130.]
    );
}
#[test]
fn seventy_minute_chart_keeps_each_window_uniform_and_excludes_a_long_pause() {
    for pause in [0., 600.] {
        let mut a = Segment {
            start: 100.,
            active: 2100.,
            ..Default::default()
        };
        let mut b = Segment {
            start: 2200. + pause,
            active: 2100.,
            ..Default::default()
        };
        for n in 0..210 {
            for part in [&mut a, &mut b] {
                part.track
                    .push(part.start + 10. * f64::from(n), Event::Gain(400));
            }
        }
        let run = Segment {
            start: 100.,
            active: 4200.,
            ..Default::default()
        };
        let mut data = json!({"combat":[{}]});
        fill(
            &mut data,
            &run,
            &[(&a, a.active), (&b, b.active)],
            &Book::default(),
            true,
            4300. + pause,
        );
        let line = &data["timeline"];
        assert_eq!(
            (line["step"].as_f64(), line["window"].as_f64()),
            (Some(20.), Some(60.))
        );
        let values = line["exp"].as_array().unwrap();
        assert!(values[5..values.len() - 5].iter().all(|n| n == 2400));
        assert_eq!(
            line["times"].as_array().unwrap().last().unwrap(),
            &(4300. + pause)
        );
    }
}
