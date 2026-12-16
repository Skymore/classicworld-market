//! Movement layout from scanner/position_state_collector.py. Portal locations
//! from scanner/free_market_metadata.py, WZ 779. No raw frames held here.
use crate::business::short;
use std::{sync::Mutex, time::Instant};
type Point = (i32, i32);
pub fn movement(d: &[u8]) -> Option<(Point, Point)> {
    position(d).map(|(a, b, _)| (a, b))
}
fn position(d: &[u8]) -> Option<(Point, Point, bool)> {
    d.get(35)?;
    let coord = |i| i32::from(short(d, i) as i16);
    let start = (coord(16), coord(18));
    let n = short(d, 24);
    if !(1..=256).contains(&n) {
        return None;
    }
    let mut p = 26;
    let mut end = None;
    let mut grounded = false;
    for _ in 0..n {
        let cmd = *d.get(p)?;
        let width = match cmd {
            13 => 23,
            3 | 5 => 15,
            12 => 11,
            0 | 17 | 21 | 22 => 21,
            1 | 2 | 6 | 16 => 9,
            4 | 7..=10 | 14 | 15 => 2,
            _ => return None,
        };
        if p + width > d.len() - 10 {
            return None;
        }
        match cmd {
            0 | 13 | 17 | 21 | 22 => {
                grounded = coord(p + 9) > 0;
                end = Some((coord(p + 1), coord(p + 3)))
            }
            1 | 2 | 3 | 5 | 6 | 12 | 16 => end = None,
            _ => {}
        }
        p += width;
    }
    (d.len() == p + 10 && d[p] == 17).then_some((start, end?, grounded))
}
const PORTALS: [i32; 20] = [
    524, 674, 827, 1028, 1189, 1344, 525, 671, 827, 1029, 1193, 1346, 707, 854, 1019, 1174, 706,
    853, 1021, 1173,
];
const FLOORS: [i32; 4] = [3, -237, -477, -717];
const UP: [i32; 3] = [415, 416, 596];
const DOWN: [i32; 3] = [1475, 1294, 1295];
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Left,
    Right,
    Portal,
    Scan,
    Climb,
    Drop,
}
pub fn next(room: u8, target: u8, (x, y): Point) -> Option<Step> {
    if !(1..=20).contains(&target) {
        return None;
    }
    if room == target {
        return Some(Step::Scan);
    }
    let goal = if room == 0 {
        let level = FLOORS.iter().position(|v| (y - v).abs() <= 55)?;
        let floor = match target {
            1..=6 => 0,
            7..=12 => 1,
            13..=16 => 2,
            _ => 3,
        };
        match level.cmp(&floor) {
            std::cmp::Ordering::Less => UP[level],
            std::cmp::Ordering::Greater => DOWN[level - 1],
            _ => PORTALS[target as usize - 1],
        }
    } else {
        // Any supported room can be exited to the entrance when resuming a different room.
        if room > 20 {
            return None;
        }
        let (px, py) = if matches!(room,7..=12|17..=20) {
            (50, 1421)
        } else {
            (793, 33)
        };
        if y > py + 16 {
            if px != 50 || y > 1533 {
                return None;
            }
            return Some(if (x + 45).abs() <= 10 {
                Step::Climb
            } else if x < -45 {
                Step::Right
            } else {
                Step::Left
            });
        }
        if y < py - 16 {
            if px == 50 && (x - px).abs() > 10 {
                return Some(if x < px { Step::Right } else { Step::Left });
            }
            return Some(Step::Drop);
        }
        px
    };
    Some(if (x - goal).abs() <= 12 {
        Step::Portal
    } else if x < goal {
        Step::Right
    } else {
        Step::Left
    })
}
fn jump(previous: Point, start: Point) -> bool {
    let near = |(x, y): Point, a: i32, b: i32| (x - a).abs() <= 32 && (y - b).abs() <= 20;
    (0..3).any(|i| {
        near(previous, UP[i], FLOORS[i]) && near(start, [416, 596, 595][i], FLOORS[i + 1])
            || near(previous, DOWN[i], FLOORS[i + 1])
                && near(start, [1475, 1475, 1294][i], FLOORS[i])
    })
}
#[derive(Default)]
pub struct Track {
    pub listening: bool,
    pub connected: bool,
    session: Option<String>,
    pub place: Option<(u8, u8)>,
    pub pos: Option<(Point, Instant)>,
    pub shops: u64,
    pub listing: serde_json::Value,
    pub bag: serde_json::Value,
    pub fault: bool,
    pub keys: crate::bindings::Bindings,
    pub grounded: bool,
    pub idle: bool,
    pub epoch: u64,
    pub last: Option<Instant>,
}
pub type Feed = Mutex<Track>;
impl Track {
    pub fn enter(&mut self, session: &str, place: Option<(u8, u32)>) {
        if self.session.as_deref() != Some(session) {
            self.keys = Default::default()
        }
        self.epoch += 1;
        self.listing = serde_json::Value::Null;
        self.bag = serde_json::Value::Null;
        self.idle = false;
        self.session = Some(session.to_owned());
        self.pos = None;
        self.place = place.and_then(|(ch, map)| {
            if (1..=40).contains(&ch) && (80002000..=80002020).contains(&map) {
                Some((ch, (map - 80002000) as u8))
            } else {
                None
            }
        });
    }
    pub fn matches(&self, name: &str) -> bool {
        self.session.as_deref() == Some(name)
    }
    pub fn invalidate(&mut self, name: &str) {
        if self.session.as_deref() == Some(name) {
            self.session = None;
            self.listing = serde_json::Value::Null;
            self.bag = serde_json::Value::Null;
            self.place = None;
            self.pos = None;
        }
    }
    pub fn position(&mut self, name: &str, data: &[u8]) {
        if self.session.as_deref() != Some(name) || self.place.is_none() {
            return;
        }
        self.idle = data.get(26) == Some(&11) && short(data, 24) == 1;
        let previous = self.pos.take();
        let Some((start, end, grounded)) = position(data) else {
            return;
        };
        if let Some((pt, _)) = previous {
            if pt != start && !(self.place.is_some_and(|p| p.1 == 0) && jump(pt, start)) {
                return;
            }
        }
        self.grounded = grounded;
        self.pos = Some((end, Instant::now()));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verified_fragment_and_trailer() {
        let mut data = vec![0; 57];
        data[24] = 1;
        data[27..29].copy_from_slice(&(-200i16).to_le_bytes());
        data[47] = 17;
        assert_eq!(movement(&data), Some(((0, 0), (-200, 0))));
        for i in 0..data.len() {
            assert!(movement(&data[..i]).is_none())
        }
        data[47] = 0;
        assert!(movement(&data).is_none());
        data[47] = 17;
        data[26] = 255;
        assert!(movement(&data).is_none())
    }
    #[test]
    fn all_portals_and_wrong_room() {
        for (i, &x) in PORTALS.iter().enumerate() {
            let room = (i + 1) as u8;
            let y = match room {
                1..=6 => 3,
                7..=12 => -237,
                13..=16 => -477,
                _ => -717,
            };
            assert_eq!(next(0, room, (x, y)), Some(Step::Portal));
            assert_eq!(next(room, room, (0, 0)), Some(Step::Scan));
            if room < 20 {
                let at = if matches!(room,7..=12|17..=20) {
                    (50, 1421)
                } else {
                    (793, 33)
                };
                assert_eq!(next(room, room + 1, at), Some(Step::Portal));
            }
        }
        assert_eq!(next(0, 20, (415, 3)), Some(Step::Portal));
        assert_eq!(next(0, 1, (10, 200)), None);
        assert_eq!(next(6, 8, (793, 33)), Some(Step::Portal));
        assert_eq!(next(21, 8, (793, 33)), None);
        assert_eq!(next(20, 1, (50, 1421)), Some(Step::Portal));
        assert_eq!(next(12, 13, (-45, 1513)), Some(Step::Climb));
        assert_eq!(next(7, 8, (50, 1200)), Some(Step::Drop));
        assert_eq!(next(7, 8, (50, 1700)), None);
        assert!(jump((415, 3), (416, -237)));
        assert!(!jump((415, 3), (415, -717)));
    }
}
