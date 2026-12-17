//! Pure room/channel scheduling. A refused switch is never evidence of an
//! empty channel. Checkpoints only describe the next unit of work.
use crate::Result;
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, fs};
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
        if crate::settings::current().scan_resume && path.try_exists()? {
            let t: Self = serde_json::from_value(crate::sync::read(&path)?)?;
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
        let path = Self::path()?;
        let tmp = path.with_extension(format!("{}.part", std::process::id()));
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
