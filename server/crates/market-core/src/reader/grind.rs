//! The website grind tracker's reading session, from the status bar's EXP label:
//! - every frame: level, EXP %, HP and MP (status.rs);
//! - every frame: new system messages at the bottom right, as mesos and pickups (notices.rs);
//! - once a second: the quickslot's item counts, and what each slot holds, told from its icon
//!   when a count first shows there (and again now and then).
//!
//! - every 5 seconds: the minimap's title (street and map name) as text, for the site to turn
//!   into a map ID (map_title.rs).

use serde::Serialize;

use super::map::MapCache;
use super::map_title::{read_map_title, MapTitle};
use super::buffs::{read_buffs, Buff, BuffTracker};
use super::notices::{parse, read_notices, Event, NoticeTracker, Tray};
use super::status::{identify_cached, IconCache, read_quickslot, read_status, status_version, Miss, StatusCache, StatusRead};
use super::Rgba;

/// The quickslot is read this often.
pub const QUICKSLOT_EVERY_MS: f64 = 1000.0;
/// The minimap's title is read this often.
pub const MAP_EVERY_MS: f64 = 5000.0;
/// A slot's item is told again after this long (the player may swap potions).
const IDENTIFY_EVERY_MS: f64 = 60_000.0;

#[derive(Default)]
pub struct GrindSession {
    status: StatusCache,
    notices: NoticeTracker,
    tray: Tray,
    buffs: BuffTracker,
    quickslot_at: Option<f64>,
    map: MapCache,
    map_at: Option<f64>,
    /// Per slot: (item, when told), and the last count seen.
    items: [Option<(Option<u32>, f64)>; 8],
    counts: [Option<u32>; 8],
    icons: [IconCache; 8],
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Slot {
    pub count: Option<u32>,
    pub item_id: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct GrindStep {
    pub status: Option<StatusRead>,
    /// Why there is no status: "blank", "label" or "text".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub miss: Option<Miss>,
    /// On frames the quickslot was read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quickslot: Option<Vec<Slot>>,
    /// Mesos, pickups and confirmed native-resolution EXP notices.
    pub events: Vec<Event>,
    /// On frames the minimap's title was read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub map_title: Option<MapTitle>,
    /// A new message has stayed partly hidden (the mouse pointer over the message box).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub blocked: bool,
    /// The buff tray, rightmost first: lasting ids, minutes or seconds left, a new one's picture.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub buffs: Vec<Buff>,
    pub templates: &'static str,
}

impl GrindSession {
    pub fn push(&mut self, frame: &Rgba, ts_ms: f64) -> GrindStep {
        let status = read_status(frame, &mut self.status);
        let mut step = GrindStep { status: None, miss: self.status.miss(), quickslot: None, events: Vec::new(), map_title: None, blocked: false, buffs: Vec::new(), templates: status_version() };
        let Some(status) = status else {
            return step;
        };
        let label = status.label;
        let tray = self.tray.push(frame, label, ts_ms);
        step.blocked = self.tray.blocked(ts_ms);
        let confirmed = tray.is_some() && label.scale == 1.0;
        let fresh = tray.unwrap_or_else(|| {
            let rows = self.notices.push(&read_notices(frame, label));
            step.blocked = self.notices.blocked();
            rows
        });
        step.buffs = self.buffs.push(&read_buffs(frame, label));
        step.events = fresh
            .iter()
            .filter_map(|t| parse(t))
            .filter(|e| confirmed || !matches!(e, Event::Exp { .. }))
            .collect();
        let due = self.quickslot_at.is_none_or(|at| ts_ms - at >= QUICKSLOT_EVERY_MS || ts_ms < at);
        if due {
            self.quickslot_at = Some(ts_ms);
            if let Some(counts) = read_quickslot(frame, label) {
                let mut slots = Vec::with_capacity(8);
                for (i, count) in counts.iter().enumerate() {
                    // A count that shows up, or goes up (restocked, or another stack moved in).
                    let appeared = match (count, self.counts[i]) {
                        (Some(now), Some(before)) => *now > before,
                        (Some(_), None) => true,
                        _ => false,
                    };
                    let stale = self.items[i].is_some_and(|(_, at)| ts_ms - at >= IDENTIFY_EVERY_MS || ts_ms < at);
                    if count.is_none() {
                        self.items[i] = None;
                    } else if appeared || stale || self.items[i].is_none() {
                        self.items[i] = Some((identify_cached(frame, label, i, &mut self.icons[i]), ts_ms));
                    }
                    self.counts[i] = *count;
                    slots.push(Slot { count: *count, item_id: self.items[i].and_then(|(id, _)| id) });
                }
                step.quickslot = Some(slots);
            }
        }
        if self.map_at.is_none_or(|at| ts_ms - at >= MAP_EVERY_MS || ts_ms < at) {
            self.map_at = Some(ts_ms);
            step.map_title = read_map_title(frame, &mut self.map, label.scale);
        }
        step.status = Some(status);
        step
    }
}
