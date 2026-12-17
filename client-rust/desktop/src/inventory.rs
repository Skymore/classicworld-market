//! Complete ordinary bag snapshots and atomic updates. Never infer consumption
//! solely from a client request.
use crate::business::{short, word};
use std::collections::BTreeMap;
type Slots = BTreeMap<(u8, u16), (u32, u16)>;
#[derive(Default, Clone)]
pub struct Bag {
    cap: [u16; 6],
    slots: Slots,
    pub gear: crate::gear::Gear,
    pub specials: u64,
    pub cash_moves: u64,
}
fn len(id: u32) -> usize {
    if matches!(id / 10000, 207 | 233) {
        51
    } else {
        43
    }
}
fn stack(d: &[u8], p: usize, c: u8, max: u16) -> Option<(usize, u16, u32, u16)> {
    let r = d.get(p..p + 43)?;
    let s = short(r, 0);
    let id = word(r, 3);
    let n = short(r, 21);
    if !(1..=max).contains(&s)
        || r[2] != 2
        || id / 1_000_000 != u32::from(c)
        || r[7] != 0
        || r[16..20] != [255; 4]
        || r[20] > 1
        || n == 0 && len(id) == 43
    {
        return None;
    }
    (p + len(id) <= d.len()).then_some((p + len(id), s, id, n))
}
impl Bag {
    fn header(d: &[u8], shift: usize) -> Option<(usize, &[u8])> {
        let mut p = shift + 267;
        if *d.get(p)? == 1 {
            let n = short(d, p + 1) as usize;
            if (1..=32).contains(&n) && p + 3 + n < d.len() {
                p += 2 + n;
            }
        }
        Some((p + 96, d.get(p + 69..p + 96)?))
    }
    #[cfg(test)]
    pub(crate) fn fixture(rows: &[(u16, u32, u16)]) -> Self {
        Self {
            cap: [48; 6],
            slots: rows
                .iter()
                .map(|&(slot, id, n)| (((id / 1_000_000) as u8, slot), (id, n)))
                .collect(),
            gear: crate::gear::Gear::snapshot(&[], 48).unwrap(),
            ..Self::default()
        }
    }
    pub fn balance(d: &[u8], shift: usize) -> Option<u64> {
        let n = u64::from_le_bytes(Self::header(d, shift)?.1[..8].try_into().ok()?);
        (n <= 1_000_000_000_000).then_some(n)
    }
    pub fn snapshot(d: &[u8], shift: usize) -> Option<Self> {
        let (begin, h) = Self::header(d, shift)?;
        let cap: [u16; 6] = std::array::from_fn(|i| short(h, 12 + i * 2));
        if cap.iter().any(|n| !(1..=1000).contains(n))
            || h[24..] != [0; 3]
            || u64::from_le_bytes(h[..8].try_into().ok()?) > 1_000_000_000_000
        {
            return None;
        }

        let mut found = None;
        for start in 370..d.len().saturating_sub(43).min(200000) {
            if d[start + 2] != 2
                || d[start - 16..start] != [0; 16]
                || stack(d, start, 2, cap[1]).is_none()
            {
                continue;
            }
            if [43, 51].iter().any(|&size| {
                let at = start - size;
                let id = word(d, at + 3);
                (1..=cap[1]).contains(&short(d, at)) && id / 1_000_000 == 2 && len(id) == size
            }) {
                continue;
            }
            if let Some(mut bag) = Self::bags(d, start, cap) {
                bag.gear = d
                    .get(begin..start - 2)
                    .and_then(|rows| crate::gear::Gear::snapshot(rows, cap[0]))
                    .unwrap_or_default();
                if found.is_some() {
                    return None;
                }
                found = Some(bag)
            }
        }
        found
    }
    fn bags(d: &[u8], mut p: usize, cap: [u16; 6]) -> Option<Self> {
        let mut slots = Slots::new();
        for cat in 2..=4u8 {
            let mut last = 0;
            loop {
                d.get(p + 1)?;
                if short(d, p) == 0 {
                    p += 2;
                    break;
                }
                let (next, s, id, n) = stack(d, p, cat, cap[cat as usize - 1])?;
                if s <= last {
                    return None;
                }
                last = s;
                slots.insert((cat, s), (id, n));
                p = next;
            }
        }
        d.get(p + 6)?;
        let slot = short(d, p);
        if slot != 0
            && !(slot <= cap[4] && matches!(d[p + 2], 2 | 3) && word(d, p + 3) / 1_000_000 == 5)
        {
            return None;
        }
        Some(Self {
            cap,
            slots,
            ..Default::default()
        })
    }
    // A purchase revision tracks visible positions. Equipment worn on
    // the character, capacity flags and cash counters are not bag slots.
    pub fn same_positions(&self, other: &Self) -> bool {
        self.slots == other.slots && self.gear.same_bag(&other.gear)
    }
    pub fn totals(&self) -> BTreeMap<u32, u64> {
        let mut rows = BTreeMap::new();
        for &(id, n) in self.slots.values() {
            *rows.entry(id).or_default() += u64::from(n);
        }
        rows
    }
    // Net all stack writes before assigning a gain or loss. A slot swap or
    // stack split must not look like a pickup followed by consumption.
    pub fn changes(&self, other: &Self) -> BTreeMap<u32, i64> {
        let mut changes = BTreeMap::new();
        for (slot, &(id, n)) in &self.slots {
            if other.slots.get(slot) != Some(&(id, n)) {
                *changes.entry(id).or_insert(0i64) -= i64::from(n);
            }
        }
        for (slot, &(id, n)) in &other.slots {
            if self.slots.get(slot) != Some(&(id, n)) {
                *changes.entry(id).or_insert(0i64) += i64::from(n);
            }
        }
        changes.retain(|_, v| *v != 0);
        changes
    }
    pub fn slot_losses(&self, other: &Self, id: u32) -> Vec<(u16, u16)> {
        self.slots
            .iter()
            .filter(|&(&(c, _), &(item, _))| c == 2 && item == id)
            .filter_map(|(&(_, slot), &(_, n))| {
                let lost = n.saturating_sub(other.uses(slot, id));
                (lost > 0).then_some((slot, lost))
            })
            .collect()
    }
    pub fn uses(&self, slot: u16, item: u32) -> u16 {
        self.slots
            .get(&(2, slot))
            .filter(|x| x.0 == item)
            .map_or(0, |x| x.1)
    }
    pub fn grow(&mut self, c: u8, n: u8) {
        if (1..=5).contains(&c) && n <= 96 {
            let v = &mut self.cap[usize::from(c - 1)];
            *v = (*v).max(n.into())
        }
    }
    pub fn update(&mut self, data: &[u8]) -> Option<()> {
        let d = data.get(
            ..data
                .len()
                .checked_sub(usize::from(data.get(3) == Some(&1)))?,
        )?;
        self.specials = 0;
        self.cash_moves = 0;
        if d.len() < 9 || d[8] != 0 || d[2] > 1 || d[3] > 1 {
            return None;
        }
        let count = word(d, 4) as usize;
        if count > 1000 {
            return None;
        }
        if count > 1 && d.get(9..11) == Some(&[0, 1]) && data[3] == 0 {
            // A batch can end in ordinary stack updates. Require exact
            // equipment lengths, distinct slots and a complete suffix.
            let mut trial = self.clone();
            let mut seen = std::collections::BTreeSet::new();
            let mut at = 9;
            while seen.len() < count && d.get(at..at + 2) == Some(&[0, 1]) {
                let (slot, size, _) =
                    cw_transport::protocol::equipment_prefix(&d[at..], self.cap[0])?;
                if !seen.insert(slot) {
                    return None;
                }
                trial.gear.add(&d[at + 2..at + size])?;
                at += size;
            }
            if seen.len() < count && !matches!(d.get(at + 1), Some(2..=4)) {
                return None;
            }
            trial.records(d, at, seen.len(), count, 0, &mut 512)?;
            *self = trial;
            return Some(());
        }
        if d.len() >= 69
            && data[2..4] == [1, 1]
            && d[9..11] == [5, 1]
            && matches!(count, 2 | 3)
            && d[d.len() - 6..d.len() - 4] == [2, 1]
        {
            return self.gear.refresh(d, count, self.cap[0]);
        }
        self.records(d, 9, 0, count, 0, &mut 512)
    }
    fn records(
        &mut self,
        d: &[u8],
        mut p: usize,
        first: usize,
        count: usize,
        depth: u8,
        budget: &mut usize,
    ) -> Option<()> {
        for i in first..count {
            let op = d.get(p..p + 4)?;
            let (mode, c, s) = (op[0], op[1], short(op, 2));
            if !(1..=6).contains(&c) {
                return None;
            }
            let max = self.cap[c as usize - 1];
            p += 4;
            if c == 1 {
                let slot = s as i16;
                if !crate::gear::valid(slot, max) {
                    return None;
                }
                match mode {
                    0 if i + 1 == count => {
                        let row = d.get(p..p + 6)?;
                        if row[0] != 1 || word(row, 1) / 1000000 != 1 || row[5] != 0 {
                            return None;
                        }
                        self.gear.add(&d[p - 2..]);
                        p = d.len();
                    }
                    2 => {
                        let dest = short(d.get(p..p + 2)?, 0) as i16;
                        if !crate::gear::valid(dest, max) {
                            return None;
                        }
                        self.gear.swap(slot, dest);
                        p += 2;
                    }
                    3 => self.gear.remove(slot),
                    _ => return None,
                }
                continue;
            }
            if c >= 5 {
                self.specials += 1;
                let worn = c == 6 && mode == 2 && (-1000..0).contains(&(s as i16));
                if !worn && !(1..=max).contains(&s) {
                    return None;
                }
                match mode {
                    1 => p += 2,
                    2 => {
                        let to = short(d.get(p..p + 2)?, 0) as i16;
                        if !crate::gear::valid(to, max) || (worn || c == 5) && to < 0 {
                            return None;
                        }
                        self.cash_moves += 1;
                        p += 2
                    }
                    3 => {}
                    0 if d
                        .get(p..p + 6)
                        .is_some_and(|v| v[0] == 3 && word(v, 1) / 1000000 == 5 && v[5] == 1) =>
                    {
                        d.get(p..p + 75)?;
                        p += 75
                    }
                    0 if i + 1 < count && depth < 4 => {
                        // Validate a unique complete suffix. Fail closed on excessive
                        // search or ambiguity, never commit a speculative prefix.
                        let mut found = None;
                        for at in p + 6..d.len().saturating_sub(3) {
                            if !(1..=6).contains(&d[at + 1]) || d[at] > 5 {
                                continue;
                            }
                            if *budget == 0 {
                                return None;
                            }
                            *budget -= 1;
                            let mut trial = self.clone();
                            if trial
                                .records(d, at, i + 1, count, depth + 1, budget)
                                .is_some()
                            {
                                if found.is_some() {
                                    return None;
                                }
                                found = Some(trial)
                            }
                            if *budget == 0 {
                                return None;
                            }
                        }
                        *self = found?;
                        return Some(());
                    }
                    _ if i + 1 == count => p = d.len(),
                    _ => return None,
                }
                continue;
            }
            if !(1..=max).contains(&s) {
                return None;
            }
            let key = (c, s);
            match mode {
                0 => {
                    let (next, _, id, n) = stack(d, p - 2, c, max)?;
                    self.slots.insert(key, (id, n));
                    p = next
                }
                1 | 2 => {
                    d.get(p + 1)?;
                    let n = short(d, p);
                    p += 2;
                    let old = self.slots.remove(&key)?;
                    if mode == 1 {
                        if n == 0 && len(old.0) == 43 {
                            return None;
                        }
                        self.slots.insert(key, (old.0, n));
                    } else {
                        if !(1..=max).contains(&n) {
                            return None;
                        }
                        if let Some(other) = self.slots.insert((c, n), old) {
                            self.slots.insert(key, other);
                        }
                    }
                }
                3 => {
                    self.slots.remove(&key)?;
                }
                _ => return None,
            }
        }
        (p == d.len()).then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bag() -> Bag {
        Bag {
            cap: [48; 6],
            slots: [((2, 1), (2000000, 8))].into(),
            ..Default::default()
        }
    }
    #[test]
    fn mixed_gear_and_stack_batch_requires_exact_boundaries() {
        let mut b = bag();
        let mut d = vec![0x72, 0, 1, 0, 3, 0, 0, 0, 0];
        for (slot, mask, flag) in [(1, 15u32, 1), (2, 1, 2)] {
            let mut row = vec![0u8; 132 + 2 * mask.count_ones() as usize];
            row[1..5].copy_from_slice(&[1, slot, 0, 1]);
            row[5..9].copy_from_slice(&1002000u32.to_le_bytes());
            row[18..22].fill(255);
            row[23..27].copy_from_slice(&mask.to_le_bytes());
            let p = row.len() - 105;
            row[p..p + 6].copy_from_slice(&[flag, 0, 4, 0, 5, 255]);
            d.extend(row);
        }
        d.extend([1, 2, 1, 0, 6, 0]);
        b.gear = crate::gear::Gear::snapshot(&[], 48).unwrap();
        let before = b.gear.clone();
        assert!(b.update(&d[..d.len() - 1]).is_none());
        assert_eq!(b.uses(1, 2000000), 8);
        assert!(before.gains(&b.gear).is_empty());
        b.update(&d).unwrap();
        let gains = before.gains(&b.gear);
        assert_eq!(gains.len(), 2);
        assert_eq!(gains[1].1.unwrap().enhancements, Some(5));
        assert_eq!(b.uses(1, 2000000), 6);
        d[9 + 140 + 2] = 1;
        assert!(b.update(&d).is_none());
    }
    #[test]
    fn negative_cash_slots_and_unique_boundaries() {
        let mut b = bag();
        let mut d = vec![0x72, 0, 1, 1, 1, 0, 0, 0, 0, 2, 6, 151, 255, 2, 0, 9];
        b.update(&d).unwrap();
        assert_eq!(b.cash_moves, 1);
        d[13] = 50;
        assert!(b.update(&d).is_none());
        let mut d = vec![0x72, 0, 1, 0, 2, 0, 0, 0, 0, 0, 5, 1, 0];
        d.extend([99; 11]);
        d.extend([1, 2, 1, 0, 7, 0]);
        b.update(&d).unwrap();
        assert_eq!(b.uses(1, 2000000), 7);
        d.splice(19..19, [0, 5, 2, 0]);
        assert!(b.update(&d).is_none());
        assert_eq!(b.uses(1, 2000000), 7);
    }
}
