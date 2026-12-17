//! Mirrors the bounded layouts in grind_combat. Names and persistent party IDs
//! are never serialized into summaries or sent in a combat upload.
use crate::business::{short, word};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, Default, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Meter {
    #[serde(skip)]
    pub source: Option<(u32, u32)>,
    // A decoded zero-target attack is known zero. Without any decoded
    // attack the original UI reports no damage reading.
    pub measured: bool,
    pub party_measured: bool,
    pub damage: u64,
    pub hits: u64,
    pub attacks: u64,
    pub misses: u64,
    pub partial: u64,
    pub casts: u64,
    pub party_damage: u64,
    pub party_hits: u64,
    pub party_kills: u64,
    pub hp_lost: u64,
    pub deaths: u64,
}
impl Meter {
    pub fn merge(&mut self, v: Self) {
        self.measured |= v.measured;
        self.party_measured |= v.party_measured;
        macro_rules! sum{($($k:ident),*)=>{$(self.$k=self.$k.saturating_add(v.$k);)*}}
        sum!(
            damage,
            hits,
            attacks,
            misses,
            partial,
            casts,
            party_damage,
            party_hits,
            party_kills,
            hp_lost,
            deaths
        );
    }
}
#[derive(Default)]
pub struct Battle {
    pub samples: HashMap<u32, (usize, u32)>,
    party: HashMap<u32, i32>,
    pub names: HashMap<u32, String>,
    pub mobs: HashMap<u32, u32>,
    pub credit: HashMap<u32, (f64, u32)>,
}
impl Battle {
    pub fn reset_map(&mut self) {
        self.samples.clear();
        self.mobs.clear();
        self.credit.clear()
    }
    pub fn update(&mut self, d: &[u8], actor: Option<u32>) {
        if d.len() == 16 && d[2..4] == [0x2a, 1] && word(d, 8) == 3 {
            if let Some(ch) = self.party.get_mut(&word(d, 4)) {
                *ch = word(d, 12) as i32;
                return;
            }
        }
        if matches!(d.get(2), Some(3 | 0x22)) {
            return;
        }
        if !matches!(d.get(2), Some(13 | 16 | 19)) {
            // As in Tracker.party_update, a partial/unknown membership
            // event invalidates attribution until a fresh PartyInfo.
            self.party.clear();
            self.names.clear();
            return;
        }
        let mut names = HashMap::new();
        self.party = actor
            .and_then(|id| party(d, id, &mut names))
            .unwrap_or_default();
        names.retain(|key, _| self.party.contains_key(key));
        self.names = names;
    }
    pub fn member(&self, actor: Option<u32>, id: u32) -> bool {
        actor.is_some_and(|a| {
            a != id
                && self
                    .party
                    .get(&id)
                    .is_some_and(|c| self.party.get(&a) == Some(c))
        })
    }
    pub fn record(&mut self, hits: &Targets, active: Option<usize>, own: bool) {
        if !hits.complete {
            self.samples.clear();
            return;
        }
        for &(id, damage) in &hits.entries[..hits.n] {
            if !own {
                self.samples.remove(&id);
            } else if let Some((_, n)) = self
                .samples
                .get_mut(&id)
                .filter(|(k, _)| Some(*k) == active && damage)
            {
                *n = n.saturating_add(1)
            }
        }
    }
    pub fn spawn(&mut self, d: &[u8], active: Option<usize>) {
        let id = word(d, 8);
        if (1..100_000_000).contains(&id) {
            if self.mobs.len() >= 4000 {
                self.samples.clear();
                self.mobs.clear()
            }
            let oid = word(d, 3);
            if self.mobs.insert(oid, id).is_none() && short(d, 0) == 0x3c9 {
                if let Some(n) = active {
                    self.samples.insert(oid, (n, 0));
                }
            }
        }
    }
}
fn party(d: &[u8], me: u32, names: &mut HashMap<u32, String>) -> Option<HashMap<u32, i32>> {
    d.get(10)?;
    let start = match d[2] {
        13 if d[3] == 1 => 9,
        19 => 10 + short(d, 3) as usize,
        16 if word(d, 3) == me => return Some(HashMap::new()),
        16 => 16 + short(d, 9) as usize,
        _ => return None,
    };
    if !(160..=16384).contains(&d.len()) || !d.ends_with(&[1, 0]) {
        return None;
    }
    let printable =
        |b: &[u8]| std::str::from_utf8(b).is_ok_and(|s| !s.chars().any(char::is_control));
    let mut ends = (start.max(d.len() - 104)..d.len() - 3).filter(|&i| {
        let n = short(d, i) as usize;
        (1..=100).contains(&n) && i + n + 4 == d.len() && printable(&d[i + 2..i + 2 + n])
    });
    let end = ends.next()?.checked_sub(152)?;
    if ends.next().is_some() {
        return None;
    }
    let mut rows = HashMap::new();
    let mut prev = None;
    for i in start..end.saturating_sub(26) {
        let id = word(d, i);
        let n = short(d, i + 4) as usize;
        let p = i + 6 + n;
        if !(1..1 << 31).contains(&id)
            || !(1..=13).contains(&n)
            || p + 21 > end
            || !printable(&d[i + 6..p])
        {
            continue;
        }
        let job = u64::from_le_bytes(d[p..p + 8].try_into().ok()?);
        let ch = word(d, p + 12) as i32;
        if (job == 0
            || ((1..=5).contains(&(job / 100)) && matches!(job%100,0|10..=12|20..=22|30..=32)))
            && (1..=200).contains(&word(d, p + 8))
            && (-2..=100).contains(&ch)
            && d[p + 16..p + 21] == [0; 5]
        {
            if prev.map_or(i != start, |a| i - a < 100)
                || rows.len() >= 6
                || rows.insert(id, ch).is_some()
            {
                return None;
            }
            names.insert(id, std::str::from_utf8(&d[i + 6..p]).ok()?.into());
            prev = Some(i);
        }
    }
    rows.contains_key(&me).then_some(rows)
}
#[derive(Default)]
pub struct Targets {
    entries: [(u32, bool); 15],
    n: usize,
    complete: bool,
}
pub fn action(index: u16, d: &[u8], targets: &mut Targets) -> Option<(u32, Meter)> {
    let p = match index {
        26..=28 => 4,
        119 => 2,
        _ => return None,
    };
    d.get(p + 3)?;
    let skill = word(d, p);
    if !(1000..=99_999_999).contains(&skill) && (skill != 0 || index == 119) {
        return None;
    }
    let m = match index {
        119 => Meter {
            casts: 1,
            ..Default::default()
        },
        26 | 27 => attack(d, true, targets).unwrap_or(Meter {
            attacks: 1,
            partial: 1,
            ..Default::default()
        }),
        _ => Meter {
            attacks: 1,
            partial: 1,
            ..Default::default()
        },
    };
    Some((skill, m))
}
pub fn attack(d: &[u8], own: bool, targets: &mut Targets) -> Option<Meter> {
    targets.n = 0;
    targets.complete = false;
    let (mut p, n, tail) = if own {
        d.get(85)?;
        let len = short(d, 84) as usize;
        let name = d.get(86..86 + len)?;
        if !matches!(
            name,
            b"User Melee" | b"User Melee Skill System" | b"User Shoot"
        ) {
            return None;
        }
        let p = 115 + len;
        d.get(p - 1)?;
        if u32::from(d[3]) != word(d, p - 12) {
            return None;
        }
        (p, d[3] as u32, if word(d, 4) != 0 { 13 } else { 5 })
    } else {
        d.get(62)?;
        if !matches!(short(d, 0), 0x2a8..=0x2aa) {
            return None;
        }
        (63, word(d, 51), 0)
    };
    if n > 15 {
        return None;
    }
    let mut m = Meter {
        attacks: u64::from(own),
        measured: own,
        party_measured: !own,
        ..Default::default()
    };
    for _ in 0..n {
        let start = p + if own { 11 } else { 8 };
        d.get(start - 1)?;
        let count = short(d, p + if own { 8 } else { 4 }) as usize;
        if word(d, p) == 0 || !(1..=30).contains(&count) {
            return None;
        }
        let mut dealt = false;
        for i in 0..count {
            let a = start + 10 * i;
            let v = u64::from_le_bytes(d.get(a..a + 8)?.try_into().ok()?);
            if v > 1_000_000_000_000 {
                return None;
            }
            dealt |= v > 0;
            if own {
                m.hits += 1;
                m.damage += v;
                m.misses += u64::from(v == 0)
            } else {
                m.party_hits += 1;
                m.party_damage += v
            }
        }
        let oid = word(d, p);
        if let Some((_, hit)) = targets.entries[..targets.n].iter_mut().find(|v| v.0 == oid) {
            *hit |= dealt
        } else {
            targets.entries[targets.n] = (oid, dealt);
            targets.n += 1;
        }
        p += if own { 100 } else { 14 };
        p += count * 10;
    }
    targets.complete = p + tail == d.len();
    targets.complete.then_some(m)
}
pub fn combine(dst: &mut BTreeMap<u32, u64>, src: &BTreeMap<u32, u64>) {
    for (id, n) in src {
        *dst.entry(*id).or_default() += n;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_attacks() {
        let mut d = vec![0; 125 + 120 + 5];
        d[3] = 1;
        d[84] = 10;
        d[86..96].copy_from_slice(b"User Melee");
        d[113] = 1;
        d[125] = 5;
        d[133] = 2;
        d[136] = 8;
        let mut seen = Targets::default();
        let m = action(26, &d, &mut seen).unwrap().1;
        let mut b = Battle::default();
        b.samples.insert(5, (1, 0));
        b.record(&seen, Some(1), true);
        assert_eq!(b.samples[&5].1, 1);
        d[136] = 0;
        attack(&d, true, &mut seen).unwrap();
        b.record(&seen, Some(1), true);
        assert_eq!(b.samples[&5].1, 1);
        b.record(&seen, Some(1), false);
        assert!(b.samples.is_empty());
        assert_eq!((m.damage, m.hits, m.misses), (8, 2, 1));
        for i in 0..d.len() {
            assert!(attack(&d[..i], true, &mut seen).is_none())
        }
        assert_eq!(action(28, &d, &mut seen).unwrap().1.partial, 1);
        let mut r = vec![0; 87];
        r[..2].copy_from_slice(&0x2a8u16.to_le_bytes());
        r[51] = 1;
        r[63] = 1;
        r[67] = 1;
        r[71] = 42;
        assert_eq!(attack(&r, false, &mut seen).unwrap().party_damage, 42);
        r.push(0);
        assert!(attack(&r, false, &mut seen).is_none());
    }
    #[test]
    fn membership_requires_complete_self_and_channel() {
        let mut d = vec![0; 9 + 200 + 152 + 5];
        d[2] = 13;
        d[3] = 1;
        for (i, id) in [(9, 11), (109, 12)] {
            d[i] = id;
            d[i + 4] = 1;
            d[i + 6] = b'X';
            d[i + 15] = 50;
            d[i + 19] = 4
        }
        d[361..].copy_from_slice(&[1, 0, b'a', 1, 0]);
        let mut b = Battle::default();
        b.update(&d, Some(11));
        assert!(b.member(Some(11), 12));
        assert_eq!(b.names[&12], "X");
        d[128] = 6;
        b.update(&d, Some(11));
        assert!(!b.member(Some(11), 12));
        b.update(&d[..200], Some(11));
        assert!(b.party.is_empty())
    }
}
