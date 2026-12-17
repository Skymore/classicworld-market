//! Pure room/channel scheduling. A refused switch is never evidence of an
//! empty channel. Checkpoints only describe the next unit of work.
use crate::Result;
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, fs, path::Path};
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Tour {
    pub room: u8,
    pub channel: u8,
    pub cycle: u32,
    back: bool,
    boundary: u8,
    empty: u8,
    refused: u8,
    later: VecDeque<u8>,
    retry: bool,
    // Deferred retries are local to the current channel switch. Keep the
    // existing on-disk format readable across updates and rollbacks.
    #[serde(skip)]
    retry_attempts: u8,
    pub returning: bool,
    pub complete: bool,
    #[serde(default)]
    pub round_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    visits: Option<Visits>,
}

// Commit only a confirmed listing followed by a confirmed shop exit. Never
// reuse screen coordinates after changing room, channel, cycle or viewport.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Visits {
    key: (u32, u8, u8),
    size: (i32, i32),
    points: Vec<(i32, i32)>,
}
/// Older checkpoints store client-pixel click centres, without the original
/// sign's anchor or type. Only use this approximate distance to recover those
/// identities on a matching viewport. Live visits use the detector's records.
pub(crate) fn visit_distance(
    size: (i32, i32),
    saved: (i32, i32),
    current: (i32, i32),
) -> Option<u64> {
    let (w, h) = size;
    if !(1024..=8192).contains(&w) || !(600..=4320).contains(&h) {
        return None;
    }
    let (dx, dy) = (
        u64::from(saved.0.abs_diff(current.0)),
        u64::from(saved.1.abs_diff(current.1)),
    );
    let (w, h) = (w as u64, h as u64);
    // Compare in the 1920 x 1080 reference space. Do not round a small
    // window's distance down, and do not truncate a larger window's radius.
    if dx * 1920 >= 25 * w || dy * 1080 >= 26 * h {
        return None;
    }
    // Squared distance up to a common scale. Reduce 1920:1080 to 16:9.
    Some((dx * 16 * h).pow(2) + (dy * 9 * w).pow(2))
}
impl Default for Tour {
    fn default() -> Self {
        Self {
            room: 1,
            channel: 1,
            cycle: 1,
            back: false,
            boundary: 0,
            empty: 0,
            refused: 0,
            later: Default::default(),
            retry: false,
            retry_attempts: 0,
            returning: false,
            complete: false,
            round_id: None,
            visits: None,
        }
    }
}
impl Tour {
    fn key(&self) -> (u32, u8, u8) {
        (self.cycle, self.room, self.channel)
    }
    pub(crate) fn deferred(&self) -> bool {
        self.retry && !self.returning
    }
    pub fn visited(&self, size: (i32, i32)) -> &[(i32, i32)] {
        self.visits
            .as_ref()
            .filter(|v| v.key == self.key() && v.size == size && !self.returning && !self.complete)
            .map_or(&[], |v| v.points.as_slice())
    }
    pub fn checkpoint(&mut self, size: (i32, i32), points: &[(i32, i32)]) -> Result<()> {
        if points.len() > 1024 {
            return Err("当前频道的摊位数量超出限制".into());
        }
        self.visits = (!points.is_empty()).then(|| Visits {
            key: self.key(),
            size,
            points: points.to_vec(),
        });
        Ok(())
    }
    fn path() -> Result<std::path::PathBuf> {
        #[cfg(test)]
        if let Some(path) = crate::sweep::simulation::checkpoint() {
            return Ok(path);
        }
        Ok(crate::home()?.join("tour.json"))
    }
    fn valid(&self) -> bool {
        (1..=20).contains(&self.room)
            && (1..=40).contains(&self.channel)
            && self.boundary < 40
            && self.empty <= 3
            && self.refused < 6
            && self.cycle > 0
            && self.cycle < u32::MAX
            && self.later.len() <= 40
            && self.later.iter().all(|c| (1..=40).contains(c))
            && self.visits.as_ref().is_none_or(|v| {
                v.key == self.key()
                    && v.points.len() <= 1024
                    && (1024..=8192).contains(&v.size.0)
                    && (600..=4320).contains(&v.size.1)
                    && v.points
                        .iter()
                        .all(|&(x, y)| (0..v.size.0).contains(&x) && (0..v.size.1).contains(&y))
            })
            && (!self.returning || self.channel <= 6)
    }
    pub fn load() -> Result<Option<Self>> {
        let path = Self::path()?;
        if !crate::settings::current().scan_resume {
            return Ok(None);
        }
        Self::load_from(&path)
    }
    fn load_from(path: &Path) -> Result<Option<Self>> {
        if path.try_exists()? {
            let t: Self = serde_json::from_value(crate::sync::read(path)?)?;
            if !t.valid() {
                return Err("进度无效，请在设置中关闭续扫".into());
            }
            if !t.complete {
                return Ok(Some(t));
            }
        }
        Ok(None)
    }
    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::path()?)
    }
    fn pending_path(path: &Path) -> std::path::PathBuf {
        // An unclean shutdown may leave a partial file and Windows can
        // recycle the PID. Keep one create_new guard per process instance.
        use std::{collections::hash_map::RandomState, hash::BuildHasher, sync::LazyLock};
        static INSTANCE: LazyLock<u64> = LazyLock::new(|| RandomState::new().hash_one(()));
        path.with_extension(format!("{}-{:016x}.part", std::process::id(), *INSTANCE))
    }
    fn save_to(&self, path: &Path) -> Result<()> {
        if !self.valid() {
            return Err("当前扫描进度无效，已保留上次进度".into());
        }
        let tmp = Self::pending_path(path);
        fs::create_dir_all(path.parent().unwrap())?;
        let mut f = fs::File::create_new(&tmp)?;
        let result = (|| -> Result<()> {
            serde_json::to_writer(&mut f, self)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
    pub fn advance(&mut self, empty: bool, unavailable: bool) -> Result<()> {
        self.visits = None;
        if self.returning {
            if !unavailable || self.channel >= 6 {
                return Err("无法确认返程频道".into());
            }
            self.channel += 1;
            return Ok(());
        }
        if unavailable && self.retry {
            // market_channel_cycle retries a deferred candidate three
            // times. A refused candidate must never raise the empty streak.
            self.retry_attempts += 1;
            if self.retry_attempts < 3 {
                return Ok(());
            }
            self.refused += 1;
            if self.refused >= 3 {
                return Err("连续三个补扫频道不可用，已保留进度".into());
            }
        } else if unavailable {
            self.refused += 1;
            if self.refused >= 6 {
                return Err("连续 6 次拒绝换线，已停止".into());
            }
            self.later.push_back(self.channel)
        } else {
            self.refused = 0
        }
        self.empty = if empty && !unavailable {
            self.empty + 1
        } else {
            0
        };
        if !self.retry {
            if !self.back && self.channel < 40 {
                if self.empty >= 3 {
                    self.boundary = self.channel;
                    self.channel = 40;
                    self.back = true;
                    self.empty = 0
                } else {
                    self.channel += 1
                }
                return Ok(());
            }
            if self.back && self.empty < 3 && self.channel > self.boundary + 1 {
                self.channel -= 1;
                return Ok(());
            }
        }
        self.empty = 0;
        if !self.retry {
            self.refused = 0;
        }
        self.retry_attempts = 0;
        if let Some(ch) = self.later.pop_front() {
            self.retry = true;
            self.channel = ch
        } else {
            self.returning = true;
            self.channel = 1
        }
        Ok(())
    }
    pub fn depart(&mut self, cycles: u16) {
        let end = self.room == 20;
        let cycle = self.cycle + u32::from(end);
        let room = if end { 1 } else { self.room + 1 };
        *self = Self {
            room,
            cycle,
            complete: cycles != 0 && cycle > u32::from(cycles),
            ..Default::default()
        };
    }
}
#[cfg(test)]
struct Snapshot(std::path::PathBuf);
#[cfg(test)]
impl Snapshot {
    fn isolated() -> Result<Self> {
        use std::{collections::hash_map::RandomState, hash::BuildHasher};
        let dir = std::env::temp_dir().join(format!(
            "ob-tour-{}-{:016x}",
            std::process::id(),
            RandomState::new().hash_one(())
        ));
        fs::create_dir(&dir)?;
        Ok(Self(dir.join("tour.json")))
    }
}
#[cfg(test)]
impl Drop for Snapshot {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let _ = fs::remove_file(Tour::pending_path(&self.0));
        let _ = fs::remove_file(
            self.0
                .with_extension(format!("{}.part", std::process::id())),
        );
        let _ = fs::remove_dir(self.0.parent().unwrap());
    }
}
#[cfg(test)]
impl Tour {
    pub(crate) fn test_restart(&self) -> Result<Self> {
        let path = Snapshot::isolated()?;
        self.save_to(&path.0)?;
        Self::load_from(&path.0)?.ok_or_else(|| "未恢复测试进度".into())
    }
}
#[test]
fn interrupted_write_and_recycled_pid_preserve_last_good_visits() -> Result<()> {
    let file = Snapshot::isolated()?;
    let path = &file.0;
    let size = (1366, 768);
    assert!(Tour::load_from(path)?.is_none());
    // Actual legacy schema, without round_id, visits or process-local state.
    fs::write(path, br#"{"room":4,"channel":11,"cycle":2,"back":false,"boundary":0,"empty":0,"refused":0,"later":[],"retry":false,"returning":false,"complete":false}"#)?;
    let mut tour = Tour::load_from(path)?.unwrap();
    assert!(tour.round_id.is_none() && tour.visited(size).is_empty());
    let stale = path.with_extension(format!("{}.part", std::process::id()));
    fs::write(&stale, b"interrupted")?;
    tour.round_id = Some("27".into());
    tour.checkpoint(size, &[(800, 320), (818, 320)])?;
    tour.save_to(path)?;
    assert_eq!(fs::read(stale)?, b"interrupted");
    assert_eq!(Tour::load_from(path)?, Some(tour.clone()));
    let saved = fs::read(path)?;
    let tmp = Tour::pending_path(path);
    fs::write(&tmp, b"busy")?;
    let mut next = tour.clone();
    next.advance(false, false)?;
    assert!(next.save_to(path).is_err());
    assert_eq!(fs::read(path)?, saved);
    assert_eq!(fs::read(&tmp)?, b"busy");
    fs::remove_file(&tmp)?;
    let mut broken = tour;
    broken.room = 5;
    assert!(broken.save_to(path).is_err());
    assert_eq!(fs::read(path)?, saved);
    next.save_to(path)?;
    let reopened = Tour::load_from(path)?.unwrap();
    assert_eq!((reopened.room, reopened.channel), (4, 12));
    assert!(reopened.visited(size).is_empty());
    assert!(!tmp.try_exists()?);
    Ok(())
}
#[test]
fn disk_resume_keeps_both_scan_directions_deferred_and_return_boundaries() -> Result<()> {
    let mut tour = Tour::default();
    let mut order = Vec::new();
    let size = (1920, 1080);
    // One occupied channel, one refused, then three empty channels at each end.
    for (empty, unavailable) in [(false, false), (false, true)]
        .into_iter()
        .chain([(true, false); 6])
    {
        order.push(tour.channel);
        if !empty && !unavailable {
            tour.checkpoint(size, &[(333, 220)])?;
            assert_eq!(tour.test_restart()?.visited(size), [(333, 220)]);
        }
        tour.advance(empty, unavailable)?;
        tour = tour.test_restart()?;
        assert!(tour.visited(size).is_empty());
    }
    assert_eq!(order, [1, 2, 3, 4, 5, 40, 39, 38]);
    assert!(tour.deferred() && tour.channel == 2);
    tour.checkpoint(size, &[(340, 220)])?;
    tour = tour.test_restart()?;
    assert_eq!(tour.visited(size), [(340, 220)]);
    tour.advance(false, false)?;
    tour = tour.test_restart()?;
    assert!(tour.returning && tour.channel == 1 && tour.visited(size).is_empty());
    tour.advance(false, true)?;
    tour = tour.test_restart()?;
    assert!(tour.returning && tour.channel == 2);
    tour.depart(1);
    let next = tour.test_restart()?;
    assert_eq!((next.room, next.channel, next.cycle), (2, 1, 1));
    let snapshot = Snapshot::isolated()?;
    tour.complete = true;
    tour.save_to(&snapshot.0)?;
    assert!(Tour::load_from(&snapshot.0)?.is_none());
    Ok(())
}
#[test]
fn saved_click_distance_respects_viewport_and_original_strict_boundaries() {
    let p = (350, 250);
    assert_eq!(visit_distance((1920, 1080), p, p), Some(0));
    assert!(visit_distance((1920, 1080), p, (374, 275)).is_some());
    assert!(visit_distance((1920, 1080), p, (375, 250)).is_none());
    assert!(visit_distance((1920, 1080), p, (350, 276)).is_none());
    assert!(visit_distance((1366, 768), p, (371, 250)).is_none());
    assert!(visit_distance((1024, 600), p, (372, 250)).is_none());
    assert!(visit_distance((3840, 2160), p, (398, 300)).is_some());
    assert!(visit_distance((3840, 2160), p, (400, 250)).is_none());
    assert!(visit_distance((0, 0), p, p).is_none());
    assert!(visit_distance((8192, 4320), p, (i32::MIN, i32::MAX)).is_none());
}
#[test]
fn visits_are_scoped_and_old_checkpoints_still_load() -> Result<()> {
    let mut old = serde_json::to_value(Tour::default())?;
    old.as_object_mut().unwrap().remove("round_id");
    let mut t: Tour = serde_json::from_value(old)?;
    assert!(t.valid() && t.round_id.is_none());
    let size = (1920, 1080);
    let points = [(300, 220), (400, 320)];
    t.checkpoint(size, &points)?;
    let mut restored: Tour = serde_json::from_value(serde_json::to_value(t)?)?;
    assert!(restored.valid());
    assert_eq!(restored.visited(size), points);
    assert!(restored.visited((1366, 768)).is_empty());
    restored.checkpoint((2560, 1440), &[(2400, 1200)])?;
    assert!(restored.valid());
    assert_eq!(restored.visited((2560, 1440)), [(2400, 1200)]);
    restored.checkpoint(size, &points)?;
    restored.room = 2;
    assert!(restored.visited(size).is_empty());
    restored.room = 1;
    restored.advance(false, false)?;
    assert!(restored.visited(size).is_empty());
    assert!(restored.valid());
    Ok(())
}
#[test]
fn complete_and_empty_cycles() {
    for empty in [true, false] {
        let mut t = Tour::default();
        for room in 1..=20 {
            assert_eq!(room, t.room);
            let mut seen = vec![];
            while !t.returning {
                seen.push(t.channel);
                t.advance(empty, false).unwrap();
                assert!(t.valid());
            }
            assert_eq!(
                seen,
                if empty {
                    vec![1, 2, 3, 40, 39, 38]
                } else {
                    (1..=40).collect()
                }
            );
            t.depart(1)
        }
        assert!(t.complete);
        assert_eq!(t.room, 1);
    }
}
#[test]
fn deferred_failures_retry_without_becoming_empty_or_completing_early() -> Result<()> {
    let mut t = Tour::default();
    for _ in 0..3 {
        t.advance(false, true)?;
    }
    for _ in 0..6 {
        t.advance(true, false)?;
    }
    for channel in 1..=3 {
        for _ in 0..2 {
            t.advance(true, true)?;
            assert_eq!(t.channel, channel);
            assert!(t.retry && !t.returning);
            assert_eq!(t.empty, 0);
        }
        assert_eq!(t.advance(false, true).is_err(), channel == 3);
    }
    Ok(())
}
#[test]
fn deferred_return_and_resume() {
    let mut t = Tour::default();
    t.advance(false, true).unwrap();
    for _ in 0..6 {
        t.advance(true, false).unwrap()
    }
    assert_eq!(t.channel, 1);
    assert!(t.retry);
    let mut restored: Tour = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
    assert_eq!(t, restored);
    restored.advance(false, false).unwrap();
    assert!(restored.returning);
    for _ in 1..6 {
        restored.advance(false, true).unwrap()
    }
    assert!(restored.advance(false, true).is_err())
}
