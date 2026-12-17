//! Local three-day map observations, without names or packet bodies.
//! Hour buckets keep the cost independent of the number of game frames.
use crate::{
    business::{State, Stats},
    Result,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};
#[derive(Default, Serialize, Deserialize)]
struct Hour {
    key: String,
    map: u32,
    hour: u64,
    active: f64,
    loss: [u32; 2],
    on: BTreeMap<i32, f64>,
    #[serde(default)]
    totals: BTreeMap<i32, f64>,
}
#[derive(Default)]
pub struct Memory {
    rows: Vec<Hour>,
    // Legacy aliases are kept only for this capture. Only the live hourly
    // aggregates go to buff-memory.json, so restarting never doubles them.
    legacy: Vec<Hour>,
    loading: Option<std::thread::JoinHandle<Vec<Hour>>>,
    dirty: bool,
    saved: f64,
}
fn alias(name: &str) -> String {
    hex::encode(Sha256::digest(name.as_bytes()))
}
fn imported(rows: Vec<serde_json::Value>, now: f64) -> Vec<Hour> {
    let mut out = Vec::new();
    for r in rows {
        let Some(t) = r["ended_at"]
            .as_f64()
            .filter(|&t| (0.0..=72. * 3600.).contains(&(now - t)))
        else {
            continue;
        };
        let key = if let Some(name) = r["character"]["key"].as_str().filter(|n| !n.is_empty()) {
            alias(name)
        } else if let Some(id) = r["character"]["key"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
        {
            hex::encode(Sha256::digest(id.to_le_bytes()))
        } else {
            continue;
        };
        for p in r["segments"].as_array().into_iter().flatten() {
            let Some(map) = p["map_id"].as_u64().and_then(|n| u32::try_from(n).ok()) else {
                continue;
            };
            let Some(active) = p["active_seconds"]
                .as_f64()
                .filter(|&n| (0.0..=86400.).contains(&n))
            else {
                continue;
            };
            let loss = |k: &str| p[k].as_u64().filter(|&n| n <= 999_999).unwrap_or_default() as u32;
            let effects = |k: &str| {
                p[k].as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(k, v)| {
                        Some((
                            k.parse::<i32>().ok()?,
                            v.as_f64().filter(|n| (0.0..=86400.).contains(n))?,
                        ))
                    })
                    .take(1024)
                    .collect()
            };
            out.push(Hour {
                key: key.clone(),
                hour: t as u64 / 3600,
                map,
                active,
                loss: [loss("max_hit"), loss("mp_cost")],
                on: effects("buffs"),
                totals: effects("buff_totals"),
            });
            if out.len() >= 4096 {
                return out;
            }
        }
    }
    out.sort_by_key(|h| h.hour);
    out
}
impl Memory {
    pub fn load() -> Self {
        let rows = crate::home()
            .ok()
            .and_then(|d| crate::sync::read(&d.join("buff-memory.json")).ok())
            .and_then(|v| serde_json::from_value::<Vec<Hour>>(v).ok())
            .filter(|v| v.len() <= 4096)
            .unwrap_or_default();
        let loading = crate::home()
            .ok()
            .map(|dir| {
                dir.with_file_name("ClassicWorldMarket")
                    .join("captures/grind/history.sqlite")
            })
            .filter(|p| p.is_file())
            .and_then(|db| {
                std::thread::Builder::new()
                    .name("grind-recent-buffs".into())
                    .spawn(move || {
                        imported(crate::legacy::rows(&db).unwrap_or_default(), crate::now())
                    })
                    .ok()
            });
        Self {
            rows,
            loading,
            legacy: Vec::new(),
            ..Default::default()
        }
    }
    fn history(
        &self,
        key: &str,
        old_key: Option<&str>,
        map: u32,
        hour: u64,
    ) -> ([u32; 2], BTreeSet<i32>, BTreeMap<i32, f64>) {
        let mut elapsed = 0.;
        let mut sum = BTreeMap::new();
        let mut peak = [0; 2];
        let mut totals = BTreeMap::new();
        for h in self.legacy.iter().chain(&self.rows).filter(|h| {
            (h.key == key || Some(h.key.as_str()) == old_key)
                && h.hour <= hour
                && hour - h.hour < 72
        }) {
            peak[1] = peak[1].max(h.loss[1]);
            if h.map != map {
                continue;
            }
            peak[0] = peak[0].max(h.loss[0]);
            elapsed += h.active;
            totals.extend(&h.totals);
            for (&id, &time) in &h.on {
                *sum.entry(id).or_insert(0.) += time
            }
        }
        (
            peak,
            sum.into_iter()
                .filter_map(|(id, n)| {
                    (id != 0 && elapsed >= 600. && n > elapsed * 0.5).then_some(id)
                })
                .collect(),
            totals,
        )
    }
    pub fn observe(&mut self, s: &Stats, st: &mut State, t: f64) {
        let (Some(actor), Some((_, map))) = (st.actor, st.location) else {
            return;
        };
        let hour = t as u64 / 3600;
        let key = hex::encode(Sha256::digest(actor.to_le_bytes()));
        // Timestamp and cache age belong to a single connection. Polling
        // a different actor must not steal time or resurrect old map pins.
        let last = st.assist.pin_last.replace((actor, map, t));
        let dt = last
            .filter(|(a, m, _)| *a == actor && *m == map)
            .map(|v| t - v.2)
            .unwrap_or_default();
        if self.loading.as_ref().is_some_and(|h| h.is_finished()) {
            self.legacy = self.loading.take().unwrap().join().unwrap_or_default();
        }
        if dt <= 0.
            || dt > 2.
            || t >= st.assist.pin_refresh
            || !st.assist.pin_imported && self.loading.is_none()
        {
            self.rows.retain(|h| h.hour <= hour && hour - h.hour < 72);
            let old = st.name.as_deref().map(alias);
            let (loss, pins, totals) = self.history(&key, old.as_deref(), map, hour);
            st.assist.pin_totals = totals;
            st.assist.history = loss;
            st.assist.pinned = pins;
            st.assist.pin_imported = self.loading.is_none();
            st.assist.pin_refresh = t + 60.;
        }
        if dt > 0. && dt <= 2. && s.phase(st.ledger_id()) == Some(true) {
            let i = if let Some(i) = self
                .rows
                .iter()
                .rposition(|h| h.key == key && h.map == map && h.hour == hour)
            {
                i
            } else {
                if self.rows.len() >= 4096 {
                    self.rows.remove(0);
                }
                self.rows.push(Hour {
                    key,
                    map,
                    hour,
                    ..Default::default()
                });
                self.rows.len() - 1
            };
            let h = &mut self.rows[i];
            h.active += dt;
            for id in st.active_buffs(t) {
                *h.on.entry(id).or_default() += dt;
                if let Some(total) = st.durations.get(&id) {
                    h.totals.insert(id, *total);
                }
            }
            for k in 0..2 {
                h.loss[k] = h.loss[k].max(st.assist.max_loss[k]);
            }
            self.dirty = true;
        }
        if self.dirty && t - self.saved > 60. {
            let _ = self.save();
            self.saved = t;
        }
    }
    fn save(&mut self) -> Result<()> {
        let dir = crate::home()?;
        fs::create_dir_all(&dir)?;
        let temp = dir.join(format!(
            "buff-memory-{}-{}.part",
            std::process::id(),
            crate::now()
        ));
        let f = fs::File::create_new(&temp)?;
        let result = (|| -> Result<()> {
            serde_json::to_writer(&f, &self.rows)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&temp, dir.join("buff-memory.json"))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        } else {
            self.dirty = false
        }
        result
    }
}
impl Drop for Memory {
    fn drop(&mut self) {
        if self.dirty {
            let _ = self.save();
        }
    }
}
#[test]
fn map_character_and_time_boundaries() {
    let mut mem = Memory::default();
    for (key, map, hour, loss) in [
        ("a", 1, 100, [25, 4]),
        ("a", 1, 28, [200, 44]),
        ("a", 2, 99, [100, 9]),
        ("b", 1, 100, [222, 66]),
    ] {
        mem.rows.push(Hour {
            key: key.into(),
            map,
            hour,
            loss,
            active: 600.,
            on: [(1, 300.), (2, 301.), (-2000001, 301.)].into(),
            totals: Default::default(),
        })
    }
    assert_eq!(
        mem.history("a", None, 1, 100),
        ([25, 9], [2, -2000001].into(), BTreeMap::new())
    );
    assert_eq!(
        mem.history("a", None, 1, 172),
        ([0, 0], BTreeSet::new(), BTreeMap::new())
    )
}

