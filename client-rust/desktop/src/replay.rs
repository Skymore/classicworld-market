use crate::{
    business::{self, short, State, Stats},
    Result,
};
use flate2::read::MultiGzDecoder;
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
};
#[derive(Deserialize)]
struct Row<'a> {
    t: f64,
    s: Option<&'a str>,
    h: Option<&'a str>,
    c: Option<u8>,
    i: Option<u16>,
    n: Option<usize>,
    a: Option<&'a str>,
}
pub fn run(path: &Path, stats: &mut Stats) -> Result<()> {
    run_with_progress(path, stats, |_| true)
}
pub fn run_with_progress(
    path: &Path,
    stats: &mut Stats,
    mut progress: impl FnMut(String) -> bool,
) -> Result<()> {
    run_files(&[path.to_owned()], stats, &mut progress, None)
}
type States = HashMap<String, (f64, State)>;
pub fn run_files(
    paths: &[std::path::PathBuf],
    stats: &mut Stats,
    progress: &mut impl FnMut(String) -> bool,
    mut index: Option<&mut crate::repair::Index>,
) -> Result<()> {
    let mut states = States::new();
    stats.ledgers.clear();
    let mut last = 0.;
    for (i, path) in paths.iter().enumerate() {
        if !progress(format!(
            "重算第 {} / {} 份录像    已读 {} 帧",
            i + 1,
            paths.len(),
            stats.frames
        )) {
            return Err("已取消".into());
        }
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let file = file.take(size);
        let input: Box<dyn Read> = if path.extension().is_some_and(|e| e == "gz") {
            Box::new(MultiGzDecoder::new(BufReader::new(file)))
        } else {
            Box::new(file)
        };
        let mut reader = BufReader::new(input);
        let mut line = Vec::new();
        let mut d = Vec::new();

        loop {
            if stats.frames.is_multiple_of(8192) && !progress(stats.summary()) {
                return Err("已停止重算".into());
            }
            line.clear();
            let n = (&mut reader)
                .take(1024 * 1024)
                .read_until(b'\n', &mut line)?;
            if n == 0 {
                break;
            }
            if n >= 1024 * 1024 {
                // A corrupt line must not poison following complete runs. Never
                // grow the buffer or attempt resynchronization inside a row.
                if !line.ends_with(b"\n") {
                    reader.skip_until(b'\n')?;
                }
                stats.rejected += 1;
                if let Some(ix) = &mut index {
                    ix.gap(last, 0);
                }
                continue;
            }
            if !line.ends_with(b"\n") {
                stats.rejected += 1;
                if let Some(ix) = &mut index {
                    ix.gap(last, 1);
                }
                break;
            }
            let Ok(r) = serde_json::from_slice::<Row>(&line) else {
                stats.rejected += 1;
                if let Some(ix) = &mut index {
                    ix.gap(last, 2);
                }
                continue;
            };
            if let Some(ix) = &mut index {
                ix.advance(stats, r.t);
            }
            last = r.t;
            if let Some(a) = r.a {
                stats.control(a, r.t);
                stats.commands += 1;
                continue;
            }
            let (Some(name), Some(h)) = (r.s, r.h) else {
                continue;
            };
            if name.len() > 128 || h.len() > 131070 || h.len() < 4 {
                stats.rejected += 1;
                if let Some(ix) = &mut index {
                    ix.gap(last, 3);
                }
                continue;
            }
            d.resize(h.len() / 2, 0);
            if hex::decode_to_slice(h, &mut d).is_err() {
                stats.rejected += 1;
                if let Some(ix) = &mut index {
                    ix.gap(last, 4);
                }
                continue;
            };
            // Recordings can span hundreds of channel switches. Keep only the
            // most recently active connection states, never the whole file.
            if states.len() >= 128 && !states.contains_key(name) {
                if let Some(oldest) = states
                    .iter()
                    .min_by(|a, b| (a.1).0.total_cmp(&(b.1).0))
                    .map(|(k, _)| k.clone())
                {
                    states.remove(&oldest);
                }
            }
            let entry = if states.contains_key(name) {
                states.get_mut(name).unwrap()
            } else {
                states.entry(name.to_owned()).or_default()
            };
            entry.0 = r.t;
            let st = &mut entry.1;
            let s = &mut *stats;
            let version = r.n.unwrap_or_default();
            if r.c.unwrap_or(0) != 0 {
                st.client(
                    s,
                    r.t,
                    r.i.map(|v| business::normalize(v, r.t, version, true)),
                    &d,
                );
            } else {
                let op = business::normalize(short(&d, 0), r.t, version, false);
                d[..2].copy_from_slice(&op.to_le_bytes());
                if let Some(ix) = &mut index {
                    if matches!(op, 0x1a6 | 0x1a9) && d.len() >= 512 {
                        ix.snapshot(name, &d)
                    }
                }
                if let Some(v) = st.server(s, name, r.t, &d) {
                    if market_core::protocol::validate(&v, r.t).is_err() {
                        s.invalid_uploads += 1;
                    }
                }
            }
            if let Some(ix) = &mut index {
                ix.observe(name, st, r.t)
            }
        }
    }
    stats.control("end", last);
    stats.runs.sort_by(|a, b| a.start.total_cmp(&b.start));
    Ok(())
}
