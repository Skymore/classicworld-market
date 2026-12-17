//! Synthetic fixtures following test_grind_tracker / test_grind_autobuff.
//! No credentials, private snapshots, live process or input adapter involved.
use super::*;
fn snapshot(actor: u32, name: &[u8], map: u32, level: u8, job: u16, xp: u64) -> Vec<u8> {
    let mut v = vec![0; 512];
    v[..2].copy_from_slice(&0x1a6u16.to_le_bytes());
    v[19] = 1;
    v[158..162].copy_from_slice(&actor.to_le_bytes());
    v[170..170 + name.len()].copy_from_slice(name);
    v[197] = level;
    v[201..203].copy_from_slice(&job.to_le_bytes());
    v[230..238].copy_from_slice(&xp.to_le_bytes());
    v[242..246].copy_from_slice(&map.to_le_bytes());
    v
}
fn gain(st: &mut State, s: &mut Stats, t: f64, xp: u64) {
    let mut v = vec![0x7e, 0, 0, 0, 1];
    v.extend((1u32 << 16).to_le_bytes());
    v.extend(xp.to_le_bytes());
    v.extend([0, 0]);
    st.server(s, "test", t, &v);
}
fn pair(id: i32) -> Vec<u8> {
    let mut v = vec![0; 219];
    v[0] = 0x7f;
    v[2] = 3;
    for i in [134, 170] {
        v[i] = 1;
        v[i + 4..i + 8].copy_from_slice(&id.to_le_bytes());
        v[i + 20..i + 24].copy_from_slice(&60_000u32.to_le_bytes());
    }
    v[211..213].fill(1);
    v
}
#[test]
fn unknown_sessions_count_gains_separately_and_never_invent_ids() {
    let mut s = Stats::default();
    let mut a = State::default();
    let mut b = State::default();
    for i in 0..4 {
        gain(&mut a, &mut s, 10. + i as f64, 10 * i);
        gain(&mut b, &mut s, 10. + i as f64, 20 * i);
    }
    let mut live = s.live_runs(14.);
    live.sort_by_key(|x| x.exp);
    assert_eq!(
        live.iter().map(|r| (r.exp, r.kills)).collect::<Vec<_>>(),
        [(30, 3), (60, 3)]
    );
    assert!(live
        .iter()
        .all(|r| r.actor.is_none() && r.level.is_none() && r.kills_estimated));
    assert!(a.actor.is_none() && b.actor.is_none());
    let row = crate::details::row(&live[0], &s, &Default::default(), "active", Some(&a), 14.);
    assert!(row["character"]["key"].is_null());
    assert_eq!(row["channel_change"], json!(["identity"]));
    assert_eq!(row["kills_estimated"], true);
    let encoded = serde_json::to_string(&s).unwrap();
    assert!(!encoded.contains("temporary"));
    assert!(!encoded.contains("unknown_sessions"));
}
#[test]
fn snapshot_fields_are_local_to_one_actor_even_after_manual_resume() {
    let mut s = Stats::default();
    let mut a = State::default();
    let mut b = State::default();
    a.server(&mut s, "aa", 1., &snapshot(1, b"alpha", 5, 10, 100, 10));
    b.server(&mut s, "bb", 2., &snapshot(2, b"beta", 6, 21, 200, 10));
    for i in 1..=3 {
        gain(&mut a, &mut s, 2. + i as f64, 10 + 10 * i);
        gain(&mut b, &mut s, 2. + i as f64, 10 + 20 * i);
    }
    s.control("pause", 6.);
    s.control("resume", 7.);
    s.control("end", 8.);
    for (actor, name, map, level, job) in [(1, "alpha", 5, 10, 100), (2, "beta", 6, 21, 200)] {
        let run = s.runs.iter().find(|r| r.actor == Some(actor)).unwrap();
        let row = crate::details::row(run, &s, &Default::default(), "ended", None, 8.);
        assert_eq!(row["map_id"], map);
        assert_eq!(row["character"]["name"], name);
        assert_eq!(row["character"]["key"], name);
        assert_eq!(row["level"], level);
        assert_eq!(row["level_start"], level);
        assert_eq!(row["character"]["job"], job);
        assert!(row["segments"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["level"] == level && p["job"] == job));
    }
    let local = serde_json::to_string(&s).unwrap();
    assert!(!local.contains("alpha") && !local.contains("beta"));
}