#[test]
fn old_pins_include_potions_for_same_character_map_and_last_three_days() {
    let sample = serde_json::json!({"ended_at":360000.,"character":{"key":"sample"},
        "segments":[{"map_id":42,"active_seconds":600,"buffs":{"-2000001":301,"2001002":300},
          "buff_totals":{"-2000001":90,"2001002":120},"max_hit":210,"mp_cost":32}]});
    let mut m = Memory::default();
    m.legacy = imported(vec![sample], 360000.);
    let key = alias("sample");
    let (loss, ids, totals) = m.history("other", Some(&key), 42, 100);
    assert_eq!(
        (loss, ids, totals[&-2000001]),
        ([210, 32], [-2000001].into(), 90.)
    );
    assert!(m.history("other", None, 42, 100).1.is_empty());
    assert!(m.history("other", Some(&key), 41, 100).1.is_empty());
    assert!(m.history("other", Some(&key), 42, 172).1.is_empty());
    assert!(m.rows.is_empty());
}

#[test]
fn alternating_sessions_refresh_and_credit_only_their_own_character() {
    use crate::ledger::Event;
    let mut s = Stats::default();
    let mut a = State::default();
    let mut b = State::default();
    let mut mem = Memory::default();
    for (actor, st) in [(1u32, &mut a), (2, &mut b)] {
        st.actor = Some(actor);
        st.location = Some((1, 10));
        mem.rows.push(Hour {
            key: hex::encode(Sha256::digest(actor.to_le_bytes())),
            map: 10,
            active: 600.,
            loss: [actor * 100, actor * 10],
            on: [(actor as i32, 360.)].into(),
            totals: [(actor as i32, 30.)].into(),
            ..Default::default()
        });
        for i in 10..=12 {
            s.account(st.ledger_id(), i as f64, Event::Gain(10));
        }
    }
    // Synthetic times below the persistence interval.
    for t in [13., 14., 15.] {
        mem.observe(&s, &mut a, t);
        mem.observe(&s, &mut b, t);
    }
    mem.dirty = false;
    assert_eq!(a.assist.history, [100, 10]);
    assert_eq!(b.assist.history, [200, 20]);
    assert_eq!(a.assist.pinned, [1].into());
    assert_eq!(b.assist.pinned, [2].into());
    assert_eq!(mem.rows[0].active, 602.);
    assert_eq!(mem.rows[1].active, 602.);
    a.assist.new_map();
    a.location = Some((1, 20));
    mem.observe(&s, &mut a, 16.);
    assert_eq!(a.assist.history, [0, 10]);
    assert!(a.assist.pinned.is_empty());
    a.assist.new_map();
    a.actor = Some(2);
    a.location = Some((1, 10));
    mem.observe(&s, &mut a, 17.);
    assert_eq!(a.assist.history, [200, 20]);
    assert_eq!(a.assist.pinned, [2].into());
    assert_eq!(mem.rows[1].active, 602.);
}
