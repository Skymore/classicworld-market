//! Bounded numeric history. Samples contain no session, character or party identifiers.
use crate::{
    ledger::{Event, Segment},
    prices::Book,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;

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
    pub recent: VecDeque<(f64, u32, u64)>,
}
impl Track {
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
                self.recent.truncate(8)
            }
            Event::Used(id, n, _) => p.item(id, -(n as i64)),
            Event::Action(_, m) if m.damage > 0 => p.4 = m.damage,
            Event::Kill(_) => p.5 = 1,
            _ => return,
        }
        if let Some(last) = self.points.back_mut().filter(|x| x.0.floor() == at.floor()) {
            last.merge(p);
            return;
        }
        if self.points.len() >= 2048 {
            // Keep the latest six minutes at full resolution. Coarsen only older samples.
            let mut merged = VecDeque::<Sample>::new();
            let mut step = 10.;
            while self.points.len() >= 2048 {
                for x in self.points.drain(..) {
                    if let Some(prev) = merged
                        .back_mut()
                        .filter(|v| x.0 < at - 360. && (v.0 / step).floor() == (x.0 / step).floor())
                    {
                        prev.merge(x)
                    } else {
                        merged.push_back(x)
                    }
                }
                std::mem::swap(&mut self.points, &mut merged);
                step *= 2.;
                if step > 86400. {
                    self.points.pop_front();
                    break;
                }
            }
        }
        self.points.push_back(p)
    }
}
const N: usize = 8;
#[derive(Default)]
struct Index {
    times: Vec<f64>,
    prefix: Vec<[f64; N]>,
    walls: Vec<(f64, f64)>,
}
impl Index {
    fn push(&mut self, t: f64, mut v: [f64; N]) {
        if let Some(last) = self.prefix.last() {
            for i in 0..N {
                v[i] += last[i]
            }
        }
        self.times.push(t);
        self.prefix.push(v);
    }
    fn at(&self, t: f64) -> [f64; N] {
        let n = self.times.partition_point(|&a| a <= t);
        if n == 0 {
            [0.; N]
        } else {
            self.prefix[n - 1]
        }
    }
    fn window(&self, t: f64, span: f64) -> [f64; N] {
        let mut v = self.at(t);
        if t > span {
            let previous = self.at(t - span);
            for i in 0..N {
                v[i] -= previous[i]
            }
        }
        v
    }
    fn wall(&self, t: f64) -> f64 {
        let n = self.walls.partition_point(|&(a, _)| a <= t);
        self.walls[n.saturating_sub(1)].1 + t
    }
}
pub fn fill(data: &mut Value, run: &Segment, parts: &[(&Segment, f64)], book: &Book, active: bool) {
    let length = run.active;
    if length <= 0. || !length.is_finite() {
        return;
    }
    let mut index = Index::default();
    let mut offset = 0.;
    let mut recent = Vec::new();
    let mut last = index.times.last().copied().unwrap_or_default();
    for &(s, duration) in parts {
        index.walls.push((offset, s.start - offset));
        recent.extend(s.track.recent.iter().rev().copied());
        let mut gear = std::collections::BTreeMap::<u32, VecDeque<_>>::new();
        for piece in &s.gear {
            gear.entry(piece.id).or_default().push_back(piece)
        }
        for Sample(t, exp, cash, items, damage, kills) in &s.track.points {
            let mut v = [
                *exp as f64,
                *cash as f64,
                (*cash).max(0) as f64,
                0.,
                0.,
                0.,
                *damage as f64,
                *kills as f64,
            ];
            for &(id, n) in items {
                let used = n < 0;
                let mut amount = book.price(id, used).unwrap_or_default() * n.unsigned_abs() as f64;
                if !used && id / 1_000_000 == 1 {
                    if let Some((p, _)) = gear
                        .get_mut(&id)
                        .and_then(VecDeque::pop_front)
                        .and_then(|p| book.gear(p))
                    {
                        amount = p;
                    }
                }
                v[1] += if used { -amount } else { amount };
                v[if used {
                    4
                } else if crate::prices::basic_drop(id) {
                    3
                } else {
                    5
                }] += amount;
            }
            last = last.max(offset + (*t - s.start).clamp(0., duration));
            index.push(last, v);
        }
        offset += duration;
    }
    data["recent"] = Value::Array(
        recent
            .iter()
            .rev()
            .take(8)
            .map(|&(t, id, n)| crate::details::item(book, id, n, t, None))
            .collect(),
    );
    if index.times.is_empty() {
        return;
    }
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
    let window = index.window(length, 300.);
    if active && length >= 30. {
        data["exp_per_hour_5m"] = json!(window[0] * 3600. / length.min(300.));
        if let Some(last) = history.last() {
            data["net_per_hour_1m"] = last["net"].clone();
            data["exp_per_hour_1m"] = last["exp"].clone();
        }
    }
    if active {
        let dps = index.window(length, 60.)[6] / length.min(60.);
        data["dps"] = json!(dps);
        data["combat"][0]["dps"] = json!(dps)
    }
    if let Some(me) = data["combat"].get_mut(0) {
        me["dps_5m"] = json!(window[6] / length.min(300.));
        me["kills_5m"] = json!(window[7] as u64);
    }
    data["rate_history"] = Value::Array(history);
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
        .map(|&a| index.window(a, span))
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
    if parts.len() > 1 {
        chart["times"] = json!(offsets.iter().map(|&a| index.wall(a)).collect::<Vec<_>>())
    }
    data["timeline"] = chart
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
    fill(&mut data, &s, &[(&s, s.active)], &Book::default(), true);
    assert_eq!(data["exp_per_hour_1m"], 3300.);
    assert_eq!(data["exp_per_hour_5m"], 3540.);
    assert_eq!(data["net_per_hour_1m"], 2400.);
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
    );
    assert_eq!(data["exp_per_hour_1m"], 1800.);
    assert_eq!(
        data["timeline"]["times"]
            .as_array()
            .unwrap()
            .last()
            .unwrap(),
        9050.
    );
}