// The ordinary bag layout is the same synthetic fixture used by
// test_market_inventory.record, with no variable-length book list.
fn bag_snapshot(actor: u32, map: u32, potions: u16, balance: u64) -> Vec<u8> {
    let mut d = snapshot(actor, b"demo", map, 10, 100, 40);
    d[336..344].copy_from_slice(&balance.to_le_bytes());
    for cap in d[348..360].as_chunks_mut::<2>().0 {
        cap.copy_from_slice(&48u16.to_le_bytes());
    }
    let mut row = [0u8; 43];
    row[0] = 2;
    row[2] = 2;
    row[3..7].copy_from_slice(&2000001u32.to_le_bytes());
    row[16..20].fill(255);
    row[20] = 1;
    row[21..23].copy_from_slice(&potions.to_le_bytes());
    d.extend(row);
    d.extend([0; 13]);
    d
}
fn blind_inventory() -> (State, Stats) {
    let mut st = State::default();
    let mut s = Stats::default();
    st.server(&mut s, "test", 1., &bag_snapshot(7, 5, 100, 1000));
    assert_eq!(st.bag.as_ref().unwrap().uses(2, 2000001), 100);
    for i in 1..=3 {
        gain(&mut st, &mut s, 1. + i as f64, 40 + 10 * i);
    }
    assert_eq!(s.phase(st.ledger_id()), Some(true));
    st.server(&mut s, "test", 5., &[0x72, 0, 0xff]);
    assert!(st.bag.is_none());
    (st, s)
}
fn money(st: &mut State, s: &mut Stats, t: f64, n: u64) {
    let mut d = vec![0x7e, 0, 0, 0, 1];
    d.extend((1u32 << 18).to_le_bytes());
    d.extend(n.to_le_bytes());
    d.extend([0, 0]);
    st.server(s, "test", t, &d);
}
#[test]
fn full_snapshot_recovers_a_same_socket_bag_gap_once_without_rearming_xp() {
    let (mut st, mut s) = blind_inventory();
    let restored = bag_snapshot(7, 5, 88, 1900);
    st.server(&mut s, "test", 6., &restored);
    st.server(&mut s, "test", 7., &restored);
    assert_eq!((s.used, s.mesos, s.estimated_changes), (12, 900, 2));
    assert_eq!((s.exp, s.exp_bridged, s.pet_used), (30, 0, 0));
    assert_eq!(s.phase(st.ledger_id()), Some(true));
    assert_eq!(s.current_run(7.).unwrap().consumption[&2000001], 12);
    let (mut st, mut s) = blind_inventory();
    money(&mut st, &mut s, 5.5, 1900);
    st.server(&mut s, "test", 6., &restored);
    assert_eq!((s.used, s.mesos, s.estimated_changes), (12, 900, 1));
}
#[test]
fn balance_only_does_not_extend_the_one_hour_bag_gap_limit() {
    for (at, expected) in [(3604., 12), (3604.01, 0)] {
        let (mut st, mut s) = blind_inventory();
        std::sync::Arc::make_mut(&mut s.rules).end_after_seconds = 7200;
        money(&mut st, &mut s, 3603., 1000);
        st.server(&mut s, "test", at, &bag_snapshot(7, 5, 88, 1000));
        assert_eq!(s.used, expected);
        assert_eq!(s.exp_bridged, 0);
    }
}
#[test]
fn replacement_bags_do_not_cross_a_role_map_or_manual_boundary() {
    for (actor, map, manual) in [(8, 5, false), (7, 6, false), (7, 5, true)] {
        let (mut st, mut s) = blind_inventory();
        if manual {
            s.control("pause", 5.5);
        }
        st.server(&mut s, "test", 6., &bag_snapshot(actor, map, 88, 1900));
        // A second snapshot on the new map still belongs to that map.
        st.server(&mut s, "test", 7., &bag_snapshot(actor, map, 90, 2000));
        assert_eq!(
            (s.used, s.items, s.mesos, s.estimated_changes),
            (0, 0, 0, 0)
        );
        assert_eq!((s.exp, s.exp_bridged), (30, 0));
    }
}

