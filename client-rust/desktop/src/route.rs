//! Movement layout from scanner/position_state_collector.py. Portal locations
//! from scanner/free_market_metadata.py, WZ 779. No raw frames held here.
use crate::business::short;
use std::{sync::Mutex, time::Instant};
#[path = "scan_motion.rs"]
mod scan_motion;
pub use scan_motion::Motion;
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
const UP_TO: [i32; 3] = [416, 596, 595];
const DOWN_TO: [i32; 3] = [1475, 1475, 1294];
fn floor(y: i32) -> Option<usize> {
    FLOORS.iter().position(|v| y.abs_diff(*v) <= 70)
}
fn target_floor(target: u8) -> Option<usize> {
    Some(match target {
        1..=6 => 0,
        7..=12 => 1,
        13..=16 => 2,
        17..=20 => 3,
        _ => return None,
    })
}
fn exit(room: u8) -> Option<Point> {
    match room {
        7..=12 | 17..=20 => Some((50, 1421)),
        1..=6 | 13..=16 => Some((793, 33)),
        _ => None,
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Left,
    Right,
    Portal,
    Scan,
    Climb,
    Drop,
}
fn goal(room: u8, target: u8, (x, y): Point) -> Option<(Step, i32)> {
    let destination = target_floor(target)?;
    if room == target {
        return Some((Step::Scan, x));
    }
    let goal = if room == 0 {
        let level = floor(y)?;
        match level.cmp(&destination) {
            std::cmp::Ordering::Less => UP[level],
            std::cmp::Ordering::Greater => DOWN[level - 1],
            _ => PORTALS[target as usize - 1],
        }
    } else {
        // Any supported room can be exited to the entrance when resuming a different room.
        let (px, py) = exit(room)?;
        if y > py + 16 {
            if px != 50 || y > 1533 {
                return None;
            }
            return Some((
                if (x + 45).abs() <= 10 {
                    Step::Climb
                } else if x < -45 {
                    Step::Right
                } else {
                    Step::Left
                },
                -45,
            ));
        }
        // room_viewpoint.py aligns above out00 before a drop in 7..11.
        // Other rooms drop first, then use the actual landing to decide
        // whether the low-spawn ladder is needed (including room 12).
        let raised = (7..=11).contains(&room);
        if y < py - if raised { 16 } else { 45 } {
            if raised && (x - px).abs() > 10 {
                return Some((if x < px { Step::Right } else { Step::Left }, px));
            }
            return Some((Step::Drop, x));
        }
        px
    };
    Some((
        if (x - goal).abs() <= 10 {
            Step::Portal
        } else if x < goal {
            Step::Right
        } else {
            Step::Left
        },
        goal,
    ))
}
pub fn next(room: u8, target: u8, at: Point) -> Option<Step> {
    goal(room, target, at).map(|p| p.0)
}
pub fn distance(room: u8, target: u8, at: Point, step: Step) -> Option<f64> {
    let (current, x) = goal(room, target, at)?;
    (current == step && matches!(step, Step::Left | Step::Right))
        .then_some(f64::from(at.0.abs_diff(x)))
}
fn jump(previous: Point, start: Point) -> bool {
    let near = |(x, y): Point, a: i32, b: i32| (x - a).abs() <= 32 && (y - b).abs() <= 20;
    (0..3).any(|i| {
        near(previous, UP[i], FLOORS[i]) && near(start, UP_TO[i], FLOORS[i + 1])
            || near(previous, DOWN[i], FLOORS[i + 1]) && near(start, DOWN_TO[i], FLOORS[i])
    })
}
/// Snapshot taken after re-identifying a stall and immediately before the
/// opening click. A bare list count cannot attest to a particular visit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket {
    scope: u64,
    epoch: u64,
    openings: u64,
    shops: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visitor {
    Open,
    Closed,
}
struct Signal {
    scope: u64,
    openings: u64,
    pending: Option<(u16, u64)>,
    listed: bool,
    state: Option<Visitor>,
}

impl Default for Signal {
    fn default() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        // Tickets from two game windows can have identical map and list counters.
        // A distinct scope also invalidates pending visits on a downstream gap.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            scope: NEXT.fetch_add(1, Ordering::Relaxed),
            openings: 0,
            pending: None,
            listed: false,
            state: None,
        }
    }
}

