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
    pub returning: bool,
    pub complete: bool,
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
            returning: false,
            complete: false,
        }
    }
}
impl Tour {
    fn path() -> Result<std::path::PathBuf> {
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
        if self.returning {
            if !unavailable || self.channel >= 6 {
                return Err("无法确认返程频道".into());
            }
            self.channel += 1;
            return Ok(());
        }
        if unavailable {
            self.refused += 1;
            if self.refused >= 6 {
                return Err("连续 6 次拒绝换线，已停止".into());
            }
            if self.retry {
                return Err("补扫频道仍不可用，保留进度".into());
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