#[test]
fn same_connection_does_not_bridge_twice_or_pause_same_map() {
    let mut s = Stats::default();
    let mut a = State::default();
    a.server(&mut s, "one", 1., &snapshot(8, b"example", 9, 10, 100, 10));
    for i in 1..=3 {
        gain(&mut a, &mut s, 1. + i as f64, 10 + 10 * i)
    }
    a.server(&mut s, "one", 5., &snapshot(8, b"example", 9, 10, 100, 50));
    assert_eq!(s.phase(a.ledger_id()), Some(true));
    assert_eq!((s.exp, s.exp_bridged), (30, 0));
    let mut next = State::default();
    next.server(&mut s, "next", 6., &snapshot(8, b"example", 9, 10, 100, 60));
    assert_eq!(s.phase(next.ledger_id()), Some(false));
    assert_eq!((s.exp, s.exp_bridged), (40, 10));
    gain(&mut a, &mut s, 7., 100);
    assert_eq!(s.exp, 40);
}
#[test]
fn paired_effect_requires_full_mask_and_preserves_onset_across_refresh_and_channel() {
    let mut s = Stats::default();
    let mut a = State::default();
    let enter = snapshot(1, b"first", 5, 10, 100, 10);
    a.server(&mut s, "a", 1., &enter);
    a.server(&mut s, "a", 2., &pair(2001002));
    a.server(&mut s, "a", 20., &pair(2001002));
    let mut b = State::default();
    b.server(&mut s, "b", 22., &enter);
    let mut end = vec![0; 129];
    end[..6].copy_from_slice(&[0x80, 0, 1, 1, 0, 1]);
    b.server(&mut s, "b", 23., &end);
    let row = b.desktop_buffs(23.).next().unwrap();
    assert_eq!(row["on"], 2.);
    assert_eq!(row["seconds"], 57.);
    end[5] = 3;
    b.server(&mut s, "b", 24., &end);
    assert_eq!(b.desktop_buffs(24.).count(), 0);
    a.server(&mut s, "a", 25., &pair(2001002));
    let mut c = State::default();
    c.server(&mut s, "c", 26., &enter);
    assert_eq!(c.desktop_buffs(26.).count(), 0);
}
#[test]
fn expired_pinned_item_visible_once_through_cancel_grace() {
    let mut s = Stats::default();
    let mut a = State::default();
    a.server(&mut s, "a", 10., &pair(-2_000_000));
    a.assist.pinned.insert(-2_000_000);
    let rows: Vec<_> = a.desktop_buffs(78.).collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["ending"], true);
    let rows: Vec<_> = a.desktop_buffs(79.).collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["total"], 60.);
    assert_eq!(rows[0]["item_id"], 2_000_000);
}
#[test]
fn staged_damage_never_counts_as_a_live_skill_or_cast() {
    use crate::combat::Meter;
    let mut s = Stats::default();
    let actor = Some(1);
    let attack = Event::Action(
        1001,
        Meter {
            attacks: 1,
            damage: 50,
            ..Default::default()
        },
    );
    let cast = Event::Action(
        1002,
        Meter {
            casts: 1,
            ..Default::default()
        },
    );
    s.account(actor, 9., attack);
    s.account(actor, 10., Event::Gain(10));
    s.account(actor, 11., cast);
    s.account(actor, 12., Event::Gain(10));
    s.account(actor, 13., Event::Gain(10));
    s.account(actor, 14., cast);
    s.account(actor, 15., attack);
    s.control("end", 16.);
    let r = &s.runs[0];
    assert_eq!(r.skills[&1001], 1);
    assert_eq!(r.casts[&1002], 1);
    assert_eq!(r.combat.damage, 100);
}

