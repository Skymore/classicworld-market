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
    previous: Option<&'a str>,
}
// Fast path only for the canonical server records emitted by the old
// JSONL recorder. No general-purpose JSON shortcuts: any different spacing,
// escapes, extra fields, commands, client metadata or bad hex fall back to
// serde_json, retaining the same error classification and line boundaries.
fn recorded_server<'a>(line: &'a [u8], out: &mut Vec<u8>) -> Option<Row<'a>> {
    let line = line.strip_suffix(b"\n")?;
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let raw = line.strip_prefix(b"{\"t\": ")?;
    if raw.get(10) != Some(&b'.') || raw[0] == b'0' {
        return None;
    }
    let mut millis = 0u64;
    for &c in &raw[..10] {
        if !c.is_ascii_digit() {
            return None;
        }
        millis = millis * 10 + u64::from(c - b'0');
    }
    let mut end = 11;
    for _ in 0..3 {
        millis *= 10;
        let &c = raw.get(end)?;
        if c.is_ascii_digit() {
            millis += u64::from(c - b'0');
            end += 1
        }
    }
    if end == 11 {
        return None;
    }
    let raw = raw[end..].strip_prefix(b", \"s\": \"")?;
    let s = raw.get(..12)?;
    if !s.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let body = raw[12..]
        .strip_prefix(b"\", \"h\": \"")?
        .strip_suffix(b"}")?;
    let (hex, n) = if let Some(h) = body.strip_suffix(b"\"") {
        (h, None)
    } else {
        let (&digit, other) = body.split_last()?;
        if !digit.is_ascii_digit() {
            return None;
        }
        (
            other.strip_suffix(b"\", \"n\": ")?,
            Some(usize::from(digit - b'0')),
        )
    };
    if !(4..=131070).contains(&hex.len()) || !unhex(hex, out) {
        return None;
    }
    // The numerator is an exact integer below 10^13. A single correctly
    // rounded division reproduces the original decimal timestamp.
    Some(Row {
        t: millis as f64 / 1000.,
        s: Some(std::str::from_utf8(s).ok()?),
        h: Some(std::str::from_utf8(hex).ok()?),
        n,
        c: None,
        i: None,
        a: None,
        previous: None,
    })
}
#[test]
fn canonical_server_is_identical_to_json() {
    let mut buf = vec![];
    for t in [
        "1000000000.0",
        "1780000000.1",
        "1780000000.01",
        "1780000000.073",
        "9999999999.999",
    ] {
        for suffix in ["}\n", ", \"n\": 3}\r\n"] {
            let line = format!("{{\"t\": {t}, \"s\": \"abcdef123456\", \"h\": \"00ffA1\"{suffix}");
            let row = recorded_server(line.as_bytes(), &mut buf).unwrap();
            let old: Row = serde_json::from_str(&line).unwrap();
            assert_eq!(old.t.to_bits(), row.t.to_bits());
            assert_eq!((old.s, old.h, old.n), (row.s, row.h, row.n));
            assert_eq!(buf, [0, 255, 161]);
            for i in 0..line.len() {
                let mut b = line.as_bytes().to_vec();
                b[i] = 0;
                assert!(recorded_server(&b, &mut buf).is_none())
            }
        }
    }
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
// Consecutive frames normally share one connection. Cache its stable slot
// rather than hashing a long session name two or three times per packet.
#[derive(Default)]
struct Sessions {
    names: HashMap<String, usize>,
    slots: Vec<(f64, State)>,
    last: Option<(String, usize)>,
}
impl Sessions {
    fn state(&mut self, name: &str, t: f64) -> &mut State {
        let slot = match &self.last {
            Some((last, i)) if last == name => *i,
            _ => {
                let i = if let Some(&i) = self.names.get(name) {
                    i
                } else {
                    let i = if self.slots.len() < 128 {
                        self.slots.push((t, State::default()));
                        self.slots.len() - 1
                    } else {
                        let (old, &i) = self
                            .names
                            .iter()
                            .min_by(|a, b| self.slots[*a.1].0.total_cmp(&self.slots[*b.1].0))
                            .unwrap();
                        let old = old.clone();
                        self.names.remove(&old);
                        self.slots[i] = (t, State::default());
                        i
                    };
                    self.names.insert(name.to_owned(), i);
                    i
                };
                let (last, slot) = self.last.get_or_insert_with(Default::default);
                last.clear();
                last.push_str(name);
                *slot = i;
                i
            }
        };
        let entry = &mut self.slots[slot];
        entry.0 = t;
        &mut entry.1
    }
}
#[test]
fn evicted_session_cannot_leak_state() {
    let mut sessions = Sessions::default();
    for t in 0..128 {
        sessions.state(&t.to_string(), f64::from(t)).actor = Some(t);
    }
    assert_eq!(sessions.state("0", 129.).actor, Some(0));
    assert!(sessions.state("new", 130.).actor.is_none());
    assert_eq!(sessions.state("0", 131.).actor, Some(0));
    assert!(sessions.state("1", 132.).actor.is_none());
    assert_eq!(sessions.slots.len(), 128);
}

#[test]
fn local_chart_and_totals_parity() -> Result<()> {
    let Some(file) = std::env::var_os("CW_REPLAY_SAMPLES") else {
        return Ok(());
    };
    let files: Vec<std::path::PathBuf> = serde_json::from_reader(File::open(file)?)?;
    assert!(!files.is_empty());
    let mut full = Stats::configured();
    let mut compact = Stats::totals();
    for stats in [&mut full, &mut compact] {
        run_files(&files, stats, &mut |_| true, None)?;
        assert!(stats.frames > 0 && stats.invalid_uploads == 0);
    }
    assert!(!full.runs.is_empty());
    assert_eq!(full.rosters, compact.rosters);
    assert_eq!(full.roster_members, compact.roster_members);
    assert_eq!(full.shop_failures, compact.shop_failures);
    assert_eq!(full.shops, compact.shops);
    assert_eq!(full.owners, compact.owners);
    assert_eq!(full.rows, compact.rows);
    assert_eq!(full.price_sum, compact.price_sum);
    assert_eq!(full.stock_sum, compact.stock_sum);
    assert_eq!(full.bundle_sum, compact.bundle_sum);
    assert_eq!(full.runs.len(), compact.runs.len());
    assert_eq!(full.segments.len(), compact.segments.len());
    let book = crate::prices::Book::default();
    for (a, b) in full.runs.iter().zip(&compact.runs) {
        let row = crate::details::row(a, &full, &book, "ended", None, a.last);
        assert_eq!(row["exp"], b.net_exp());
        assert_eq!(row["mesos"], b.mesos);
        assert_eq!(row["kills"], b.kills);
        // Tracker.summary rounds seconds for the UI. The full-precision
        // accounting clock must still agree between both replay paths.
        assert_eq!(a.active.to_bits(), b.active.to_bits());
        assert_eq!(row["active_seconds"], b.active.round_ties_even());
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
    index: Option<&mut crate::repair::Index>,
) -> Result<()> {
    run_observed(paths, stats, progress, index, |_, _, _| Ok(()))
}
fn run_observed(
    paths: &[std::path::PathBuf],
    stats: &mut Stats,
    progress: &mut impl FnMut(String) -> bool,
    mut index: Option<&mut crate::repair::Index>,
    mut observe: impl FnMut(&Stats, &Sessions, f64) -> Result<()>,
) -> Result<()> {
    let mut states = Sessions::default();
    let mut restarting = HashMap::<String, (crate::live::resume::Role, bool)>::new();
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
            let fast = recorded_server(&line, &mut d);
            let decoded = fast.is_some();
            let Some(r) = fast.or_else(|| serde_json::from_slice::<Row>(&line).ok()) else {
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
                if a == "restart" {
                    // Only a successfully resumed update emits this boundary.
                    // Preserve verified identities, not stale bags, keys,
                    // parties, anonymous streams or transient character state.
                    restarting.clear();
                    for (name, slot) in &states.names {
                        if let Some(role) =
                            crate::live::resume::Role::snapshot(&states.slots[*slot].1, stats)
                        {
                            restarting.insert(name.clone(), (role, true));
                        }
                    }
                    states = Sessions::default();
                    let pending = crate::grind_restart::Resume::prepare(stats, r.t, 0);
                    stats.control("end", r.t);
                    stats.ledgers.clear();
                    if let Some(open) = pending {
                        let _ = open.restore(stats, r.t);
                        // The live DPAPI snapshot excludes per-stream carry.
                        for ledger in stats.ledgers.values_mut() {
                            ledger.carry = Default::default();
                        }
                    }
                } else if a == "resume_gap" {
                    if let (Some(name), Some(previous)) = (r.s, r.previous) {
                        if !name.is_empty()
                            && name.len() <= 128
                            && !states.names.contains_key(name)
                            && !restarting.contains_key(name)
                        {
                            if let Some((role, _)) = restarting.remove(previous) {
                                restarting.insert(name.to_owned(), (role, false));
                            }
                        }
                    }
                } else if a == "disconnect" {
                    // Only the scoped marker emitted by Recorder::disconnect.
                    // Missing/evicted sessions must not create a replacement.
                    if let Some(&slot) = r.s.and_then(|name| states.names.get(name)) {
                        let state = std::mem::take(&mut states.slots[slot].1);
                        stats.disconnect(&state, r.t);
                    }
                } else {
                    stats.control(a, r.t);
                }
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
            if !decoded && !unhex(h.as_bytes(), &mut d) {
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
            observe(stats, &states, r.t)?;
            let st = states.state(name, r.t);
            st.assist.last_frame = r.t;
            let s = &mut *stats;
            let version = r.n.unwrap_or_default();
            let mut prior = None;
            if r.c.unwrap_or(0) != 0 {
                let action =
                    st.replay_action(&d, r.i.map(|v| business::normalize(v, r.t, version, true)));
                // Before r6 the client replay read the saved index verbatim.
                // Keep the old index only as evidence; always process the
                // correctly normalized request in the current ledger.
                s.unmarked_pet_request =
                    s.history_charts && version == 0 && r.i == Some(319) && action == Some(321);
                st.client(s, r.t, action, &d);
                s.unmarked_pet_request = false;
            } else {
                let op = business::normalize(short(&d, 0), r.t, version, false);
                d[..2].copy_from_slice(&op.to_le_bytes());
                if !restarting.is_empty() {
                    if let Some((role, continuous)) = restarting.remove(name) {
                        role.apply(st, s, r.t, &d, continuous);
                    }
                }
                if op == 0x32 {
                    st.replay_table(&d, r.t);
                }
                if let Some(ix) = &mut index {
                    if op == 0x7e {
                        prior = Some((st.level, st.experience, st.balance));
                    }
                    if matches!(op, 0x1a6 | 0x1a9) && d.len() >= 512 {
                        ix.snapshot(name, &d);
                        if st.actor.is_none() {
                            if let Some(actor) = ix.adoption(name, r.t) {
                                s.saved_reconnect(actor);
                            }
                        }
                    }
                }
                if let Some(v) = st.server(s, name, r.t, &d) {
                    if market_core::protocol::validate(&v, r.t).is_err() {
                        s.invalid_uploads += 1;
                    }
                }
            }
            if let Some(ix) = &mut index {
                ix.observe(name, st, r.t);
                if let Some((level, old, balance)) = prior {
                    let gain = old
                        .filter(|_| level == st.level)
                        .and_then(|x| st.experience?.checked_sub(x))
                        .unwrap_or_default();
                    let money = balance
                        .and_then(|x| st.balance?.checked_sub(x))
                        .unwrap_or_default();
                    if gain > 0 || money > 0 {
                        ix.record_changes(name, st, r.t, gain, money);
                    }
                }
            }
        }
    }
    stats.control("end", last);
    stats.runs.sort_by(|a, b| a.start.total_cmp(&b.start));
    Ok(())
}

// A wall-clock replay of an uninterrupted, opt-in private file list. The
// baseline uses identical packet times without a UI or recovery worker.
#[cfg(test)]
#[test]
#[ignore = "needs a local contiguous CW_REPLAY_SAMPLES list and real elapsed time"]
fn paced_desktop_replay() -> Result<()> {
    use std::time::{Duration, Instant};
    let manifest = std::env::var_os("CW_REPLAY_SAMPLES").ok_or("CW_REPLAY_SAMPLES missing")?;
    let files: Vec<std::path::PathBuf> = serde_json::from_reader(File::open(manifest)?)?;
    let dir = std::env::temp_dir().join(crate::account::random()?);
    let mut recovery = crate::history::Recovery::new(&dir, &dir.join("statistics"));
    let mut reference = Stats::configured();
    std::sync::Arc::make_mut(&mut reference.rules).upload = false;
    reference.saved_clock = true;
    let mut paced = reference.clone();
    assert!(!recovery.attach(&mut paced, crate::now())?);
    run_files(&files, &mut reference, &mut |_| true, None)?;
    assert!(reference.frames > 0);
    eprintln!("market shops={} rows={}", reference.shops, reference.rows);
    eprintln!(
        "baseline frames={} client={} runs={} rejected={}",
        reference.frames,
        reference.client,
        reference.runs.len(),
        reference.rejected
    );
    let mut first = None;
    let mut next = 0.;
    let mut check = 0.;
    let mut views = 0;
    let book = crate::prices::Book::load();
    let started = Instant::now();
    run_observed(
        &files,
        &mut paced,
        &mut |_| true,
        None,
        |stats, states, t| {
            if t < next {
                return Ok(());
            }
            let elapsed = t - *first.get_or_insert(t);
            next = t + 0.5;
            if let Some(wait) = Duration::from_secs_f64(elapsed).checked_sub(started.elapsed()) {
                std::thread::sleep(wait);
            }
            crate::desktop::publish(stats, &book, t, states.slots.iter().map(|(_, s)| s));
            let live = crate::desktop::grind_live().ok_or("missing live state")?;
            assert_eq!(live["frames"].as_u64(), Some(stats.frames));
            assert!(live["runs"].is_array());
            views += 1;
            recovery.poll(Instant::now(), stats, t);
            assert_eq!(recovery.errors(), 0);
            if elapsed >= check {
                eprintln!(
                    "elapsed={} frames={} client={} views={} completed={} errors={}",
                    started.elapsed().as_secs(),
                    stats.frames,
                    stats.client,
                    views,
                    stats.runs.len(),
                    recovery.errors()
                );
                check = elapsed + 300.;
            }
            Ok(())
        },
    )?;
    recovery.flush(&paced)?;
    let path = crate::history::save(&dir, &paced, &[])?;
    assert_eq!(recovery.complete(), 0);
    let reread = crate::history::stats(&path)?;
    let result = |s: &Stats| {
        serde_json::json!({
            "frames":s.frames,"client":s.client,"rejected":s.rejected,
            "exp":s.exp,"mesos":s.mesos,"kills":s.kills,"loot":s.loot,"used":s.consumption,
            "shops":s.shops,"rows":s.rows,"price_sum":s.price_sum,"stock_sum":s.stock_sum,
            "segments":s.segments,"runs":s.runs
        })
    };
    let same = result(&reference) == result(&paced);
    // Compare persistence with a JSON round-trip, including floating-point parsing.
    let expected: Stats = serde_json::from_slice(&serde_json::to_vec(&paced)?)?;
    let restored = result(&expected) == result(&reread)
        && paced
            .runs
            .iter()
            .zip(&reread.runs)
            .all(|(a, b)| a.actor == b.actor && a.name == b.name)
        && paced
            .segments
            .iter()
            .zip(&reread.segments)
            .all(|(a, b)| a.actor == b.actor && a.name == b.name);
    eprintln!(
        "final elapsed={} views={} frames={} client={} runs={} same={} restored={}",
        started.elapsed().as_secs(),
        views,
        paced.frames,
        paced.client,
        paced.runs.len(),
        same,
        restored
    );
    std::fs::remove_dir_all(dir)?;
    assert!(same && restored);
    Ok(())
}
