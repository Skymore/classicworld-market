use crate::{
    business::{self, short, State, Stats},
    Result,
};
use flate2::bufread::MultiGzDecoder;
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
// The input is untrusted. Use a sentinel above the four-bit range and
// aggregate validation without branching on each individual nibble.
const HEX: [u8; 256] = {
    let mut out = [255; 256];
    let mut i = 0;
    while i < 16 {
        if i < 10 {
            out[48 + i] = i as u8
        } else {
            out[55 + i] = i as u8;
            out[87 + i] = i as u8
        }
        i += 1
    }
    out
};
fn unhex(s: &[u8], out: &mut Vec<u8>) -> bool {
    if !s.len().is_multiple_of(2) {
        return false;
    }
    out.resize(s.len() / 2, 0);
    let mut bad = 0;
    for (pair, byte) in s.as_chunks::<2>().0.iter().zip(out.iter_mut()) {
        let a = HEX[usize::from(pair[0])];
        let b = HEX[usize::from(pair[1])];
        bad |= a | b;
        *byte = a << 4 | b;
    }
    bad <= 15
}
#[test]
fn all_hex_bytes_match_reference() {
    let mut v = Vec::new();
    assert!(!unhex(b"0", &mut v));
    for pair in (0..=u16::MAX).map(u16::to_le_bytes) {
        let expected = hex::decode(pair);
        assert_eq!(unhex(&pair, &mut v), expected.is_ok());
        if let Ok(bytes) = expected {
            assert_eq!(bytes, v)
        }
    }
}
type States = HashMap<String, (f64, State)>;
#[test]
fn local_chart_and_totals_parity() -> Result<()> {
    let Some(file) = std::env::var_os("CW_REPLAY_SAMPLES") else {
        return Ok(());
    };
    let files: Vec<std::path::PathBuf> = serde_json::from_reader(File::open(file)?)?;
    assert!(!files.is_empty());
    let mut full = Stats::default();
    let mut compact = Stats::totals();
    for stats in [&mut full, &mut compact] {
        run_files(&files, stats, &mut |_| true, None)?;
        assert!(stats.frames > 0 && stats.invalid_uploads == 0);
    }
    assert!(!full.runs.is_empty());
    assert_eq!(full.runs.len(), compact.runs.len());
    assert_eq!(full.segments.len(), compact.segments.len());
    let book = crate::prices::Book::default();
    for (a, b) in full.runs.iter().zip(&compact.runs) {
        let row = crate::details::row(a, &full, &book, "ended", None, a.last);
        assert_eq!(row["exp"], b.net_exp());
        assert_eq!(row["mesos"], b.mesos);
        assert_eq!(row["kills"], b.kills);
        assert_eq!(row["active_seconds"], b.active);
        assert_eq!(a.loot, b.loot);
        assert_eq!(a.consumption, b.consumption);
        assert_eq!(a.pet_uses, b.pet_uses);
        assert_eq!(a.combat.damage, b.combat.damage);
    }
    eprintln!(
        "Detailed and compact replay agree on {} runs from {} frames",
        full.runs.len(),
        full.frames
    );
    Ok(())
}
pub fn run_files(
    paths: &[std::path::PathBuf],
    stats: &mut Stats,
    progress: &mut impl FnMut(String) -> bool,
    mut index: Option<&mut crate::repair::Index>,
) -> Result<()> {
    let mut states = States::new();
    stats.ledgers.clear();
    let mut last = 0.;
    let mut tick = 0.;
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
            Box::new(MultiGzDecoder::new(BufReader::with_capacity(
                128 * 1024,
                file,
            )))
        } else {
            Box::new(file)
        };
        let mut reader = BufReader::with_capacity(64 * 1024, input);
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
            if !unhex(h.as_bytes(), &mut d) {
                stats.rejected += 1;
                if let Some(ix) = &mut index {
                    ix.gap(last, 4);
                }
                continue;
            };
            if stats.saved_clock && r.t - tick >= 5. {
                stats.tick(r.t);
                tick = r.t;
            }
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