#[test]
fn observed_kills_and_ground_drops_are_not_confirmed_pickups() {
    let mut s = Stats::default();
    let mut a = State::default();
    a.server(&mut s, "a", 1., &snapshot(7, b"solo", 5, 10, 100, 10));
    for i in 1..=3 {
        gain(&mut a, &mut s, 1. + i as f64, 10 + 10 * i)
    }
    a.server(&mut s, "a", 5., &[0x4d, 4, 8, 0, 0, 0, 7, 0, 0, 0]);
    let mut kill = vec![0; 16];
    kill[..7].copy_from_slice(&[0xd4, 3, 8, 0, 0, 0, 1]);
    a.server(&mut s, "a", 6., &kill);
    let mut drop = vec![0; 123];
    drop[..5].copy_from_slice(&[0x71, 4, 0, 1, 9]);
    drop[21..25].copy_from_slice(&4000019u32.to_le_bytes());
    drop[25] = 7;
    drop[42] = 8;
    a.server(&mut s, "a", 7., &drop);
    drop[4] = 10;
    drop[21..25].copy_from_slice(&1000001u32.to_le_bytes());
    a.server(&mut s, "a", 8., &drop);
    drop[4] = 11;
    drop[25] = 9;
    a.server(&mut s, "a", 9., &drop);
    drop[25] = 7;
    a.server(&mut s, "a", 17., &drop);
    s.control("end", 18.);
    let run = &s.runs[0];
    assert_eq!(run.seen_kills, 1);
    assert_eq!(run.seen_drops, [(4000019, 1), (1000001, 1)].into());
    assert!(run.loot.is_empty());
    assert_eq!(run.finds.len(), 2);
    assert_eq!(run.finds[0].2, Some(false));
    assert_eq!(run.finds[1].2, None);
    assert!(s.alerts.is_empty());
}

#[test]
fn idle_end_keeps_wait_but_expired_run_ends_at_pause() {
    for (finish, end) in [(110., 110.), (10_000., 13.)] {
        let mut s = Stats::default();
        for i in 1..=3 {
            s.account(Some(1), i as f64, Event::Gain(10))
        }
        s.tick(100.);
        s.control("end", finish);
        assert_eq!(s.runs[0].last, end);
        assert_eq!(s.runs[0].active, 12.);
        assert_eq!(s.segments[0].last, 13.);
    }
}
#[test]
fn buff_credit_uses_overlap_at_gain_and_pause_without_unobserved_end_tail() {
    let mut s = Stats::default();
    let mut a = State::default();
    a.server(&mut s, "a", 1., &snapshot(1, b"one", 5, 10, 100, 10));
    a.server(&mut s, "a", 2., &pair(2001002));
    for i in 1..=3 {
        gain(&mut a, &mut s, 2. + i as f64, 10 + 10 * i)
    }
    s.control("pause", 10.);
    s.control("resume", 20.);
    gain(&mut a, &mut s, 22., 50);
    s.control("end", 30.);
    assert_eq!(s.runs[0].buffs[&2001002], 9.);
    assert_eq!(s.runs[0].buff_totals[&2001002], 60.);
    assert_eq!(s.runs[0].active, 17.);
}

#[test]
fn stats_with_missing_maxima_count_changes_without_guessing_health_limits() {
    let mut s = Stats::default();
    let mut a = State::default();
    a.server(&mut s, "a", 1., &snapshot(1, b"one", 5, 10, 100, 10));
    for i in 1..=3 {
        gain(&mut a, &mut s, 1. + i as f64, 10 + 10 * i)
    }
    for (t, hp, mp) in [(5., 500u32, 200u32), (6., 401, 180), (7., 450, 135)] {
        let mut v = vec![0x7e, 0, 0, 0, 1];
        v.extend(((1u32 << 10) | (1u32 << 12)).to_le_bytes());
        v.extend(hp.to_le_bytes());
        v.extend(mp.to_le_bytes());
        v.extend([0, 0]);
        a.server(&mut s, "a", t, &v);
    }
    s.control("end", 10.);
    let run = &s.runs[0];
    assert_eq!(
        (run.combat.hp_lost, run.hp_drops, run.max_hit, run.mp_cost),
        (99, 1, 99, 45)
    );
    assert!(a.hp.is_none() && a.mp.is_none());
}

