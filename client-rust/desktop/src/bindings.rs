//! Connection-local keyboard snapshots and preset acknowledgements.
//! A malformed targeted record invalidates the selection.
use crate::business::{book_shift, short, word};
use std::collections::{BTreeMap, HashSet};
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Keys {
    pub motion: Option<[u8; 5]>,
    pub skills: BTreeMap<i32, u8>,
}
#[derive(Default)]
pub struct Bindings {
    tables: Option<[Keys; 3]>,
    active: Option<u8>,
    pending: Option<u8>,
    pub potion: [u32; 2],
}
fn supported(scan: u8) -> bool {
    matches!(scan,2..=13|16..=28|29..=41|42..=53|56..=57|59..=66|68|71..=73|75|77|79..=83|87)
}
fn tables(d: &[u8]) -> Option<[Keys; 3]> {
    let mut out: [Keys; 3] = Default::default();
    let mut p = 2;
    for i in 0..4 {
        let flag = *d.get(p)?;
        p += 1;
        if flag == 1 {
            if i == 1 {
                out[1].motion = Some([56, 75, 77, 72, 80])
            }
            continue;
        }
        if flag != 0 {
            return None;
        }
        let rows = d.get(p..p + 445)?;
        p += 445;
        let Some(k) = out.get_mut(i) else { continue };
        let mut motion = [0; 5];
        let mut unique = true;
        for (scan, row) in rows.as_chunks::<5>().0.iter().enumerate() {
            let id = word(row, 1);
            let scan = scan as u8;
            if row[0] == 5 {
                if let Some(j) = [53, 300, 301, 302, 303].iter().position(|v| *v == id) {
                    if motion[j] != 0 || !supported(scan) {
                        unique = false
                    }
                    motion[j] = scan;
                }
            } else if matches!(row[0], 1 | 2) && supported(scan) && (1..=99_999_999).contains(&id) {
                k.skills
                    .entry(if row[0] == 1 { id as i32 } else { -(id as i32) })
                    .or_insert(scan);
            }
        }
        if unique && !motion.contains(&0) {
            k.motion = Some(motion)
        }
    }
    let quick = *d.get(p)?;
    (quick <= 1 && d.len() == p + 1 + 128 * quick as usize).then_some(out)
}
const PRESET: u32 = 100972;
fn table(d: &[u8], p: usize) -> Option<Option<&[u8]>> {
    let count = short(d, p);
    if !(1..=512).contains(&count) || (p - 60..p).step_by(4).any(|at| word(d, at) > 999999999) {
        return None;
    }
    let mut ids = HashSet::new();
    let mut selected = None;
    let mut at = p + 2;
    for _ in 0..count {
        let head = d.get(at..at + 6)?;
        let id = word(head, 0);
        let size = short(head, 4) as usize;
        if !(1..=10_000_000).contains(&id) || size > 4096 || !ids.insert(id) {
            return None;
        }
        at += 6;
        let text = d.get(at..at + size)?;
        at += size;
        if text.iter().any(|v| !(32..=126).contains(v)) {
            return None;
        }
        if id == PRESET {
            selected = Some(text)
        }
    }
    Some(selected)
}
fn selection(d: &[u8]) -> Result<Option<u8>, ()> {
    let value = |s: &[u8]| match s {
        [b'n', b'o', b'=', x @ b'0'..=b'2'] => Ok(Some(x - b'0')),
        _ => Err(()),
    };
    if d.len() < 2 {
        return Ok(None);
    }
    match short(d, 0) {
        0x8b if d.len() >= 7 && d[2] == 13 && word(d, 3) == PRESET => {
            if d.len() != 13 || short(d, 7) != 4 {
                return Err(());
            }
            value(&d[9..])
        }
        0x1a9
            if d.len() <= 1048576
                && book_shift(d).is_some_and(|n| {
                    word(d, 10) < 40 && (1..=999999999).contains(&word(d, 242 + n))
                }) =>
        {
            let mut candidates = (430..d.len() - 1).filter_map(|p| table(d, p));
            let Some(text) = candidates.next() else {
                return if d[430..].windows(4).any(|v| v == PRESET.to_le_bytes()) {
                    Err(())
                } else {
                    Ok(None)
                };
            };
            if candidates.next().is_some() {
                return Err(());
            }
            value(text.unwrap_or(b"no=0"))
        }
        _ => Ok(None),
    }
}
impl Bindings {
    pub fn server(&mut self, d: &[u8]) {
        if d.len() < 2 {
            return;
        }
        match short(d, 0) {
            0x5f5 => {
                self.tables = tables(d);
                if self.tables.is_none() {
                    self.active = None;
                    self.pending = None
                }
            }
            op @ (0x5f6 | 0x5f7) => {
                self.potion[(op - 0x5f6) as usize] = if d.len() == 6 { word(d, 2) } else { 0 }
            }
            _ => match selection(d) {
                Err(()) => {
                    self.active = None;
                    self.pending = None;
                    self.tables = None
                }
                Ok(Some(s)) if self.pending.is_none_or(|p| p == s) => {
                    self.active = Some(s);
                    self.pending = None
                }
                _ => (),
            },
        }
    }
    pub fn edit(&mut self, d: &[u8]) {
        if let [_, _, 3, n @ 0..=2] = d {
            self.active = Some(*n);
            self.pending = Some(*n)
        } else if d.len() == 19
            && d[2..4] == [0, 1]
            && d[4..12] == [255; 8]
            && d[12] < 3
            && d[13] < 89
            && matches!(d[14],0..=2|4..=6)
        {
            if let Some(all) = self.tables.as_mut() {
                let table = &mut all[d[12] as usize];
                let scan = d[13];
                let id = word(d, 15);
                table.skills.retain(|_, v| *v != scan);
                if d[14] == 5 || table.motion.is_some_and(|keys| keys.contains(&scan)) {
                    table.motion = None;
                }
                if supported(scan) && (1..=99999999).contains(&id) && matches!(d[14], 1 | 2) {
                    table
                        .skills
                        .insert(if d[14] == 1 { id as i32 } else { -(id as i32) }, scan);
                }
            }
        } else {
            self.tables = None;
            self.active = None;
            self.pending = None
        }
    }
    pub fn current(&self) -> Option<&Keys> {
        let all = self.tables.as_ref()?;
        if let Some(n) = self.active {
            return all.get(n as usize);
        }
        all.iter().all(|v| v == &all[0]).then_some(&all[0])
    }
    pub fn motion(&self) -> Option<[u8; 5]> {
        let all = self.tables.as_ref()?;
        if self.active.is_none() && all.iter().all(|k| k.motion == all[0].motion) {
            return all[0].motion;
        }
        self.current()?.motion
    }
}
#[test]
fn require_known_preset_and_invalidate_edits() {
    let mut b = Bindings::default();
    let mut d = vec![0xf5, 5, 0];
    d.resize(448, 0);
    for (scan, id) in [(46, 53u32), (75, 300), (77, 301), (72, 302), (80, 303)] {
        let at = 3 + scan * 5;
        d[at] = 5;
        d[at + 1..at + 5].copy_from_slice(&id.to_le_bytes())
    }
    d.extend([1, 1, 1, 0]);
    b.server(&d);
    assert!(b.motion().is_none());
    b.edit(&[0, 0, 3, 0]);
    assert_eq!(b.motion().unwrap()[0], 46);
    let mut ack = vec![139, 0, 13];
    ack.extend(PRESET.to_le_bytes());
    ack.extend(b"\x04\x00no=1");
    b.server(&ack);
    assert_eq!(b.motion().unwrap()[0], 46);
    b.edit(&[1, 2, 3, 1]);
    assert_eq!(b.motion().unwrap()[0], 56);
    b.edit(&[0, 0, 2, 1]);
    assert!(b.motion().is_none());
    for n in 0..d.len() {
        assert!(tables(&d[..n]).is_none())
    }
}

