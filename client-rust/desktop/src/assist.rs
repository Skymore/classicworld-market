//! Read-only buff and recovery observations. Since 2026-11-12 the desktop
//! never sends a key for buffs or potions, including with legacy settings.
//! The previous decision rules only run in isolated regression tests.
use crate::bindings::Bindings;
#[cfg(test)]
use crate::{inventory::Bag, settings::Settings};
#[cfg(test)]
use std::collections::BTreeMap;
use std::collections::BTreeSet;
pub const POTIONS: &[(u32, [u32; 4], &str)] = include!(concat!(env!("OUT_DIR"), "/potions.rs"));
const SKILLS: &[(i32, &str, bool)] = include!(concat!(env!("OUT_DIR"), "/skills.rs"));
pub fn name(id: i32) -> String {
    if id < 0 {
        return POTIONS
            .iter()
            .find(|r| r.0 == id.unsigned_abs())
            .map(|r| r.2.to_owned())
            .unwrap_or_else(|| format!("物品 {}", id.unsigned_abs()));
    }
    SKILLS
        .iter()
        .find(|r| r.0 == id)
        .map(|r| r.1.to_owned())
        .unwrap_or_else(|| format!("技能 {id}"))
}
#[derive(Default)]
pub struct Assist {
    pub keys: Bindings,
    pub live: bool,
    pub last_frame: f64,
    pub combat: f64,
    #[cfg(test)]
    pub cast: BTreeSet<i32>,
    #[cfg(test)]
    pub due: BTreeMap<i32, f64>,
    pub max_loss: [u32; 2],
    pub history: [u32; 2],
    pub pin_last: Option<(u32, u32, f64)>,
    pub pin_refresh: f64,
    pub pin_imported: bool,
    pub pinned: BTreeSet<i32>,
    pub pin_totals: std::collections::BTreeMap<i32, f64>,
    rise: [f64; 2],
    #[cfg(test)]
    pressed: [f64; 2],
    #[cfg(test)]
    last: f64,
    #[cfg(test)]
    tried: BTreeMap<i32, (f64, f64)>,
}
impl Assist {
    pub fn vitals(&mut self, kind: usize, old: u32, new: u32, t: f64) {
        if old < new {
            self.rise[kind] = t
        }
        if old > new {
            self.max_loss[kind] = self.max_loss[kind].max(old - new);
            if kind == 0 {
                self.combat = t
            }
        }
    }
    pub fn danger(&self, max: u32) -> u32 {
        let worst = f64::from(self.max_loss[0].max(self.history[0]));
        let share = 0.4 * f64::from(max);
        let threshold = if worst > 0. {
            f64::from(max).min(worst.max((1.5 * worst).min(share)))
        } else {
            share
        };
        threshold.round_ties_even() as u32
    }
    pub fn new_map(&mut self) {
        self.max_loss = [0; 2];
        self.history = [0; 2];
        self.pin_last = None;
        self.pin_refresh = 0.;
        self.pinned.clear();
        self.pin_totals.clear();
        // Combat and active buffs survive an ordinary portal crossing.
    }
    #[cfg(test)]
    fn potion(&self, k: usize, v: [u32; 2], bags: &BTreeMap<u32, u64>) -> Option<(i32, u8)> {
        let [value, top] = v;
        if top == 0 {
            return None;
        }
        let max = f64::from(top);
        let value = f64::from(value);
        let unit = f64::from(self.max_loss[k].max(self.history[k]));
        let (danger, comfort) = if unit > 0. {
            (
                (unit * 2.).min(max),
                (unit * if k == 0 { 3. } else { 5. }).min(max),
            )
        } else {
            (max * 0.3, max * 0.5)
        };
        if value >= comfort {
            return None;
        }
        let keys = self.keys.current()?;
        let mut best = None;
        for &(id, row, _) in POTIONS {
            let gain = f64::from(row[k]) + f64::from(row[k + 2]) * max / 100.;
            if gain <= 0. || bags.get(&id).copied().unwrap_or(0) == 0 {
                continue;
            }
            let source = -(id as i32);
            let Some(&scan) = keys.skills.get(&source) else {
                continue;
            };
            let rank = if value + gain < danger {
                (2, -gain)
            } else {
                (u8::from(self.keys.potion[k] != id), gain)
            };
            if best.is_none_or(|(r, _, _)| rank < r) {
                best = Some((rank, source, scan))
            }
        }
        let ((_, gain), id, key) = best?;
        (value < danger || gain <= max - value).then_some((id, key))
    }
    #[cfg(test)]
    pub fn decide(
        &mut self,
        t: f64,
        r: &Settings,
        vitals: [Option<[u32; 2]>; 2],
        bag: Option<&Bag>,
        active: bool,
    ) -> Option<(i32, u8)> {
        if !self.live || t - self.last_frame > 2. || vitals[0]?[0] == 0 {
            return None;
        }
        let bindings = self.keys.current()?;
        if r.auto_potion {
            let bags = bag.map(Bag::totals);
            for (k, v) in vitals.into_iter().enumerate() {
                let since = t - self.pressed[k];
                if since < 1.2 || since < 5. && self.rise[k] < self.pressed[k] {
                    continue;
                }
                if let Some(p) = v.and_then(|v| self.potion(k, v, bags.as_ref()?)) {
                    self.pressed[k] = t;
                    return Some(p);
                }
            }
        }
        if !r.auto_buff || !active || t - self.combat > 10. || t - self.last < 1. {
            return None;
        }
        for id in &self.pinned {
            // A previously pinned consumable is never assumed expired
            // until we have observed this particular buff on the character.
            if *id > 0 && bindings.skills.contains_key(id) {
                self.due.entry(*id).or_insert(0.);
            }
        }
        let (&id, &at) = self
            .due
            .iter()
            .filter(|&(&id, &at)| {
                if t < at
                    || !bindings.skills.contains_key(&id)
                    || SKILLS.iter().any(|v| v.0 == id && v.2)
                {
                    return false;
                }
                if id > 0 && !self.cast.contains(&id) && !self.pinned.contains(&id) {
                    return false;
                }
                if id < 0
                    && bag
                        .is_none_or(|b| !b.totals().get(&id.unsigned_abs()).is_some_and(|v| *v > 0))
                {
                    return false;
                }
                !self.tried.get(&id).is_some_and(|&(then, ending)| {
                    if id < 0 {
                        ending == at || t - then < 3.
                    } else {
                        t - then < 1.5
                    }
                })
            })
            .min_by(|a, b| a.1.total_cmp(b.1))?;
        self.tried.insert(id, (t, at));
        self.last = t;
        Some((id, bindings.skills[&id]))
    }
}
#[test]
fn potion_priority_and_skill_cooldown() {
    let mut a = Assist::default();
    let mut d = vec![0xf5, 5, 0];
    d.resize(448, 0);
    for (scan, id) in [(2, 2000000u32), (3, 2000002), (4, 1001)] {
        let p = 3 + scan * 5;
        d[p] = if scan == 4 { 1 } else { 2 };
        d[p + 1..p + 5].copy_from_slice(&id.to_le_bytes())
    }
    d.extend([1, 1, 1, 0]);
    a.keys.server(&d);
    a.keys.edit(&[0, 0, 3, 0]);
    let bag = [(2000000, 1), (2000002, 1)].into();
    assert_eq!(a.potion(0, [5, 1000], &bag), Some((-2000002, 3)));
    assert_eq!(a.potion(0, [420, 1000], &bag), Some((-2000000, 2)));
    a.keys.potion[0] = 2000002;
    assert_eq!(a.potion(0, [420, 1000], &bag), Some((-2000002, 3)));
    assert_eq!(a.potion(0, [900, 1000], &bag), None);
    let cfg = Settings {
        auto_buff: true,
        ..Default::default()
    };
    a.last_frame = 100.;
    a.combat = 99.;
    a.cast.insert(1001);
    a.due.insert(1001, 99.);
    let v = [Some([1, 100]), None];
    assert!(a.decide(100., &cfg, v, None, true).is_none());
    a.live = true;
    assert!(a.decide(100., &cfg, v, None, false).is_none());
    assert_eq!(a.decide(100., &cfg, v, None, true), Some((1001, 4)));
    assert!(a.decide(101., &cfg, v, None, true).is_none());
}

#[test]
fn danger_uses_the_current_maps_largest_hit_with_share_and_cap() {
    let mut a = Assist::default();
    assert_eq!(a.danger(2000), 800);
    a.max_loss[0] = 480;
    assert_eq!(a.danger(2000), 720);
    a.history[0] = 700;
    assert_eq!(a.danger(2000), 800);
    a.history[0] = 900;
    assert_eq!(a.danger(2000), 900);
    assert_eq!(a.danger(700), 700);
    a.new_map();
    assert_eq!(a.danger(2000), 800);
}