#[test]
fn saved_map_boundary_does_not_clear_opening_combat_credit() {
    let mut s = Stats {
        saved_clock: true,
        ..Default::default()
    };
    let owner = Some(9);
    s.account(owner, 0., Event::Map(1, true));
    for t in 1..=3 {
        s.account(owner, f64::from(t), Event::Gain(10))
    }
    s.account(owner, 4., Event::Kill(12));
    s.account(owner, 50., Event::Map(2, false));
    for (t, damage) in [(96., 110), (98.5, 50)] {
        s.account(
            owner,
            t,
            Event::Action(
                1001,
                crate::combat::Meter {
                    attacks: 1,
                    damage,
                    ..Default::default()
                },
            ),
        );
    }
    s.end_saved(9, 1., 100.);
    for t in 100..=102 {
        s.account(owner, f64::from(t), Event::Gain(10))
    }
    s.control("end", 103.);
    assert_eq!(s.runs.len(), 2);
    assert_eq!(s.runs[0].combat.damage, 0);
    assert_eq!(s.runs[1].combat.damage, 50);
    assert!(s.runs[1].skills.is_empty());
}

#[test]
fn missing_indices_use_only_the_verified_table_for_this_stream() {
    let mut a = State {
        recorded_table: Some([(42, 27)].into()),
        ..Default::default()
    };
    assert_eq!(a.replay_action(&[42, 0], None), Some(27));
    assert_eq!(a.replay_action(&[42, 0], Some(26)), Some(26));
    assert_eq!(a.replay_action(&[42], None), None);
    assert_eq!(State::default().replay_action(&[42, 0], None), None);
    a.replay_table(&[0x32, 0, 0, 0, 0, 0], 5.);
    assert_eq!(a.replay_action(&[42, 0], None), None);
}

#[test]
fn known_characters_precede_newer_unidentified_runs_and_keep_overlay_fields() {
    let mut s = Stats::default();
    let mut a = State::default();
    let mut b = State::default();
    a.server(&mut s, "a", 1., &snapshot(4, b"demo", 5, 10, 100, 10));
    for i in 1..=3 {
        gain(&mut a, &mut s, 1. + i as f64, 10 + 10 * i);
    }
    for i in 0..4 {
        gain(&mut b, &mut s, 5. + i as f64, 10 * i);
    }
    let book = Default::default();
    let runs = s.live_runs(9.);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].actor, Some(4));
    let c = crate::details::character(&a, &book, 9.);
    assert_eq!(c["key"], "demo");
    assert!(c["drops"].as_array().unwrap().is_empty());
    a.assist.combat = 0.;
    let run = crate::details::row(&runs[0], &s, &book, "active", Some(&a), 14.);
    assert_eq!(run["in_combat"], true);
    let run = crate::details::row(&runs[0], &s, &book, "active", Some(&a), 14.01);
    assert_eq!(run["in_combat"], false);
    let ended = crate::details::row(&runs[0], &s, &book, "ended", None, 15.);
    assert_eq!(ended["channel_change"], json!([]));
    assert_eq!(ended["in_combat"], false);
    for key in ["party_known", "vitals", "exp_now", "eta_seconds"] {
        assert!(ended.get(key).is_some_and(Value::is_null));
    }
}

#[test]
fn revision_tracks_inventory_changes_not_duplicate_or_unknown_observations() {
    let mut s = Stats::default();
    let mut a = State {
        bag: Some(Default::default()),
        balance: Some(100),
        revision: 1,
        ..Default::default()
    };
    let mut balance = vec![0x7e, 0, 0, 0, 1];
    balance.extend((1u32 << 18).to_le_bytes());
    balance.extend(100u64.to_le_bytes());
    balance.extend([0, 0]);
    a.server(&mut s, "a", 2., &balance);
    a.server(&mut s, "a", 3.5, &[0x72, 0, 0, 0, 0, 0, 0, 0, 0]);
    let bag = crate::details::holdings(&a);
    assert_eq!(bag["observed_at"], 3);
    assert_eq!(bag["revision"], 1);
    assert_eq!(bag["categories"], json!([2, 3, 4]));
    balance[9] = 80;
    a.server(&mut s, "a", 4., &balance);
    assert_eq!((a.balance, a.revision), (Some(80), 2));
    a.server(&mut s, "a", 5., &[0x7e, 0]);
    assert_eq!((a.balance, a.revision), (None, 3));
    a.server(&mut s, "a", 6., &[0x7e, 0]);
    assert_eq!(a.revision, 3);
    a.server_gap();
    assert!(crate::details::holdings(&a).is_null());
}

