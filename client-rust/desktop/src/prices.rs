//! Default 72-hour median, fallback to NPC prices. Unknowns stay visible.
use crate::{business::Stats, ledger::Segment, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
const NPC: &[(u32, u64)] = include!(concat!(env!("OUT_DIR"), "/npc.rs"));
#[derive(Default, Serialize, Deserialize)]
struct Quote {
    typical: Option<f64>,
    npc_sell: Option<f64>,
    npc_shop: Option<f64>,
}
#[derive(Default, Serialize, Deserialize)]
pub struct Book {
    items: BTreeMap<u32, Quote>,
}
impl Book {
    pub fn load() -> Self {
        crate::home()
            .ok()
            .and_then(|p| crate::sync::read(&p.join("prices.json")).ok())
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }
    fn price(&self, id: u32, cost: bool) -> Option<f64> {
        if cost && matches!(id / 10000, 207 | 233) {
            return Some(0.);
        }
        if id == 2020027 {
            return Some(750.);
        }
        let row = self.items.get(&id);
        let typical = row.and_then(|r| r.typical).filter(|p| *p > 0.);
        let known = row.map(|_| 0.);
        if cost {
            return typical.or_else(|| row?.npc_shop).or(known);
        }
        let npc = row.and_then(|r| r.npc_sell).or_else(|| {
            NPC.binary_search_by_key(&id, |x| x.0)
                .ok()
                .map(|i| NPC[i].1 as f64)
        });
        typical
            .filter(|p| id / 10000 != 400 || npc.is_none_or(|sell| *p > sell * 1.3))
            .or(npc)
            .or(known)
    }
    pub fn value(&self, s: &Segment) -> (u64, u64, usize) {
        let mut missing = 0;
        let mut total = |rows: &BTreeMap<u32, u64>, cost| {
            rows.iter()
                .map(|(&id, &n)| {
                    self.price(id, cost)
                        .filter(|v| *v >= 0. && *v <= 1e13)
                        .unwrap_or_else(|| {
                            missing += 1;
                            0.
                        })
                        * n as f64
                })
                .sum::<f64>()
                .round_ties_even() as u64
        };
        (total(&s.loot, false), total(&s.consumption, true), missing)
    }
    pub fn summary(&self, stats: &Stats) -> String {
        let (mut loot, mut cost, mut pending) = (0u128, 0u128, 0);
        for s in &stats.runs {
            let (l, c, m) = self.value(s);
            loot += l as u128;
            cost += c as u128;
            pending += m;
        }
        format!(
            "拾取估值 {loot}    消耗成本 {cost}    估算净收益 {}    缺价 {pending} 项",
            stats.mesos as i128 + loot as i128 - cost as i128
        )
    }
    pub fn refresh(stats: &Stats, member: &Path) -> Result<String> {
        let token = crate::identity::load(member)?;
        let ids = stats
            .loot
            .keys()
            .chain(stats.consumption.keys())
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let mut book = Book::load();
        for group in ids.chunks(100) {
            let q = group
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let data = crate::sync::request(
                "mxd.ruit.me",
                &format!("/api/v1/grind/prices?ids={q}"),
                Some(&token),
                &[],
                4 * 1024 * 1024,
            )?;
            let values: serde_json::Value = serde_json::from_slice(&data)?;
            let rows = values["prices"].as_object().ok_or("价格格式错误")?;
            for id in group {
                if let Some(v) = rows.get(&id.to_string()) {
                    book.items.insert(*id, serde_json::from_value(v.clone())?);
                }
            }
        }
        let dir = crate::home()?;
        fs::create_dir_all(&dir)?;
        let tmp = dir.join(format!(
            "prices-{}-{}.part",
            std::process::id(),
            crate::now()
        ));
        let mut f = fs::File::create_new(&tmp)?;
        serde_json::to_writer(&mut f, &book)?;
        f.sync_all()?;
        drop(f);
        fs::rename(tmp, dir.join("prices.json"))?;
        Ok(book.summary(stats))
    }
}
#[test]
fn cutoff_and_cost() {
    let mut b = Book::default();
    b.items.insert(
        4000000,
        Quote {
            typical: Some(130.),
            npc_sell: Some(100.),
            npc_shop: Some(50.),
        },
    );
    assert_eq!(b.price(4000000, false), Some(100.));
    assert_eq!(b.price(4000000, true), Some(130.));
    assert_eq!(b.price(2020027, true), Some(750.));
    assert_eq!(b.price(2070001, true), Some(0.));
}
