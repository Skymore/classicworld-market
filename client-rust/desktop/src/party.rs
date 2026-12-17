//! In-memory attribution. Raw character identifiers and party names never
//! enter summary files. Keep rates bounded even during day-long sessions.
use crate::{
    business::State,
    ledger::{Event, Segment},
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
static EXP: &[(u32, u64)] = include!(concat!(env!("OUT_DIR"), "/mob_exp.rs"));
fn base(id: u32) -> Option<u64> {
    EXP.binary_search_by_key(&id, |r| r.0)
        .ok()
        .map(|i| EXP[i].1)
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Counts {
    damage: u64,
    hits: u64,
    kills: u64,
    received: u64,
    points: u64,
    missing: bool,
    partial: bool,
    measured: bool,
}
impl Counts {
    fn add(&mut self, c: Self) {
        self.damage = self.damage.saturating_add(c.damage);
        self.received = self.received.saturating_add(c.received);
        self.points = self.points.saturating_add(c.points);
        self.hits += c.hits;
        self.kills += c.kills;
        self.missing |= c.missing;
        self.partial |= c.partial;
        self.measured |= c.measured;
    }
    fn kill(id: u32) -> Self {
        let exp = base(id);
        Self {
            kills: 1,
            points: exp.unwrap_or_default(),
            missing: exp.is_none(),
            ..Default::default()
        }
    }
    fn value(self) -> Option<u64> {
        (!self.missing).then_some(self.points)
    }
}
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Player {
    total: Counts,
    first: Option<(f64, f64)>,
    recent: VecDeque<(f64, Counts)>,
}
impl Player {
    fn push(&mut self, t: f64, c: Counts) {
        self.total.add(c);
        if let Some((_, v)) = self
            .recent
            .back_mut()
            .filter(|(at, _)| at.floor() == t.floor())
        {
            v.add(c);
            return;
        }
        while self.recent.len() >= 302 || self.recent.front().is_some_and(|(at, _)| t - at > 300.) {
            self.recent.pop_front();
        }
        self.recent.push_back((t, c));
    }
    fn current_dps(&self, now: f64) -> Option<f64> {
        let (first, _) = self.first?;
        (self.total.measured && !self.total.partial)
            .then(|| self.window(now, 60.).damage as f64 / (now - first).clamp(1., 60.))
    }
    fn window(&self, t: f64, span: f64) -> Counts {
        let mut result = Counts::default();
        for (at, v) in self.recent.iter().rev() {
            if t - at > span {
                break;
            }
            if *at <= t {
                result.add(*v);
            }
        }
        result
    }
}
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Team(BTreeMap<u32, Player>);
impl Team {
    pub(crate) fn local_dps(&self, now: f64) -> Option<f64> {
        self.0.get(&0)?.current_dps(now)
    }
    pub fn push(&mut self, t: f64, e: Event) {
        self.record(t, e, 0.);
    }
    pub fn record(&mut self, t: f64, e: Event, observed: f64) {
        let (id, c) = match e {
            Event::Gain(n) => (
                0,
                Counts {
                    received: n,
                    ..Default::default()
                },
            ),
            Event::Kill(m) => (0, Counts::kill(m)),
            Event::Action(_, m) => match m.source {
                Some((id, mob)) if m.party_kills > 0 => (id, Counts::kill(mob)),
                Some((id, _)) => (
                    id,
                    Counts {
                        damage: m.party_damage,
                        measured: m.party_measured || m.party_hits > 0,
                        hits: m.party_hits,
                        partial: m.partial > 0,
                        ..Default::default()
                    },
                ),
                None if m.measured || m.attacks > 0 || m.hits > 0 || m.partial > 0 => (
                    0,
                    Counts {
                        damage: m.damage,
                        measured: m.measured || m.hits > 0,
                        hits: m.hits,
                        partial: m.partial > 0,
                        ..Default::default()
                    },
                ),
                _ => return,
            },
            _ => return,
        };
        if id == 0 || self.0.len() < 32 || self.0.contains_key(&id) {
            let player = self.0.entry(id).or_default();
            if c.measured {
                player.first.get_or_insert((t, observed));
            }
            player.push(t, c);
        }
    }
    pub fn merge(&mut self, other: &Self, active: f64) {
        for (&id, p) in &other.0 {
            if id != 0 && self.0.len() >= 32 && !self.0.contains_key(&id) {
                continue;
            }
            let dest = self.0.entry(id).or_default();
            dest.total.add(p.total);
            if dest.first.is_none() {
                dest.first = p.first.map(|(t, at)| (t, at + active));
            }
            dest.recent.extend(p.recent.iter().copied());
            while dest.recent.len() > 302 {
                dest.recent.pop_front();
            }
        }
    }
}
fn ratio(x: Option<u64>, y: Option<u64>) -> Option<f64> {
    Some(x? as f64 * 100. / y.filter(|n| *n != 0)? as f64)
}
fn totals(rows: &[Value], key: &str) -> Option<u64> {
    rows.iter()
        .try_fold(0u64, |sum, v| sum.checked_add(v[key].as_u64()?))
}
pub fn fill(v: &mut Value, s: &Segment, live: Option<&State>, now: f64, active: bool) {
    let mut me = v["combat"][0].take();
    let from_raw = !s.team.0.is_empty();
    let mut rows = vec![];
    let mut players = s
        .team
        .0
        .keys()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    players.insert(0);
    if let Some(l) = live {
        players.extend(
            l.battle
                .names
                .keys()
                .copied()
                .filter(|k| Some(*k) != l.actor),
        );
        v["party_known"] = json!(!l.battle.names.is_empty());
    }
    let empty = Player::default();
    let span = (now - s.start).max(1.);
    let mut known_kills = 0;
    for id in players {
        let own = id == 0;
        let p = s.team.0.get(&id).unwrap_or(&empty);
        let all = p.total;
        let five = p.window(now, 300.);
        let away = !own && live.is_none_or(|l| !l.battle.member(l.actor, id));
        let mut row = if own {
            me.take()
        } else {
            known_kills += all.kills;
            let name = live
                .and_then(|l| l.battle.names.get(&id))
                .cloned()
                .unwrap_or_else(|| format!("队友 {}", rows.len()));
            json!({"character_id":rows.len(),"name":name,"self":false,"away":away,"kills":all.kills,"damage":all.measured.then_some(all.damage),"hits":all.hits,"partial":all.partial})
        };
        if own {
            row["exp_received"] = json!(s.exp);
            if from_raw && all.received == s.exp {
                row["exp_received_5m"] = json!(five.received)
            }
            // Tracker.summarize always uses segment kill counts for
            // ourselves. Team data may only cover the post-restart tail.
            if s.mobs.values().try_fold(0u64, |sum, &n| sum.checked_add(n)) == Some(s.kills) {
                row["kill_exp"] = json!(s.mobs.iter().try_fold(0u64, |sum, (&k, &n)| sum
                    .checked_add(base(k)?.checked_mul(n)?)))
            }
        }
        if from_raw && (!own || all.kills == s.kills) {
            row["kills_5m"] = five.kills.into();
            row["kill_exp_5m"] = json!(five.value());
            if !own {
                row["kill_exp"] = json!(all.value());
            }
        } else if own {
            // A saved aggregate cannot tell which mob was killed last.
            // Only copy the full value if every kill falls in the window.
            if let Some(n) = row["kills_5m"].as_u64() {
                if n == 0 {
                    row["kill_exp_5m"] = json!(0);
                } else if n == s.kills {
                    row["kill_exp_5m"] = row["kill_exp"].clone();
                }
            }
        }
        if from_raw && (!own || all.damage == s.combat.damage && all.hits == s.combat.hits) {
            let measured = all.measured && !all.partial;
            let (_, at) = p.first.unwrap_or((s.start, 0.));
            row["partial"] = all.partial.into();
            row["dps"] = json!(if active && !away {
                p.current_dps(now)
            } else {
                None
            });
            row["dps_5m"] = json!(measured.then_some(five.damage as f64 / span.min(300.)));
            row["average_dps"] =
                json!((measured && s.active > 0.)
                    .then(|| all.damage as f64 / (s.active - at).max(1.)));
        }
        if own
            && live.is_some_and(|l| {
                l.client_at
                    .is_none_or(|t| !(0.0..=60.).contains(&(now - t)))
            })
        {
            for k in ["dps", "dps_5m", "average_dps"] {
                row[k] = Value::Null
            }
            row["partial"] = true.into()
        }
        rows.push(row)
    }
    if !from_raw && v["combat"].get(1).is_some() {
        rows.push(v["combat"][1].take())
    }
    for suffix in ["", "_5m"] {
        let key = format!("kill_exp{suffix}");
        let sum = if known_kills == s.combat.party_kills {
            totals(&rows, &key)
        } else {
            None
        };
        for r in &mut rows {
            let xp = r[&key].as_u64();
            r[format!("exp_contribution{suffix}")] = json!(ratio(xp, sum));
            r[format!("exp_yield{suffix}")] =
                json!(ratio(r[format!("exp_received{suffix}")].as_u64(), xp));
        }
    }
    for k in ["dps", "average_dps"] {
        v[k] = rows[0][k].clone()
    }
    rows[1..].sort_by(|a, b| {
        a["away"]
            .as_bool()
            .cmp(&b["away"].as_bool())
            .then_with(|| {
                b["damage"]
                    .as_u64()
                    .unwrap_or(0)
                    .cmp(&a["damage"].as_u64().unwrap_or(0))
            })
            .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
    });
    v["combat"] = Value::Array(rows)
}
#[test]
fn attribution_and_missing_capture() {
    use crate::combat::Meter;
    let mut s = Segment {
        active: 350.,
        exp: 40,
        kills: 1,
        mobs: [(1, 1)].into(),
        ..Default::default()
    };
    s.combat.party_kills = 1;
    s.team.push(1., Event::Gain(30));
    s.team.push(85., Event::Gain(10));
    s.team.push(99., Event::Kill(1));
    s.team.push(
        105.,
        Event::Action(
            0,
            Meter {
                source: Some((67890123, 2)),
                party_kills: 1,
                ..Default::default()
            },
        ),
    );
    s.team.push(
        106.,
        Event::Action(
            0,
            Meter {
                source: Some((67890123, 0)),
                party_damage: 3000,
                party_hits: 5,
                ..Default::default()
            },
        ),
    );
    let mut v = json!({"combat":[{"self":true}]});
    fill(&mut v, &s, Some(&State::default()), 350., true);
    let rows = &v["combat"];
    assert_eq!(rows[0]["exp_received_5m"], 10);
    assert_eq!(rows[0]["exp_yield"], 4000.);
    assert!(rows[0]["dps"].is_null() && rows[0]["partial"] == true);
    assert_eq!(rows[1]["exp_contribution_5m"], 200. / 3.);
    assert_eq!(rows[1]["dps_5m"], 10.);
    assert!(rows[1]["exp_received_5m"].is_null());
    assert!(!v.to_string().contains("67890123"));
    assert!(!serde_json::to_string(&s).unwrap().contains("67890123"));
}