#[derive(Default)]
pub struct Track {
    pub listening: bool,
    pub connected: bool,
    session: Option<String>,
    pub place: Option<(u8, u8)>,
    pub pos: Option<(Point, Instant)>,
    pub shops: u64,
    signal: Signal,
    pub listing: serde_json::Value,
    pub bag: serde_json::Value,
    pub fault: bool,
    pub keys: crate::bindings::Bindings,
    pub grounded: bool,
    pub idle: bool,
    pub epoch: u64,
    /// A local portal can start another map epoch without a fresh session.
    /// Only a validated channel entry in a new stream completes a switch.
    pub channel_epoch: u64,
    pub last: Option<Instant>,
}
pub type Feed = Mutex<Track>;
// Receipt scope in scanner/shop_visit_signal.py is deliberately narrower
// than decode_shops.py. A category-6 slot through 999 remains a valid
// observation, but slots above 200 must use visual visitor confirmation.
fn receipt_rows(d: &[u8], listing: &serde_json::Value) -> bool {
    if d.len() < 8 || d[2..6] != [0; 4] || listing["complete"] != true {
        return false;
    }
    let count = usize::from(short(d, 6));
    if count > 200 || count == 0 && d.len() != 8 {
        return false;
    }
    listing["items"].as_array().is_some_and(|rows| {
        rows.len() == count
            && rows
                .iter()
                .all(|r| r["slot"].as_u64().is_some_and(|s| (1..=200).contains(&s)))
    })
}
impl Track {
    pub fn receipt_gap(&mut self) {
        self.signal = Signal::default();
        self.listing = serde_json::Value::Null;
    }

