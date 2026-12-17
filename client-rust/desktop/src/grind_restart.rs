//! Optional local metadata that must never enter the public summary format.
//! An interrupted client resumes only already identified characters. The
//! wire cursor and local game input state are deliberately independent.
use crate::{
    business::Stats,
    ledger::{Ledger, Segment},
    party::Team,
    Result,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    io::{Read, Write},
};
const ENTROPY: &[u8] = b"OneBanana/grind-runs/1";
const LIMIT: usize = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Details {
    actor: Option<u32>,
    name: Option<String>,
    team: Team,
    start: f64,
}
#[derive(Serialize, Deserialize)]
pub struct Resume {
    pub(crate) saved: f64,
    completed: usize,
    queued: usize,
    ledgers: BTreeMap<u32, Ledger>,
}
#[derive(Serialize, Deserialize)]
struct Local {
    details: Vec<Details>,
    resume: Option<Resume>,
}
impl Resume {
    pub fn prepare(stats: &mut Stats, t: f64, queued: usize) -> Option<Self> {
        let mut ledgers = BTreeMap::new();
        for (&owner, l) in &mut stats.ledgers {
            if l.pending_parts().is_empty() {
                continue;
            }
            // Unknown owners receive a provisional end in the checkpoint.
            // They cannot be resumed by matching a PID or window title.
            let Ok(owner) = u32::try_from(owner) else {
                continue;
            };
            l.prepare_restart(&mut stats.segments, t);
            ledgers.insert(owner, l.clone());
        }
        if ledgers.is_empty() {
            return None;
        }
        Some(Self {
            saved: t,
            completed: stats.runs.len(),
            queued: if stats.rules.upload && crate::settings::current().upload {
                queued.min(stats.runs.len())
            } else {
                stats.runs.len()
            },
            ledgers,
        })
    }
    pub fn restore(self, stats: &mut Stats, now: f64) -> Option<(usize, usize)> {
        if self.queued > self.completed
            || self.completed > stats.runs.len()
            || self.ledgers.is_empty()
            || !(0.0..=f64::from(stats.rules.end_after_seconds)).contains(&(now - self.saved))
        {
            return None;
        }
        let mut used = HashSet::new();
        for (&actor, l) in &self.ledgers {
            for &n in l.pending_parts() {
                if !used.insert(n) || stats.segments.get(n)?.actor != Some(actor) {
                    return None;
                }
            }
        }
        stats.ledgers = self
            .ledgers
            .into_iter()
            .map(|(id, ledger)| (id.into(), ledger))
            .collect();
        // Provisional runs with unknown owners cannot be joined safely.
        // Keep their closed records, while known owners continue in place.
        let mut tail = stats.runs.split_off(self.completed);
        tail.retain(|run| run.actor.is_none());
        stats.runs.extend(tail);
        Some((stats.runs.len(), self.queued))
    }
}
fn segments(s: &Stats) -> impl Iterator<Item = &Segment> {
    s.segments.iter().chain(&s.runs)
}
pub fn seal(s: &Stats, resume: Option<Resume>) -> Result<Option<String>> {
    if resume.is_none() && !segments(s).any(|seg| seg.actor.is_some() || seg.name.is_some()) {
        return Ok(None);
    }
    let local = Local {
        details: segments(s)
            .map(|seg| Details {
                actor: seg.actor,
                name: seg.name.clone(),
                team: seg.team.clone(),
                start: seg.start,
            })
            .collect(),
        resume,
    };
    let raw = serde_json::to_vec(&local)?;
    if raw.len() > LIMIT {
        return Err("本机场次信息超限".into());
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    z.write_all(&raw)?;
    Ok(Some(STANDARD.encode(crate::identity::protect_snapshot(
        &z.finish()?,
        true,
        ENTROPY,
    )?)))
}
pub fn open(s: &mut Stats, encoded: &str) -> Result<Option<Resume>> {
    if encoded.len() > crate::identity::SNAPSHOT_LIMIT * 2 {
        return Err("本机场次过大".into());
    }
    let sealed = crate::identity::protect_snapshot(&STANDARD.decode(encoded)?, false, ENTROPY)?;
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(&sealed[..])
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut raw)?;
    if raw.len() > LIMIT {
        return Err("本机场次信息超限".into());
    }
    let local: Local = serde_json::from_slice(&raw)?;
    if local.details.len() != s.segments.len() + s.runs.len()
        || segments(s)
            .zip(&local.details)
            .any(|(seg, id)| seg.start.to_bits() != id.start.to_bits())
    {
        return Err("本机场次不匹配".into());
    }
    for (seg, id) in s.segments.iter_mut().chain(&mut s.runs).zip(local.details) {
        seg.actor = id.actor;
        seg.name = id.name;
        seg.team = id.team;
    }
    Ok(local.resume)
}
#[test]
fn local_details_never_attach_to_another_session() -> Result<()> {
    let mut s = Stats::default();
    s.segments.push(Segment {
        actor: Some(996611),
        name: Some("local-only".into()),
        start: 100.00001,
        ..Default::default()
    });
    let seal = seal(&s, None)?.unwrap();
    let raw = serde_json::to_string(&s)?;
    assert!(!raw.contains("local-only") && !raw.contains("996611"));
    let mut copy: Stats = serde_json::from_str(&raw)?;
    copy.segments[0].start = 100.;
    assert!(open(&mut copy, &seal).is_err());
    assert!(copy.segments[0].actor.is_none());
    copy.segments[0].start = s.segments[0].start;
    assert!(open(&mut copy, &seal[4..]).is_err());
    open(&mut copy, &seal)?;
    assert_eq!(copy.segments[0].name.as_deref(), Some("local-only"));
    Ok(())
}