#[test]
fn overlay_preserves_pickup_context_across_map_changes_only_during_alert() {
    let mut s = Stats::default();
    let mut a = State::default();
    a.assist.live = true;
    a.server(&mut s, "a", 1., &snapshot(4, b"hero", 5, 10, 100, 10));
    for i in 1..=3 {
        gain(&mut a, &mut s, 1. + i as f64, 10 + 10 * i);
    }
    a.battle.names.insert(22, "teammate".into());
    a.death(&mut s, 5., 8, Some(22));
    let mut drop = vec![0; 123];
    drop[..5].copy_from_slice(&[0x71, 4, 0, 1, 9]);
    drop[21..25].copy_from_slice(&1000001u32.to_le_bytes());
    drop[25] = 4;
    drop[42] = 8;
    a.server(&mut s, "a", 6., &drop);
    drop[4] = 10;
    a.server(&mut s, "a", 7., &drop);
    a.server(
        &mut s,
        "a",
        8.123,
        &[0x72, 4, 10, 0, 0, 0, 5, 4, 0, 0, 0, 0, 0, 0, 0],
    );
    let book = Default::default();
    let show = |a: &State, t| crate::details::character(a, &book, t)["drops"].clone();
    let v = show(&a, 30.);
    assert_eq!(v[1]["by_name"], "teammate");
    assert_eq!(v[1]["taker_name"], "hero");
    assert_eq!(v[1]["gone"], 8.12);
    assert_eq!(v[1]["how"], "pet");
    assert_eq!(show(&a, 68.).as_array().unwrap().len(), 1);
    assert_eq!(show(&a, 136.).as_array().unwrap().len(), 1);
    assert_eq!(show(&a, 137.).as_array().unwrap().len(), 0);
    a.location = Some((1, 6));
    assert_eq!(show(&a, 66.).as_array().unwrap().len(), 2);
    assert_eq!(show(&a, 68.).as_array().unwrap().len(), 0);
    let p = crate::gear::Piece {
        id: 1000001,
        mask: 1,
        ..Default::default()
    };
    s.account(a.ledger_id(), 9., Event::Item(p.id, 1));
    s.account(a.ledger_id(), 9., Event::Gear(p));
    let run = s.current_run(10.).unwrap();
    assert_eq!(run.find_pieces, [(1, p)].into());
    assert_eq!(run.find_names[&1], "teammate");
    let encoded = serde_json::to_string(&run).unwrap();
    assert!(!encoded.contains("teammate"));
    let restored: crate::ledger::Segment = serde_json::from_str(&encoded).unwrap();
    assert_eq!(restored.find_pieces, run.find_pieces);
}

#[test]
fn disconnect_pauses_only_the_matching_generation_and_rearms_after_rejoin() {
    let mut s = Stats::default();
    let mut a = State::default();
    a.server(&mut s, "a", 1., &snapshot(7, b"test", 5, 10, 100, 10));
    for i in 1..=3 {
        gain(&mut a, &mut s, 1. + i as f64, 10 + 10 * i);
    }
    assert!(s.disconnect(&a, 10.));
    assert!(!s.disconnect(&a, 12.));
    s.control("resume", 13.);
    assert_eq!(s.pause_reason(Some(7)), Some("disconnect"));
    let run = s.current_run(14.).unwrap();
    let v = crate::details::row(&run, &s, &Default::default(), "paused", None, 14.);
    assert_eq!((run.active, run.last), (8., 10.));
    assert_eq!(v["channel_change"], json!(["capture"]));
    let mut b = State::default();
    b.server(&mut s, "b", 20., &snapshot(7, b"test", 5, 10, 100, 40));
    for i in 1..=3 {
        gain(&mut b, &mut s, 20. + i as f64, 40 + 10 * i);
    }
    assert_eq!(s.phase(Some(7)), Some(true));
    assert!(!s.disconnect(&a, 24.));
    assert_eq!(s.phase(Some(7)), Some(true));
    s.control("end", 26.);
    assert_eq!((s.runs[0].exp, s.runs[0].active), (60, 13.));
}

