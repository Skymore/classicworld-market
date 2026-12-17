//! Only retain an in-memory correlation key, closeness and fullness. Never
//! store pet names or serials in history, logs or uploads.
use crate::business::{short, word};
use std::collections::HashMap;
#[derive(Clone, Default)]
struct Pet {
    item: u32,
    level: u8,
    name: String,
    closeness: u16,
    full: u8,
    last: Option<f64>,
    home: Option<f64>,
}
#[derive(Clone, Default)]
pub struct Pets(HashMap<[u8; 8], Pet>);
impl Pets {
    // Tracker.carry_buffs fills missing serials only. A sighting on
    // this connection takes priority over a previous channel's snapshot.
    pub(crate) fn carry_from(&mut self, previous: &Self) {
        for (&serial, old) in &previous.0 {
            if self.0.len() >= 256 {
                break;
            }
            self.0.entry(serial).or_insert_with(|| old.clone());
        }
    }
    pub fn observe(&mut self, d: &[u8], snapshot: bool, t: f64) -> u64 {
        let mut keys = Vec::new();
        let mut p = 2;
        while p + 44 <= d.len() && keys.len() < 256 {
            if d[p] == 3
                && d[p + 5] == 1
                && d[p + 22..p + 26] == [255; 4]
                && (5000000..5010000).contains(&word(d, p + 1))
                && d[p + 43] <= 100
            {
                let key: [u8; 8] = d[p + 6..p + 14].try_into().unwrap();
                keys.push(key);
                let close = short(d, p + 41);
                let full = d[p + 43];
                if self.0.len() >= 256 && !self.0.contains_key(&key) {
                    self.0.clear()
                }
                let pet = self.0.entry(key).or_default();
                if !snapshot {
                    let back =
                        pet.last.is_some() && pet.closeness > close && pet.full < full && full <= 5;
                    let echo = pet.home.is_some_and(|h| (0.0..=10.).contains(&(t - h)))
                        && pet.full == full
                        && pet.closeness == close;
                    if back {
                        pet.last = None;
                        pet.home = Some(t)
                    } else if !echo {
                        pet.last = Some(t);
                        pet.home = None
                    }
                }
                pet.item = word(d, p + 1);
                pet.level = d[p + 40];
                pet.name = String::from_utf8_lossy(
                    d[p + 27..p + 40]
                        .split(|b| *b == 0)
                        .next()
                        .unwrap_or_default(),
                )
                .into_owned();
                pet.full = full;
                pet.closeness = close;
                p += 44;
            } else {
                p += 1
            }
        }
        if snapshot && !keys.is_empty() {
            self.0.retain(|k, _| keys.contains(k));
        }
        keys.len() as u64
    }
    pub fn view(&self, t: f64) -> Vec<serde_json::Value> {
        use serde_json::json;
        let mut pets = self.0.iter().collect::<Vec<_>>();
        pets.sort_by_key(|(k, _)| *k);
        let mut rows=pets.into_iter().enumerate().map(|(i,(_,p))|{
        let out=p.last.is_some_and(|v|(0.0..=180.).contains(&(t-v)));
        json!({"serial":format!("pet-{i}"),"item_id":p.item,"name":p.name,"level":p.level,"fullness":p.full,"out":out,"hungry":out&&p.full<20})
      }).collect::<Vec<_>>();
        rows.sort_by_key(|v| v["out"] != true);
        rows
    }
    pub fn hungry(&self, t: f64) -> usize {
        self.0
            .values()
            .filter(|p| p.full < 20 && p.last.is_some_and(|v| (0.0..=180.).contains(&(t - v))))
            .count()
    }
}
#[test]
fn home_and_echo() {
    let mut d = [0; 46];
    d[2] = 3;
    d[7] = 1;
    d[3..7].copy_from_slice(&5000010u32.to_le_bytes());
    d[24..28].fill(255);
    d[43] = 100;
    d[45] = 1;
    let mut p = Pets::default();
    p.observe(&d, true, 1.);
    assert_eq!(p.hungry(1.), 0);
    p.observe(&d, false, 3.);
    assert_eq!(p.hungry(4.), 1);
    assert_eq!(p.hungry(184.), 0);
    d[43] = 99;
    d[45] = 5;
    p.observe(&d, false, 5.);
    p.observe(&d, false, 6.);
    assert_eq!(p.hungry(7.), 0)
}