#[test]
fn recordings_match_legacy_key_tables() -> crate::Result<()> {
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    use std::io::{BufRead, BufReader};
    let Some(file) = std::env::var_os("CW_BINDING_REFERENCE") else {
        return Ok(());
    };
    let reference: Value = serde_json::from_slice(&std::fs::read(file)?)?;
    let mut digest = Sha256::new();
    let (mut maps, mut presets) = (0usize, 0usize);
    for path in reference["files"].as_array().unwrap() {
        let f = std::fs::File::open(path.as_str().unwrap())?;
        for line in BufReader::new(flate2::read::MultiGzDecoder::new(f)).split(10) {
            let row: Value = serde_json::from_slice(&line?)?;
            if row["c"] == 1 {
                continue;
            }
            let Some(body) = row["h"].as_str() else {
                continue;
            };
            let mut d = hex::decode(body)?;
            if d.len() < 2 {
                continue;
            }
            let op = crate::business::normalize(
                short(&d, 0),
                row["t"].as_f64().unwrap(),
                row["n"].as_u64().unwrap_or(0) as usize,
                false,
            );
            d[..2].copy_from_slice(&op.to_le_bytes());
            if op == 0x5f5 {
                for k in tables(&d).ok_or("bad keyboard table")? {
                    digest.update(k.motion.unwrap_or_default())
                }
                maps += 1;
            }
            if let Ok(Some(x)) = selection(&d) {
                digest.update([x]);
                presets += 1;
            }
        }
    }
    assert!(maps > 0 && presets > 0);
    assert_eq!(
        hex::encode(digest.finalize()),
        reference["expected"].as_str().unwrap()
    );
    println!("Verified {maps} key tables and {presets} preset selections");
    Ok(())
}

#[test]
fn map_offsets_for_zero_and_one_book() {
    for n in [0usize, 1] {
        let mut d = vec![0; 512];
        d[..2].copy_from_slice(&0x1a9u16.to_le_bytes());
        d[19] = 1;
        d[229] = n as u8;
        d[242 + 5 * n] = 1;
        d[430] = 1;
        d[432..436].copy_from_slice(&PRESET.to_le_bytes());
        d[436] = 4;
        d[438..442].copy_from_slice(b"no=2");
        assert_eq!(selection(&d), Ok(Some(2)));
    }
}
