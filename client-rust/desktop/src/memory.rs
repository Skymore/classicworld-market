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
}
#[derive(Default)]
pub struct Memory {
    rows: Vec<Hour>,
    previous: Option<(u32, u32, f64)>,
    dirty: bool,
    saved: f64,
    refresh: f64,
}
impl Memory {
    pub fn load() -> Self {
        let rows = crate::home()
            .ok()
            .and_then(|d| crate::sync::read(&d.join("buff-memory.json")).ok())
            .and_then(|v| serde_json::from_value::<Vec<Hour>>(v).ok())
            .filter(|v| v.len() <= 4096)
            .unwrap_or_default();
        Self {
            rows,
            ..Default::default()
        }
    }
    fn history(&self, key: &str, map: u32, hour: u64) -> ([u32; 2], BTreeSet<i32>) {
        let mut elapsed = 0.;
        let mut sum = BTreeMap::new();
        let mut peak = [0; 2];
        for h in self
            .rows
            .iter()
            .filter(|h| h.key == key && h.hour <= hour && hour - h.hour < 72)
        {
            peak[1] = peak[1].max(h.loss[1]);
            if h.map != map {
                continue;
            }
            peak[0] = peak[0].max(h.loss[0]);
            elapsed += h.active;
            for (&id, &time) in &h.on {
                *sum.entry(id).or_insert(0.) += time
            }
        }
        (
            peak,
            sum.into_iter()
                .filter_map(|(id, n)| {
                    (id > 0 && elapsed >= 600. && n > elapsed * 0.5).then_some(id)
                })
                .collect(),
        )
    }
    pub fn observe(&mut self, s: &Stats, st: &mut State, t: f64) {
        let (Some(actor), Some((_, map))) = (st.actor, st.location) else {
            return;
        };
        let hour = t as u64 / 3600;
        let key = hex::encode(Sha256::digest(actor.to_le_bytes()));
        let last = self.previous.replace((actor, map, t));
        let dt = last
            .filter(|(a, m, _)| *a == actor && *m == map)
            .map(|v| t - v.2)
            .unwrap_or_default();
        if dt <= 0. || dt > 2. || t >= self.refresh {
            self.rows.retain(|h| h.hour <= hour && hour - h.hour < 72);
            let (loss, pins) = self.history(&key, map, hour);
            st.assist.history = loss;
            st.assist.pinned = pins;
            self.refresh = t + 60.;
        }
        if dt > 0. && dt <= 2. && s.phase(Some(actor)) == Some(true) {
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
                *h.on.entry(id).or_default() += dt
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
            on: [(1, 300.), (2, 301.)].into(),
        })
    }
    assert_eq!(mem.history("a", 1, 100), ([25, 9], [2].into()));
    assert_eq!(mem.history("a", 1, 172), ([0, 0], BTreeSet::new()))
}
