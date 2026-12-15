//! Complete ordinary bag snapshots and atomic updates. Never infer consumption
//! solely from a client request.
use crate::business::{short, word};
use std::collections::BTreeMap;
type Slots = BTreeMap<(u8, u16), (u32, u16)>;
#[derive(Default, Clone)]
pub struct Bag {
    cap: [u16; 6],
    slots: Slots,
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
    fn header(d: &[u8], shift: usize) -> Option<&[u8]> {
        let mut p = shift + 267;
        if *d.get(p)? == 1 {
            let n = short(d, p + 1) as usize;
            if (1..=32).contains(&n) && p + 3 + n < d.len() {
                p += 2 + n;
            }
        }
        d.get(p + 69..p + 96)
    }
    pub fn balance(d: &[u8], shift: usize) -> Option<u64> {
        let n = u64::from_le_bytes(Self::header(d, shift)?[..8].try_into().ok()?);
        (n <= 1_000_000_000_000).then_some(n)
    }
    pub fn snapshot(d: &[u8], shift: usize) -> Option<Self> {
        let h = Self::header(d, shift)?;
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
            if let Some(bag) = Self::bags(d, start, cap) {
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
        Some(Self { cap, slots })
    }
    pub fn losses(&self, other: &Self) -> BTreeMap<u32, u64> {
        let mut loss = BTreeMap::new();
        for (&(category, _), &(item, n)) in &self.slots {
            if category == 2 && !matches!(item / 10000, 207 | 233) {
                *loss.entry(item).or_insert(0u64) += u64::from(n)
            }
        }
        for &(item, n) in other.slots.values() {
            if let Some(v) = loss.get_mut(&item) {
                *v = v.saturating_sub(n.into())
            }
        }
        loss.retain(|_, v| *v > 0);
        loss
    }
    pub fn slot_losses(&self, other: &Self, id: u32) -> Vec<(u16, u16)> {
        self.slots
            .iter()
            .filter(|&(&(c, _), &(item, _))| c == 2 && item == id)
            .map(|(&(_, slot), &(_, n))| (slot, n.saturating_sub(other.uses(slot, id))))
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
        if d.len() < 9 || d[8] != 0 {
            return None;
        }
        let count = word(d, 4) as usize;
        if count > 1000 {
            return None;
        }
        if count > 1 && d.get(9..11) == Some(&[0, 1]) && data[3] == 0 {
            cw_transport::protocol::equipment(&d[9..], count, self.cap[0])?;
            return Some(());
        }
        if d.len() >= 69
            && data[2..4] == [1, 1]
            && d[9..11] == [5, 1]
            && matches!(count, 2 | 3)
            && d[d.len() - 6..d.len() - 4] == [2, 1]
        {
            return Some(());
        }
        let mut p = 9;
        for i in 0..count {
            let op = d.get(p..p + 4)?;
            let (mode, c, s) = (op[0], op[1], short(op, 2));
            if !(1..=6).contains(&c) {
                return None;
            }
            let max = self.cap[c as usize - 1];
            p += 4;
            if c == 1 || c >= 5 {
                match mode {
                    1 | 2 => p += 2,
                    3 => {}
                    0 if i + 1 == count => p = d.len(),
                    0 if c >= 5
                        && d.get(p..p + 6).is_some_and(|v| {
                            v[0] == 3 && word(v, 1) / 1_000_000 == 5 && v[5] == 1
                        }) =>
                    {
                        p += 75
                    }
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
