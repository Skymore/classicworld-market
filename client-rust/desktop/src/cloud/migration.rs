//! Only a first import from the old collector may exchange its anonymous
//! identity for a device session. A logout or explicit login cancels this
//! one-time operation, even if the network is down or the app restarts.
use super::{Client, Record, MIGRATE};
use crate::{identity, Result};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    time::{Duration, Instant},
};

const FILE: &str = "device-upgrade.pending";
const SALT: &[u8] = b"OneBanana/pending-device-upgrade/1";
pub(super) struct Retry {
    at: Instant,
    delay: u64,
}
impl Client {
    pub(super) fn cancel_import(&mut self) -> Result<()> {
        self.migration = None;
        match fs::remove_file(self.home.join(FILE)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
    pub(super) fn inherit(&mut self, old: &Path) -> Result<()> {
        if self.record.is_some() || Record::read(&self.home)?.is_some() {
            return self.cancel_import();
        }
        let marker = self.home.join(FILE);
        if identity::inherit(&self.home, old)? {
            if let Some(record) = Record::read(old)? {
                if Record::read(&self.home)?.is_none() {
                    record.save(&self.home)?;
                    self.record = Some(record);
                }
                return self.cancel_import();
            }
            let member = identity::load(&self.home.join("member.json"))?;
            let proof = identity::protect_bytes(&Sha256::digest(member.as_bytes()), true, SALT)?;
            let mut file = fs::File::create_new(&marker)?;
            file.write_all(&proof)?;
            file.sync_all()?;
        }
        if marker.try_exists()? {
            let now = Instant::now();
            self.migration = Some(Retry { at: now, delay: 10 });
            self.retry_import(now)?;
        }
        Ok(())
    }
    pub(super) fn retry_import(&mut self, now: Instant) -> Result<()> {
        if self.migration.as_ref().is_none_or(|r| now < r.at) {
            return Ok(());
        }
        let mut retry = self.migration.take().unwrap();
        if self.record.is_some() || self.login.is_some() || Record::read(&self.home)?.is_some() {
            return self.cancel_import();
        }
        let mut proof = vec![];
        fs::File::open(self.home.join(FILE))?
            .take(4097)
            .read_to_end(&mut proof)?;
        let member = identity::load(&self.home.join("member.json"))?;
        let expected = Sha256::digest(member.as_bytes());
        if !identity::protect_bytes(&proof, false, SALT)
            .is_ok_and(|p| p.as_slice() == &expected[..])
        {
            return self.cancel_import();
        }
        match (self.send)(MIGRATE, Some(&member), Some(json!({}))) {
            Ok(body) => {
                let record = Record::parse(body)?;
                if Record::read(&self.home)?.is_none() {
                    record.save(&self.home)?;
                    self.record = Some(record);
                }
                self.cancel_import()
            }
            Err(e) => {
                if let Some(wait) = crate::sync::retry_delay(e.as_ref(), retry.delay) {
                    retry.at = now + Duration::from_secs(wait);
                    retry.delay = (retry.delay * 2).min(300);
                    self.migration = Some(retry);
                    Ok(())
                } else {
                    self.cancel_import()
                }
            }
        }
    }
}
