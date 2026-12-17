use super::*;
use crate::{business::Stats, ledger::Event, profile::SHUFFLE};
use cw_transport::protocol;
fn encoded(iv: [u8; 4], data: &[u8]) -> Vec<u8> {
    let header = u16::from_le_bytes([iv[2], iv[3]]) ^ 65534;
    let mut bytes = header.to_le_bytes().to_vec();
    bytes.extend((header ^ data.len() as u16).to_le_bytes());
    bytes.extend(data.iter().map(|b| b.wrapping_add(iv[0])));
    bytes
}

fn reading(xp: u64, coins: u64) -> Vec<u8> {
    let mut d = vec![0x7e, 0, 0, 0, 0];
    d.extend(((1u32 << 16) | (1u32 << 18)).to_le_bytes());
    d.extend(xp.to_le_bytes());
    d.extend(coins.to_le_bytes());
    d.extend([0, 0]);
    d
}
#[test]
fn restarted_recordings_replay_the_sealed_ledger_and_gap_boundary() -> Result<()> {
    use crate::{grind_restart, recording::Recorder, wire::Event as Wire};
    for gap in [false, true] {
        let dir = std::env::temp_dir().join(crate::account::random()?);
        let mut old = Session {
            name: "38.000000-1".into(),
            pid: 5,
            ..Default::default()
        };
        let mut greeting = vec![19, 0, 1, 0, 1, 0, 0, 0, 1, 0, 48];
        greeting.extend(b"abcdabcd00");
        old.wire.feed(false, 23, 16, &greeting, 38.)?;
        let mut stats = Stats::default();
        let mut prior = Recorder::start(dir.clone(), true)?;
        let mut map = vec![0; 512];
        map[..2].copy_from_slice(&0x1a6u16.to_le_bytes());
        map[19] = 1;
        map[158..162].copy_from_slice(&42u32.to_le_bytes());
        map[170..178].copy_from_slice(b"TestRole");
        map[197] = 25;
        map[201] = 100;
        map[230..238].copy_from_slice(&70u64.to_le_bytes());
        map[242..246].copy_from_slice(&6u32.to_le_bytes());
        for (t, d) in [
            (39., map),
            (40., reading(70, 200)),
            (41., reading(80, 200)),
            (42., reading(90, 200)),
            (43., reading(100, 200)),
        ] {
            old.state.server(&mut stats, &old.name, t, &d);
            prior.event(t, &old.name, &Wire::Server(d));
        }
        assert_eq!(old.state.actor, Some(42));
        assert_eq!(stats.exp, 30);
        let addr = "::1".parse().unwrap();
        let flow = (addr, 123, addr, 234);
        let path = dir.join("resume.dpapi");
        save(
            &path,
            std::iter::once((
                5,
                flow,
                old.wire.checkpoint().unwrap(),
                Role::checkpoint(&old, &stats),
            )),
            44.,
        )?;
        assert!(prior.close());
        let pending = grind_restart::Resume::prepare(&mut stats, 44., 0).unwrap();
        stats.control("end", 44.);
        let sealed = grind_restart::seal(&stats, Some(pending))?.unwrap();
        let mut live: Stats = serde_json::from_slice(&serde_json::to_vec(&stats)?)?;
        let carried = grind_restart::open(&mut live, &sealed)?.unwrap();
        assert!(carried.restore(&mut live, 45.).is_some());
        let (_, mut session) = restore(
            take(&path, 45.).unwrap(),
            &HashSet::from([5]),
            &HashMap::from([(flow, 5)]),
            45.,
        )
        .pop()
        .unwrap();
        let mut next = Recorder::start(dir.clone(), true)?;
        next.command(44., "restart");
        let mut seq = if gap { 47 } else { 44 };
        let mut iv = *b"abcd";
        for n in 1..=4 {
            let data = encoded(iv, &reading(100 + 7 * n, 200 + 9 * n));
            iv = protocol::advance(&iv, &SHUFFLE);
            let t = 44. + n as f64;
            let events = session.wire.feed(false, seq, 16, &data, t)?;
            seq += data.len() as u32;
            super::super::Sink {
                stats: &mut live,
                recorder: &mut next,
                queue: &dir,
                extra: &dir,
                saved: &mut 0,
                failed: &mut 0,
            }
            .apply(&mut session, t, events);
        }
        assert_eq!(session.state.actor, Some(42));
        assert!(next.close());
        live.control("end", 48.);
        let files = prior
            .completed
            .iter()
            .chain(&next.completed)
            .map(|s| dir.join(s))
            .collect::<Vec<_>>();
        let mut replay = Stats::default();
        crate::replay::run_files(&files, &mut replay, &mut |_| true, None)?;
        assert_eq!(replay.commands, if gap { 2 } else { 1 });
        assert_eq!(live.exp, if gap { 51 } else { 58 });
        assert_eq!(
            (replay.exp, replay.mesos, replay.runs.len()),
            (live.exp, live.mesos, live.runs.len())
        );
        for (a, b) in live.runs.iter().zip(&replay.runs) {
            assert_eq!(a.actor, Some(42));
            assert_eq!(
                (a.actor, a.map, a.exp, a.mesos, a.active),
                (b.actor, b.map, b.exp, b.mesos, b.active)
            );
        }
        for file in files {
            fs::remove_file(file)?;
        }
        fs::remove_dir(dir)?;
    }
    Ok(())
}
#[test]
fn first_verified_frame_belongs_to_exact_actor_not_anonymous_or_same_pid() -> Result<()> {
    let path = std::env::temp_dir().join(crate::account::random()?);
    let addr = "::1".parse().unwrap();
    let flow = (addr, 123, addr, 234);
    let other = (addr, 123, addr, 235);
    let mut greeting = vec![19, 0, 1, 0, 1, 0, 0, 0, 1, 0, 48];
    greeting.extend(b"abcdabcd00");
    for case in ["continuous", "gap", "fresh", "superseded"] {
        let id = 42;
        let mut stats = Stats::default();
        stats.account(Some(id), 40., Event::Map(6, false));
        for t in [41., 42., 43.] {
            stats.account(Some(id), t, Event::Gain(10));
        }
        assert_eq!(stats.exp, 30);
        let mut old = Session::default();
        old.wire.feed(false, 23, 16, &greeting, 39.)?;
        old.name = "39.000000-1".into();
        old.state.actor = Some(id as u32);
        old.state.generation = 1;
        old.state.name = Some("TestRole".into());
        old.state.location = Some((2, 6));
        old.state.experience = Some(100);
        old.state.balance = Some(200);
        old.state.level = 25;
        old.state.job = Some(100);
        let first = Role::checkpoint(&old, &stats).unwrap();
        old.name = "39.000000-2".into();
        old.state.actor = Some(99);
        let second = Role::checkpoint(&old, &stats).unwrap();
        save(
            &path,
            [
                (5, flow, old.wire.checkpoint().unwrap(), Some(first)),
                (5, other, old.wire.checkpoint().unwrap(), Some(second)),
            ]
            .into_iter(),
            44.,
        )?;
        let bytes = fs::read(&path)?;
        assert!(!String::from_utf8_lossy(&bytes).contains("TestRole"));
        let points = take(&path, 45.).unwrap();
        let mut sessions = restore(
            points,
            &HashSet::from([5]),
            &HashMap::from([(flow, 5), (other, 5)]),
            45.,
        );
        assert_eq!(sessions.len(), 2);
        let session = &mut sessions.iter_mut().find(|(k, _)| *k == flow).unwrap().1;
        assert_eq!(session.state.actor, None);
        if case == "superseded" {
            let mut newer = crate::business::State::default();
            newer.actor = Some(id as u32);
            newer.resume_actor(&mut stats, 44.5);
        }
        let mut pos = 44;
        if case == "fresh" {
            session.wire.feed(false, 200, 16, &greeting, 45.)?;
            pos = 221;
        }
        if case == "gap" {
            pos += 3;
        }
        let stat = reading(107, 209);
        let a = encoded(*b"abcd", &stat);
        let b = encoded(protocol::advance(b"abcd", &SHUFFLE), &[0, 0]);
        let mut events = session.wire.feed(false, pos, 16, &a, 45.)?;
        if case != "fresh" {
            assert!(events.is_empty());
        }
        assert_eq!(session.state.actor, None);
        events.extend(
            session
                .wire
                .feed(false, pos + a.len() as u32, 16, &b, 45.)?,
        );
        assert_eq!(events.len(), 2);
        // The old recorder closes without an explicit end at update.
        // The new writer must use the same stream ID before its first row.
        let mut files = Vec::new();
        if case == "continuous" {
            let mut prior = crate::recording::Recorder::start(path.clone(), true)?;
            for (at, xp) in [(40., 70u64), (41., 80), (42., 90), (43., 100)] {
                let data = reading(xp, 200);
                prior.event(at, "39.000000-1", &crate::wire::Event::Server(data));
            }
            assert!(prior.close());
            files.extend(prior.completed.iter().map(|s| path.join(s)));
        }
        let mut next = crate::recording::Recorder::start(path.clone(), case == "continuous")?;
        super::super::Sink {
            stats: &mut stats,
            recorder: &mut next,
            queue: &path,
            extra: &path,
            saved: &mut 0,
            failed: &mut 0,
        }
        .apply(session, 45., events);
        assert!(next.close());
        assert_eq!(session.name == "39.000000-1", case == "continuous");
        if case == "continuous" {
            files.extend(next.completed.iter().map(|s| path.join(s)));
            let mut replay = Stats::default();
            crate::replay::run_files(&files, &mut replay, &mut |_| true, None)?;
            assert_eq!(
                (replay.frames, replay.commands, replay.exp, replay.mesos),
                (6, 0, 37, 9)
            );
            for f in files {
                fs::remove_file(f)?;
            }
            fs::remove_dir(&path)?;
        }
        assert!(session.state.bag.is_none());
        assert!(session.pending_role.is_none());
        assert_eq!(
            stats.exp,
            if case == "continuous" { 37 } else { 30 },
            "{case}"
        );
        assert_eq!(
            stats.mesos,
            if case == "continuous" { 9 } else { 0 },
            "{case}"
        );
        if matches!(case, "continuous" | "gap") {
            assert_eq!(session.state.actor, Some(42));
            assert_eq!(session.state.name.as_deref(), Some("TestRole"));
            assert_eq!(
                session.state.location,
                (case == "continuous").then_some((2, 6))
            );
            assert_ne!(session.state.generation, 0);
        } else {
            assert_eq!(session.state.actor, None);
            assert!(session.state.name.is_none());
        }
    }
    Ok(())
}
