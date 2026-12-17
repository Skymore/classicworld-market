//! One-shot decoder checkpoints across a clean restart or update. Kept
//! outside the outbox and sealed for this Windows user. Never store raw
//! packets, addresses, inventory, input or actions in this file.
use super::{Connection, Flow, Result, Session};
use crate::{
    identity::{protect_snapshot, SNAPSHOT_LIMIT},
    wire::Cursor,
};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Write},
    os::windows::fs::MetadataExt,
    path::Path,
};

const RESUME_SALT: &[u8] = b"OneBanana/native-resume/1";
const MAX_FLOWS: usize = 64;
const MAX_DECODED: usize = 32768 * MAX_FLOWS;
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResumePoint {
    saved: f64,
    owner: String,
    cursor: Cursor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<Role>,
}
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Role {
    #[serde(default)]
    partial: bool,
    actor: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stream: Option<String>,
    name: Option<String>,
    level: u8,
    job: Option<u16>,
    location: Option<(u8, u32)>,
    experience: Option<u64>,
    balance: Option<u64>,
}
impl Role {
    pub(super) fn checkpoint(session: &Session, stats: &super::Stats) -> Option<Self> {
        let mut role = Self::snapshot(&session.state, stats)?;
        // A restart can keep a local stream ID, never a pending action.
        if !session.name.is_empty()
            && session.name.len() <= 128
            && session
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
        {
            role.stream = Some(session.name.clone());
        }
        if !session.wire.at_boundary() {
            role.partial = true;
            role.location = None;
            role.experience = None;
            role.balance = None;
        }
        Some(role)
    }
    pub(crate) fn snapshot(state: &super::State, stats: &super::Stats) -> Option<Self> {
        if state.generation == 0 || state.retired(stats) {
            return None;
        }
        Some(Self {
            actor: state.actor.filter(|&id| id > 0)?,
            stream: None,
            partial: false,
            name: state.name.clone(),
            level: state.level,
            job: state.job,
            location: state.location,
            experience: state.experience,
            balance: state.balance,
        })
    }
    pub(crate) fn apply(
        self,
        st: &mut super::State,
        stats: &mut super::Stats,
        time: f64,
        first: &[u8],
        continuous: bool,
    ) -> bool {
        if self.actor == 0
            || st.actor.is_some()
            || (crate::business::market::is_channel_entry(first)
                && crate::business::word(first, 158) != self.actor)
        {
            return false;
        }
        st.actor = Some(self.actor);
        st.name = self.name;
        st.level = self.level;
        st.job = self.job;
        if continuous {
            st.location = self.location;
            st.experience = self.experience;
            st.balance = self.balance;
        }
        st.resume_actor(stats, time);
        !st.retired(stats)
    }
}
impl Session {
    // Return the previous recording key only if a verified stream changed
    // names due to missing frames. Replay must drop its old balances too.
    pub(super) fn bind_role(
        &mut self,
        stats: &mut super::Stats,
        time: f64,
        first: &[u8],
    ) -> Option<String> {
        let mut role = self.pending_role.take()?;
        // Ownership and a valid DPAPI blob are necessary but insufficient.
        let continuous = self.wire.take_resume_link()? && !role.partial;
        let stream = role.stream.take()?;
        if !role.apply(&mut self.state, stats, time, first, continuous) {
            return None;
        }
        if !continuous {
            return Some(stream);
        }
        self.name = stream;
        None
    }
}
fn owner_key(pid: u32, flow: &Flow) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(format!("{pid}/{flow:?}")))
}

pub(super) fn save(
    path: &Path,
    entries: impl Iterator<Item = (u32, Flow, Cursor, Option<Role>)>,
    time: f64,
) -> Result<()> {
    let mut owners = HashSet::new();
    let mut points = Vec::new();
    for (pid, flow, cursor, role) in entries {
        let owner = owner_key(pid, &flow);
        if pid == 0 || points.len() >= MAX_FLOWS || !owners.insert(owner.clone()) {
            return Err("恢复连接信息无效".into());
        }
        points.push(ResumePoint {
            saved: time,
            owner,
            cursor,
            role,
        });
    }
    if points.is_empty() {
        return Ok(());
    }
    let mut zip = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    // Preserve the previous representation for a single flow.
    if points.len() == 1 {
        serde_json::to_writer(&mut zip, &points[0])?;
    } else {
        serde_json::to_writer(&mut zip, &points)?;
    }
    let encrypted = protect_snapshot(&zip.finish()?, true, RESUME_SALT)?;
    let mut output = fs::File::create_new(path)?;
    output.write_all(&encrypted)?;
    Ok(())
}

pub(super) fn take(path: &Path, time: f64) -> Option<Vec<ResumePoint>> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.file_attributes() & 0x400 != 0 {
        return None;
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .ok()?
        .take((SNAPSHOT_LIMIT + 1) as u64)
        .read_to_end(&mut data)
        .ok()?;
    fs::remove_file(path).ok()?;
    let sealed = protect_snapshot(&data, false, RESUME_SALT).ok()?;
    let mut decoded = Vec::new();
    flate2::read::ZlibDecoder::new(&sealed[..])
        .take((MAX_DECODED + 1) as u64)
        .read_to_end(&mut decoded)
        .ok()?;
    if decoded.len() > MAX_DECODED {
        return None;
    }
    let points: Vec<ResumePoint> = match decoded.first()? {
        b'{' => vec![serde_json::from_slice(&decoded).ok()?],
        b'[' => serde_json::from_slice(&decoded).ok()?,
        _ => return None,
    };
    let first = points.first()?;
    let mut keys = HashSet::new();
    if points.len() > MAX_FLOWS
        || !(0.0..=300.).contains(&(time - first.saved))
        || points
            .iter()
            .any(|p| p.saved != first.saved || !keys.insert(&p.owner))
    {
        return None;
    }
    Some(points)
}

pub(super) fn restore(
    points: Vec<ResumePoint>,
    pids: &HashSet<u32>,
    by_pid: &HashMap<Flow, u32>,
    time: f64,
) -> Vec<(Flow, Session)> {
    let owners = by_pid
        .iter()
        .filter(|(_, pid)| **pid != 0 && pids.contains(*pid))
        .map(|(flow, pid)| (owner_key(*pid, flow), (*flow, *pid)))
        .collect::<HashMap<_, _>>();
    points
        .into_iter()
        .enumerate()
        .filter_map(|(index, point)| {
            if !(0.0..=300.).contains(&(time - point.saved)) {
                return None;
            }
            let &(flow, pid) = owners.get(&point.owner)?;
            Some((
                flow,
                Session {
                    pid,
                    wire: Connection::resume(point.cursor)?,
                    pending_role: point.role,
                    name: format!("resume-{time:.6}-{index}"),
                    ..Default::default()
                },
            ))
        })
        .collect()
}
#[cfg(test)]
mod tests;