#[test]
fn recorded_disconnect_closes_only_its_stream_in_offline_replay() -> crate::Result<()> {
    use crate::wire::Event as Wire;
    let dir = std::env::temp_dir().join(format!("ob-grind-close-{}", crate::account::random()?));
    let mut r = crate::recording::Recorder::start(dir.clone(), true)?;
    let start = crate::now().floor();
    for (name, actor) in [("first", 7), ("second", 9)] {
        r.event(
            start,
            name,
            &Wire::Server(snapshot(actor, b"test", 5, 10, 100, 10)),
        );
    }
    for i in 1..=3u64 {
        let mut gain = vec![0x7e, 0, 0, 0, 1];
        gain.extend((1u32 << 16).to_le_bytes());
        gain.extend((10 + 10 * i).to_le_bytes());
        gain.extend([0, 0]);
        let msg = Wire::Server(gain);
        for name in ["first", "second"] {
            r.event(start + i as f64, name, &msg);
        }
    }
    r.disconnect(start + 5., "first");
    r.command(start + 10., "end");
    assert!(r.close());
    let path = dir.join(&r.completed[0]);
    let mut replay = Stats::default();
    crate::replay::run(&path, &mut replay)?;
    std::fs::remove_file(path)?;
    std::fs::remove_dir(dir)?;
    assert_eq!(replay.runs.len(), 2);
    assert_eq!(
        replay
            .runs
            .iter()
            .find(|v| v.actor == Some(7))
            .unwrap()
            .active,
        4.
    );
    assert_eq!(
        replay
            .runs
            .iter()
            .find(|v| v.actor == Some(9))
            .unwrap()
            .active,
        9.
    );
    Ok(())
}

#[test]
fn encrypted_cursor_binding_cannot_displace_a_new_channel_or_guess_missing_balance() {
    let mut s = Stats::default();
    let mut verified = State {
        actor: Some(42),
        level: 10,
        name: Some("demo".into()),
        job: Some(100),
        location: Some((1, 5)),
        ..Default::default()
    };
    verified.resume_actor(&mut s, 2.);
    assert_eq!(verified.ledger_id(), Some(42));
    assert_ne!(verified.generation, 0);
    assert!(verified.balance.is_none() && verified.experience.is_none() && verified.bag.is_none());
    let mut fresh = State::default();
    fresh.server(&mut s, "fresh", 3., &snapshot(42, b"demo", 6, 10, 100, 80));
    let mut late = State {
        actor: Some(42),
        level: 8,
        location: Some((1, 5)),
        balance: Some(100),
        experience: Some(50),
        ..Default::default()
    };
    let before = s.next_generation;
    late.resume_actor(&mut s, 4.);
    assert_eq!(before, s.next_generation);
    assert!(verified.retired(&s));
    assert!(late.retired(&s));
    assert!(late.actor.is_none() && late.balance.is_none());
    assert!(!fresh.retired(&s));
    for i in 1..=3 {
        gain(&mut late, &mut s, 5. + i as f64, 200 * i);
        gain(&mut fresh, &mut s, 5. + i as f64, 80 + i);
    }
    assert_eq!((s.exp, s.current_run(10.).unwrap().map), (3, Some(6)));
}

#[test]
fn expired_skill_before_reconnect_still_credits_overlap_since_last_gain() {
    let mut s = Stats::default();
    let mut old = State::default();
    let mut next = State::default();
    old.server(&mut s, "a", 1., &snapshot(7, b"demo", 5, 10, 100, 10));
    old.server(&mut s, "a", 2., &pair(2001002));
    for i in 1..=3 {
        gain(&mut old, &mut s, 3. + i as f64, 10 + 10 * i);
    }
    assert!(old.reminders(&s, 85., 3).is_empty());
    assert_eq!(old.desktop_buffs(85.).count(), 0);
    next.server(&mut s, "b", 86., &snapshot(7, b"demo", 5, 10, 100, 40));
    let run = s.current_run(86.).unwrap();
    assert_eq!(run.active, 82.);
    assert_eq!(run.buffs[&2001002], 58.);
    assert_eq!(next.desktop_buffs(86.).count(), 0);
}