    pub fn open_visitor(&self) -> Option<Ticket> {
        if self.signal.state != Some(Visitor::Open) || !self.signal.listed || self.listing.is_null()
        {
            return None;
        }
        Some(Ticket {
            openings: self.signal.openings.checked_sub(1)?,
            shops: self.shops.checked_sub(1)?,
            ..self.ticket()
        })
    }
    pub fn ticket(&self) -> Ticket {
        Ticket {
            scope: self.signal.scope,
            epoch: self.epoch,
            openings: self.signal.openings,
            shops: self.shops,
        }
    }
    /// The parser and disk queue already validated the open/list pair when
    /// shops advanced. Only the visitor family with a recorded exact close
    /// acknowledgement can bypass the normal visual closing path.
    pub fn shop_signal(&mut self, d: &[u8]) {
        if d.len() < 2 {
            return;
        }
        let op = u16::from_le_bytes([d[0], d[1]]);
        let s = &mut self.signal;
        match op {
            0x577 | 0x57a => {
                if d == [0x7a, 0x05, 0x03, 0, 0, 0, 0, 0, 0, 0] {
                    if s.state == Some(Visitor::Open) && !self.listing.is_null() {
                        s.state = Some(Visitor::Closed);
                    } else if s.state != Some(Visitor::Closed) {
                        s.state = None;
                    }
                } else {
                    s.state = None;
                }
                s.pending = None;
                s.listed = s.state == Some(Visitor::Closed);
                self.listing = serde_json::Value::Null;
                if d.len() >= 20 && d[2] == 2 {
                    let n = usize::from(u16::from_le_bytes([d[18], d[19]]));
                    if (1..=256).contains(&n) && d.len() >= 20 + n {
                        s.openings += 1;
                        s.pending = Some((op + 1, self.shops));
                    }
                }
            }
            0x578 | 0x57b => {
                s.listed = s
                    .pending
                    .take()
                    .is_some_and(|(expected, n)| expected == op && n + 1 == self.shops)
                    && receipt_rows(d, &self.listing);
                s.state = (op == 0x57b && s.listed).then_some(Visitor::Open);
            }
            _ => (),
        }
    }
    /// Both visitor families may rely on a complete list when waiting for
    /// rendering. Only visitor() can authorize a keyboard close.
    pub fn listed(&self, t: Ticket) -> crate::Result<bool> {
        if self.fault
            || self.place.is_none()
            || self.epoch != t.epoch
            || self.signal.scope != t.scope
        {
            return Err("进店期间地图或连接发生变化".into());
        }
        if self.shops > t.shops + 1 || self.signal.openings > t.openings + 1 {
            return Err("同一访问出现多份店铺回执".into());
        }
        Ok(self.shops == t.shops + 1
            && self.signal.openings == t.openings + 1
            && self.signal.listed
            && (self.signal.state == Some(Visitor::Closed) || !self.listing.is_null()))
    }
    pub fn visitor(&self, t: Ticket) -> crate::Result<Option<Visitor>> {
        if !self.listed(t)? {
            return Ok(None);
        }
        Ok(self.signal.state)
    }
    pub fn enter(&mut self, session: &str, place: Option<(u8, u32)>, channel_entry: bool) {
        self.epoch += 1;
        if self.session.as_deref() != Some(session) {
            if channel_entry && place.is_some() {
                self.channel_epoch = self.epoch;
            }
            self.keys = Default::default()
        }
        self.receipt_gap();
        self.bag = serde_json::Value::Null;
        self.idle = false;
        self.grounded = false;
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
    pub fn lost(&self) -> bool {
        self.session.is_none()
    }
    pub fn invalidate(&mut self, name: &str) {
        if self.session.as_deref() == Some(name) {
            self.session = None;
            self.receipt_gap();
            self.bag = serde_json::Value::Null;
            self.place = None;
            self.pos = None;
            self.grounded = false;
            self.idle = false;
            self.last = None;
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
    fn historical_visitor_receipts() -> crate::Result<()> {
        use crate::business::{State, Stats};
        use std::io::{BufRead, BufReader, Read};
        let Some(reference) = std::env::var_os("ONEBANANA_VISITOR_SAMPLES") else {
            return Ok(());
        };
        let files: Vec<(String, u64, usize, usize)> =
            serde_json::from_slice(&std::fs::read(reference)?)?;
        let mut totals = (0, 0);
        for (file, limit, expected_open, expected_close) in files {
            let raw = flate2::read::MultiGzDecoder::new(std::fs::File::open(file)?).take(limit);
            let mut sessions = std::collections::HashMap::<String, (State, Track)>::new();
            let mut stats = Stats::totals();
            let (mut opened, mut closed) = (0, 0);
            for line in BufReader::new(raw).split(b'\n') {
                let Ok(row) = serde_json::from_slice::<serde_json::Value>(&line?) else {
                    continue;
                };
                if row["c"] == 1 || row["c"] == true {
                    continue;
                }
                let (Some(name), Some(time), Some(body)) =
                    (row["s"].as_str(), row["t"].as_f64(), row["h"].as_str())
                else {
                    continue;
                };
                if name.is_empty() || body.len() < 4 {
                    continue;
                }
                let mut d = hex::decode(body)?;
                let op = crate::business::normalize(
                    short(&d, 0),
                    time,
                    row["n"].as_u64().unwrap_or(0) as usize,
                    false,
                );
                if matches!(op, 0x1a6 | 0x1a9) {
                    sessions.remove(name);
                    continue;
                }
                if !matches!(op, 0x577 | 0x578 | 0x57a | 0x57b) {
                    continue;
                }
                d[..2].copy_from_slice(&op.to_le_bytes());
                let (state, track) = sessions.entry(name.into()).or_default();
                let was = track.signal.state;
                // Emulate the successful queue branch in live.rs in memory
                // only. No network calls, private payloads or disk writes.
                if let Some(packet) = state.server(&mut stats, name, time, &d) {
                    track.listing = packet;
                    track.shops += 1;
                }
                track.shop_signal(&d);
                opened += usize::from(op == 0x57b && track.signal.state == Some(Visitor::Open));
                closed += usize::from(
                    was == Some(Visitor::Open) && track.signal.state == Some(Visitor::Closed),
                );
            }
            assert_eq!((opened, closed), (expected_open, expected_close));
            totals.0 += opened;
            totals.1 += closed;
        }
        eprintln!("historical visitors open={} closed={}", totals.0, totals.1);
        assert!(totals.0 > 0);
        Ok(())
    }
    fn open(t: &mut Track, family: u8) {
        let mut d = vec![0; 21];
        d[..3].copy_from_slice(&[family, 5, 2]);
        d[18] = 1;
        d[20] = 65;
        t.shop_signal(&d);
    }
    fn save(t: &mut Track, family: u8) {
        t.shops += 1;
        t.listing = serde_json::json!({"complete":true,"items":[]});
        t.shop_signal(&[family + 1, 5, 0, 0, 0, 0, 0, 0]);
    }
    #[test]
    fn separate_windows_and_decoder_gaps_invalidate_even_a_complete_receipt() -> crate::Result<()> {
        let mut first = Track::default();
        let mut second = Track::default();
        first.enter("a", Some((1, 80002002)), true);
        second.enter("b", Some((1, 80002002)), true);
        let ticket = first.ticket();
        for t in [&mut first, &mut second] {
            open(t, 0x7a);
            save(t, 0x7a);
            t.shop_signal(&[0x7a, 5, 3, 0, 0, 0, 0, 0, 0, 0]);
        }
        assert_eq!(first.visitor(ticket)?, Some(Visitor::Closed));
        assert!(second.visitor(ticket).is_err());
        first.receipt_gap();
        assert!(first.visitor(ticket).is_err());
        let fresh = first.ticket();
        open(&mut first, 0x7a);
        save(&mut first, 0x7a);
        assert_eq!(first.visitor(fresh)?, Some(Visitor::Open));
        Ok(())
    }
    #[test]
    fn other_family_allows_visual_recovery_but_never_keyboard_close() -> crate::Result<()> {
        let mut t = Track::default();
        t.enter("a", Some((1, 80002002)), true);
        let ticket = t.ticket();
        open(&mut t, 0x77);
        assert!(!t.listed(ticket)?);
        save(&mut t, 0x77);
        assert!(t.listed(ticket)?);
        assert_eq!(t.visitor(ticket)?, None);
        t.shop_signal(&[0x7a, 5, 3, 0, 0, 0, 0, 0, 0, 0]);
        assert!(!t.listed(ticket)?);
        let ticket = t.ticket();
        open(&mut t, 0x77);
        save(&mut t, 0x7a);
        assert!(!t.listed(ticket)?);
        Ok(())
    }
    #[test]
    fn special_slots_still_upload_but_cannot_trigger_escape() {
        let mut t = Track::default();
        open(&mut t, 0x7a);
        t.shops = 1;
        t.listing = serde_json::json!({"complete":true,"items":[{"category":6,"slot":201}]});
        t.shop_signal(&[0x7b, 5, 0, 0, 0, 0, 1, 0]);
        assert_eq!(t.signal.state, None);
        assert_eq!(t.listing["items"][0]["slot"], 201);
        assert!(!receipt_rows(
            &[0x7b, 5, 0, 0, 0, 0, 0, 0, 0],
            &serde_json::json!({"complete":true,"items":[]})
        ));
    }
    #[test]
    fn ticket_requires_a_new_saved_pair_and_exact_close_in_one_epoch() -> crate::Result<()> {
        let mut t = Track::default();
        t.enter("a", Some((1, 80002002)), true);
        let ticket = t.ticket();
        open(&mut t, 0x7a);
        assert_eq!(t.visitor(ticket)?, None);
        save(&mut t, 0x7a);
        assert_eq!(t.visitor(ticket)?, Some(Visitor::Open));
        assert_eq!(t.visitor(t.open_visitor().unwrap())?, Some(Visitor::Open));
        let closed = [0x7a, 5, 3, 0, 0, 0, 0, 0, 0, 0];
        t.shop_signal(&closed);
        t.shop_signal(&closed);
        assert_eq!(t.visitor(ticket)?, Some(Visitor::Closed));
        assert!(t.open_visitor().is_none());
        assert_eq!(t.visitor(t.ticket())?, None);
        open(&mut t, 0x7a);
        assert!(t.visitor(ticket).is_err());
        t.enter("b", Some((1, 80002002)), true);
        assert!(t.visitor(ticket).is_err());
        Ok(())
    }
    #[test]
    fn gap_wrong_family_and_unpaired_events_cannot_acknowledge_a_visit() -> crate::Result<()> {
        let mut t = Track::default();
        t.enter("a", Some((1, 80002002)), true);
        for family in [0x77, 0x7a] {
            let ticket = t.ticket();
            open(&mut t, family);
            t.shop_signal(&[family + 1, 5]);
            assert_eq!(t.visitor(ticket)?, None);
            let ticket = t.ticket();
            open(&mut t, family);
            save(&mut t, family);
            if family == 0x7a {
                t.listing = serde_json::Value::Null;
            }
            t.shop_signal(&[0x7a, 5, 3, 0, 0, 0, 0, 0, 0, 0]);
            assert_eq!(t.visitor(ticket)?, None);
        }
        for d in [
            &[0x7a, 5, 3][..],
            &[0x7a, 5, 3, 0, 0, 0, 0, 0, 0, 1][..],
            &[0x7b, 5][..],
        ] {
            let ticket = t.ticket();
            open(&mut t, 0x7a);
            save(&mut t, 0x7a);
            t.shop_signal(d);
            assert_eq!(t.visitor(ticket)?, None);
        }
        Ok(())
    }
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
    fn ordinary_map_changes_cannot_prove_a_new_channel() {
        let mut t = Track::default();
        t.enter("a", Some((1, 80002002)), true);
        let first = t.channel_epoch;
        t.enter("a", Some((1, 80002000)), false);
        t.enter("a", Some((1, 80002005)), true);
        assert!(t.epoch > first);
        assert_eq!(t.channel_epoch, first);
        t.enter("b", Some((2, 80002005)), false);
        assert_eq!(t.channel_epoch, first);
        t.enter("c", Some((2, 80002005)), true);
        assert!(t.channel_epoch > first);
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
        assert_eq!(next(7, 8, (0, 1200)), Some(Step::Right));
        assert_eq!(next(12, 8, (0, 1200)), Some(Step::Drop));
        assert_eq!(next(17, 8, (0, 1200)), Some(Step::Drop));
        assert_eq!(next(17, 8, (50, 1392)), Some(Step::Portal));
        assert_eq!(next(1, 8, (0, 0)), Some(Step::Right));
        assert_eq!(next(0, 1, (514, 3)), Some(Step::Portal));
        assert_eq!(next(0, 1, (513, 3)), Some(Step::Right));
        assert_eq!(next(7, 8, (50, 1700)), None);
        assert!(jump((415, 3), (416, -237)));
        assert!(!jump((415, 3), (415, -717)));
    }
}
