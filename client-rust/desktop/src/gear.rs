//! Validated equipment sections, shared by snapshots, refreshes and shop rows.
//! Slot < 0 means worn. Unknown sections do not invalidate ordinary bags.
use crate::business::{short, word};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};
pub const KEYS: [&str; 17] = [
    "str",
    "dex",
    "int",
    "luk",
    "hp",
    "mp",
    "speed",
    "jump",
    "",
    "magic_attack",
    "weapon_defense",
    "magic_defense",
    "accuracy",
    "avoid",
    "critical_rate",
    "critical_damage",
    "weapon_attack",
];
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Piece {
    pub id: u32,
    pub mask: u32,
    pub fields: [u16; 17],
    pub remaining_upgrades: Option<u8>,
    pub enhancements: Option<u8>,
}
impl Piece {
    pub fn parse(row: &[u8], id: u32) -> Option<Self> {
        if row.len() < 39 || row[0] != 1 || id / 1_000_000 != 1 || word(row, 1) != id || row[5] > 1
        {
            return None;
        }
        let p = 19 + 8 * row[5] as usize;
        let mask = word(row, p);
        let mut pos = p + 4;
        if row[p - 5..p - 1] != [255; 4]
            || row[p - 1] > 1
            || mask > 0x1ffff
            || pos + mask.count_ones() as usize * 2 + 8 > row.len()
        {
            return None;
        }
        let mut piece = Self {
            id,
            mask,
            ..Default::default()
        };
        for (bit, val) in piece.fields.iter_mut().enumerate() {
            if mask & (1 << bit) != 0 {
                *val = short(row, pos);
                pos += 2;
            }
        }
        let flags = word(row, pos);
        pos += 4;
        if flags & 0x40000 != 0 && flags & !0x140003 == 0 {
            let mut next = |bit| {
                if flags & bit != 0 {
                    pos += 1;
                    row[pos - 1]
                } else {
                    0
                }
            };
            let (left, plus) = (next(1u32), next(2u32));
            if row[pos] == 255 && left <= 15 && plus <= 15 {
                piece.remaining_upgrades = Some(left);
                piece.enhancements = Some(plus);
            }
        }
        Some(piece)
    }
    pub fn stats(&self) -> impl Iterator<Item = (usize, &'static str, u16)> + '_ {
        KEYS.iter()
            .enumerate()
            .filter(|(i, _)| self.mask & (1 << i) != 0)
            .map(|(i, k)| (i, *k, self.fields[i]))
    }
}
type Slots = BTreeMap<i16, (u32, Option<Piece>)>;
#[derive(Default, Clone)]
pub struct Gear(Option<Arc<Slots>>);
fn header(d: &[u8]) -> Option<(i16, u32, bool)> {
    d.get(29)?;
    let slot = short(d, 0) as i16;
    let item = word(d, 3);
    let cash = d[7];
    if slot == 0 || slot.unsigned_abs() > 1000 || d[2] != 1 || item / 1000000 != 1 || cash > 1 {
        return None;
    }
    let p = 16 + 8 * cash as usize;
    (d[p..p + 4] == [255; 4] && d[p + 4] <= 1).then_some((slot, item, cash != 0))
}
fn worn(slot: i16, item: u32) -> bool {
    let kind = item / 10000;
    match slot {
        1..=4 => kind == 99 + slot as u32,
        5 => matches!(kind, 104 | 105),
        6..=8 => kind == 100 + slot as u32,
        9 => kind == 110,
        10 => kind == 109,
        11 => (130..170).contains(&kind),
        12..=1000 => (111..=119).contains(&kind),
        _ => false,
    }
}
impl Gear {
    pub fn snapshot(d: &[u8], cap: u16) -> Option<Self> {
        let mut rows = vec![];
        let mut p = 0;
        while p + 30 < d.len() {
            if let Some((slot, id, cash)) = header(&d[p..]) {
                if slot < 0 || rows.len() >= 3000 {
                    return None;
                }
                rows.push((p, slot, id, cash));
                p += 100;
            } else {
                p += 1
            }
        }
        let mut entries = Slots::new();
        if rows.is_empty() {
            return (d.len() <= 16 && d.iter().all(|b| *b == 0))
                .then(|| Self(Some(Arc::new(entries))));
        }
        if rows[0].0 != 0 || !(100..=400).contains(&(d.len() - rows.last()?.0)) {
            return None;
        }
        let mut sections = Vec::new();
        let mut start = 0;
        for i in 1..=rows.len() {
            if i == rows.len() || rows[i].1 <= rows[i - 1].1 || rows[i].3 != rows[i - 1].3 {
                if !rows[start].3 {
                    sections.push(start..i)
                }
                start = i;
            }
        }
        let on = sections
            .first()
            .is_some_and(|r| r.clone().all(|i| worn(rows[i].1, rows[i].2)));
        if sections.len() > 1 + usize::from(on) {
            return None;
        }
        for (j, range) in sections.into_iter().enumerate() {
            for i in range {
                let (p, slot, id, _) = rows[i];
                let end = rows.get(i + 1).map_or(d.len(), |v| v.0);
                let key = if on && j == 0 {
                    -slot
                } else if slot as u16 <= cap {
                    slot
                } else {
                    return None;
                };
                entries.insert(key, (id, Piece::parse(&d[p + 2..end], id)));
            }
        }
        Some(Self(Some(Arc::new(entries))))
    }
    // Same equivalence as grind_tracker.equipment_pieces + group_key:
    // count both worn and bag slots, excluding defence and the upgrade count.
    // The unknown field contributes its presence, not its undecoded value.
    pub fn gains(&self, after: &Self) -> Vec<(u32, Option<Piece>)> {
        let (Some(before), Some(after)) = (&self.0, &after.0) else {
            return Vec::new();
        };
        if Arc::ptr_eq(before, after) {
            return Vec::new();
        }
        let key = |(id, piece): &(u32, Option<Piece>)| {
            let mut v = piece.unwrap_or_default();
            v.id = *id;
            v.mask &= !((1 << 10) | (1 << 11));
            v.fields[8] = 0;
            v.fields[10] = 0;
            v.fields[11] = 0;
            v.enhancements = None;
            v
        };
        let mut prior = BTreeMap::new();
        for row in before.values() {
            *prior.entry(key(row)).or_insert(0usize) += 1;
        }
        after
            .values()
            .filter_map(|row| match prior.get_mut(&key(row)) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    None
                }
                _ => Some(*row),
            })
            .collect()
    }
    pub fn same_bag(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a.range(1..).eq(b.range(1..)),
            (None, None) => true,
            _ => false,
        }
    }
    pub fn view(&self) -> Option<Vec<serde_json::Value>> {
        use serde_json::json;
        Some(self.0.as_ref()?.iter().filter(|(slot,_)|**slot>0).map(|(slot,(id,p))|{
          let stats=p.as_ref().map(crate::details::stats).unwrap_or_default();
          json!({"slot":slot,"item_id":id,"decoded":p.is_some(),"unknown_fields":p.map_or(0,|p|(p.mask>>8)&1),"stats":stats,"remaining_upgrades":p.and_then(|p|p.remaining_upgrades),"enhancements":p.and_then(|p|p.enhancements)})
        }).collect())
    }
    pub fn counts(&self) -> Option<(usize, usize, usize)> {
        let s = self.0.as_ref()?;
        let worn = s.keys().filter(|x| **x < 0).count();
        Some((
            s.len() - worn,
            worn,
            s.values().filter(|x| x.1.is_some()).count(),
        ))
    }
    pub fn add(&mut self, d: &[u8]) -> Option<Piece> {
        let Some((slot, id, false)) = header(d) else {
            self.0 = None;
            return None;
        };
        let piece = Piece::parse(&d[2..], id);
        if let Some(s) = &mut self.0 {
            Arc::make_mut(s).insert(slot, (id, piece));
        }
        piece
    }
    pub fn remove(&mut self, slot: i16) {
        if let Some(s) = &mut self.0 {
            if Arc::make_mut(s).remove(&slot).is_none() {
                self.0 = None
            }
        }
    }
    pub fn swap(&mut self, from: i16, to: i16) {
        if let Some(s) = &mut self.0 {
            let rows = Arc::make_mut(s);
            let Some(item) = rows.remove(&from) else {
                self.0 = None;
                return;
            };
            if let Some(old) = rows.insert(to, item) {
                rows.insert(from, old);
            }
        }
    }
    pub fn refresh(&mut self, d: &[u8], count: usize, cap: u16) -> Option<()> {
        let end = d.len().checked_sub(6)?;
        let a = short(d, end + 2) as i16;
        let b = short(d, end + 4) as i16;
        if !valid(a, cap) || !valid(b, cap) || a == b || header(d.get(11..end)?)?.0 != a {
            return None;
        }
        if count == 3 {
            let mut hits = (41..end.saturating_sub(30)).filter(|&p| {
                d[p..p + 2] == [5, 1] && header(&d[p + 2..end]).is_some_and(|v| v.0 == b)
            });
            let next = hits.next()?;
            if hits.next().is_some() {
                return None;
            }
            self.add(&d[11..next]);
            self.add(&d[next + 2..end]);
        } else {
            self.add(&d[11..end]);
        }
        self.swap(a, b);
        Some(())
    }
}
pub fn valid(slot: i16, max: u16) -> bool {
    slot != 0 && slot.unsigned_abs() <= 1000 && slot <= max as i16
}
#[test]
fn gear_swaps_and_invalid_slots() {
    let mut row = vec![0; 134];
    row[0] = 1;
    row[2] = 1;
    row[3..7].copy_from_slice(&1300000u32.to_le_bytes());
    row[16..20].fill(255);
    row[21..25].copy_from_slice(&65536u32.to_le_bytes());
    row[25] = 50;
    row[27..31].copy_from_slice(&0x40001u32.to_le_bytes());
    row[31] = 7;
    row[32] = 255;
    let mut bag = Gear::snapshot(&row, 20).unwrap();
    assert_eq!(bag.counts(), Some((1, 0, 1)));
    let piece = bag.add(&row).unwrap();
    assert_eq!(piece.fields[16], 50);
    assert_eq!(piece.remaining_upgrades, Some(7));
    let before = bag.clone();
    bag.swap(1, -11);
    assert!(before.gains(&bag).is_empty());
    let empty = Gear::snapshot(&[], 20).unwrap();
    assert_eq!(empty.gains(&bag), vec![(1300000, Some(piece))]);
    assert!(Gear::default().gains(&bag).is_empty());
    assert_eq!(bag.counts(), Some((0, 1, 1)));
    bag.swap(-11, 2);
    bag.remove(2);
    assert_eq!(bag.counts(), Some((0, 0, 0)));
    bag.swap(-11, 2);
    assert!(bag.counts().is_none());
    assert!(!valid(i16::MIN, 96))
}