#[test]
fn ground_uses_market_values_even_when_personal_ledger_is_excluded() {
    let mut book: crate::prices::Book = serde_json::from_value(json!({"items":{
        "4000001":{"typical":1_200_000.},
        "4000002":{"typical":90.}
    }}))
    .unwrap();
    let cfg = std::sync::Arc::make_mut(&mut book.rules);
    cfg.drop_tiers = true;
    cfg.exclude_enabled = true;
    cfg.exclude_loot.insert(4000001);
    cfg.loot_prices.insert(4000002, 1_000_000.);
    let mut s = Stats {
        rules: book.rules.clone(),
        priced_finds: book.priced_finds(),
        ..Default::default()
    };
    let mut a = State::default();
    a.assist.live = true;
    a.server(&mut s, "a", 1., &snapshot(4, b"hero", 5, 10, 100, 10));
    for i in 1..=3 {
        gain(&mut a, &mut s, 1. + i as f64, 10 + 10 * i);
    }
    let mut drop = vec![0; 123];
    drop[..5].copy_from_slice(&[0x71, 4, 0, 1, 9]);
    drop[25] = 4;
    drop[42] = 8;
    for (object, id) in [(9, 4_000_001u32), (10, 4_000_002), (11, 1_000_001)] {
        drop[4] = object;
        drop[21..25].copy_from_slice(&id.to_le_bytes());
        a.server(&mut s, "a", 6., &drop);
        assert!(s.wanted_items.contains(&id));
    }
    let rows = crate::details::character(&a, &book, 7.)["drops"].clone();
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[0]["tier"], 5);
    assert_eq!(rows[0]["value"], 1_200_000.);
    assert_eq!(rows[0]["alert"], true);
    assert_eq!(book.price(4000001, false), Some(0.));
    assert_eq!(book.price(4000002, false), Some(1_000_000.));
    let run = s.current_run(7.).unwrap();
    let detail = crate::details::row(&run, &s, &book, "active", Some(&a), 7.);
    assert_eq!(detail["finds"][0]["value"], 1_200_000.);
    // Updated quote changes the value, not the original alert decision.
    let latest: crate::prices::Book =
        serde_json::from_value(json!({"items":{"4000001":{"typical":2000.}}})).unwrap();
    let refreshed = crate::details::character(&a, &latest, 8.);
    assert_eq!(refreshed["drops"][0]["tier"], 5);
    assert_eq!(refreshed["drops"][0]["value"], 2000.);
}
#[test]
fn anonymous_buff_queues_its_item_without_a_ledger_or_inventory() {
    let mut s = Stats::default();
    let mut a = State::default();
    a.assist.live = true;
    a.server(&mut s, "anonymous", 20., &pair(-2_000_000));
    assert!(s.wanted_items.contains(&2_000_000));
    assert!(a.ledger_id().is_none());
    assert_eq!(a.seen_at, Some(20.));
    let row = crate::details::character(&a, &Default::default(), 21.);
    assert!(row["key"].is_null());
    assert_eq!(row["buffs"][0]["item_id"], 2_000_000);
    assert!(crate::details::holdings(&a).is_null());
}

#[test]
fn newer_pre_snapshot_effect_beats_stale_channel_and_never_leaks_to_next_actor() {
    let mut s = Stats::default();
    let mut a = State::default();
    let mut b = State::default();
    let mut c = State::default();
    let first = snapshot(1, b"first", 5, 10, 100, 10);
    a.server(&mut s, "a", 1., &first);
    a.server(&mut s, "a", 2., &pair(2001002));
    a.server(&mut s, "a", 3., &pair(2001003));
    b.server(&mut s, "b", 21., &pair(2001002));
    b.assist.keys.potion[0] = 2000002;
    b.server(&mut s, "b", 23., &first);
    assert_eq!(b.buffs[&2001002].0, 81.);
    assert_eq!(b.buff_on[&2001002], 21.);
    assert_eq!(b.buffs[&2001003].0, 63.);
    c.server(&mut s, "c", 24., &first);
    assert_eq!(c.buffs[&2001002].0, 81.);
    assert_eq!(c.assist.keys.potion, [2000002, 0]);
    c.server(&mut s, "c", 25., &snapshot(2, b"second", 5, 10, 100, 10));
    assert!(c.buffs.is_empty());
    assert_eq!(c.assist.keys.potion, [0; 2]);
    assert!(a.retired(&s) && b.retired(&s));
}
