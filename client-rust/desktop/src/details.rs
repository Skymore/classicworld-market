//! Adapt verified Rust events to the desktop's existing grind data contract.
use crate::{
    business::{State, Stats},
    gear::Piece,
    ledger::Segment,
    prices::Book,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub struct Drop {
    pub object: u32,
    pub item: u32,
    pub at: f64,
    pub party: Option<bool>,
    pub tier: Option<u8>,
    pub listed: bool,
    pub value: Option<f64>,
    pub map: Option<u32>,
    pub by_name: Option<String>,
    pub taker_name: Option<String>,
    pub gone: Option<(f64, &'static str, Option<&'static str>)>,
}
pub fn proc(id: u32) -> bool {
    matches!(
        id,
        1101000 | 1101001 | 1201000 | 1201001 | 1301000 | 1301001 | 3101000 | 3201000
    )
}
fn follow(id: u32) -> bool {
    id == 3101005 || proc(id)
}
pub fn stats(p: &Piece) -> Vec<Value> {
    p.stats()
        .filter(|(_, k, _)| !k.is_empty())
        .map(|(_, k, v)| json!({"key":k,"value":v}))
        .collect()
}
fn item(
    book: &crate::prices::RecordBook,
    id: u32,
    qty: u64,
    t: f64,
    piece: Option<&Piece>,
) -> Value {
    let price = piece
        .and_then(|p| book.gear(p))
        .or_else(|| book.quote(id, false));
    let unit = price.map(|x| x.0);
    let excluded = book.rules.exclude_enabled && book.rules.exclude_loot.contains(&id);
    let tiers = book.rules.drop_tiers;
    let tier = crate::alerts::tier(id, unit, tiers);
    let value = unit.unwrap_or_default() * qty as f64;
    let notable = !excluded && if tiers { tier >= 4 } else { value >= 500000. };
    let mut v = json!({"item_id":id,"name":book.name(id),"quantity":qty,"t":t,"kind":"loot","priced":!excluded&&price.is_some_and(|x| x.1 != "无价格"),"unit":unit.unwrap_or_default(),"value":value,"basis":price.map(|x|x.1),"notable":notable,"alert":!excluded&&(tier>=2||!tiers&&notable),"excluded":excluded});
    if tiers && !excluded {
        v["tier"] = tier.into()
    }
    if let Some(p) = piece {
        v["stats"] = json!(stats(p));
        v["remaining_upgrades"] = json!(p.remaining_upgrades);
        v["enhancements"] = json!(p.enhancements)
    }
    v
}
fn order(v: &mut [Value], field: &str) {
    v.sort_by(|a, b| {
        (a["excluded"] == true)
            .cmp(&(b["excluded"] == true))
            .then_with(|| {
                b[field]
                    .as_f64()
                    .unwrap_or_default()
                    .total_cmp(&a[field].as_f64().unwrap_or_default())
            })
    })
}
fn goods(
    data: &mut Value,
    s: &Segment,
    book: &Book,
    parts: &[(&Segment, f64)],
    state: Option<&State>,
) {
    let prices = book.for_record(s);
    let book = &prices;
    let mut loot = Vec::new();
    let mut drops = Vec::new();
    let mut remaining = s.loot.clone();
    let mut last = BTreeMap::new();
    let mut largest = BTreeMap::<u32, u64>::new();
    let mut first = BTreeMap::new();
    for (p, _) in parts {
        if !book.rules.drop_tiers {
            for (id, qty) in p.track.item_events() {
                if qty > 0 {
                    first.entry(id).or_insert(qty);
                }
            }
        }
        for (&id, &(at, n)) in &p.track.pickups {
            let val = last.entry(id).or_insert(at);
            *val = at.max(*val);
            let peak = largest.entry(id).or_default();
            *peak = (*peak).max(n);
        }
        for &(at, id, _) in &p.track.recent {
            let val = last.entry(id).or_insert(at);
            *val = at.max(*val)
        }
    }
    // Preserve pickup order for the overlay. Aggregated stacks are for
    // accounting only and would overstate the value of a single pickup.
    let mut recent = Vec::with_capacity(8);
    for &(p, _) in parts.iter().rev() {
        let mut equipment = p.track.equipment.iter().rev().peekable();
        for &(when, id, n) in p.track.recent.iter().take(8 - recent.len()) {
            let piece = equipment
                .next_if(|row| row.0 == when && row.1 == id)
                .and_then(|row| row.2)
                .and_then(|index| p.gear.get(index));
            recent.push(item(book, id, n, when, piece));
        }
        if recent.len() == 8 {
            break;
        }
    }
    data["recent"] = Value::Array(recent);
    for &(p, _) in parts {
        let mut decoded = 0;
        for &(at, id, index) in &p.track.equipment {
            let piece = index.and_then(|index| p.gear.get(index));
            if let Some(n) = remaining.get_mut(&id).filter(|n| **n > 0) {
                *n -= 1;
                loot.push(item(book, id, 1, at, piece));
            }
            if let Some(i) = index {
                decoded = decoded.max(i.saturating_add(1));
            }
        }
        // Historical checkpoints had no pickup timestamps for equipment.
        for piece in p.gear.iter().skip(decoded) {
            if let Some(n) = remaining.get_mut(&piece.id).filter(|n| **n > 0) {
                *n -= 1;
                loot.push(item(
                    book,
                    piece.id,
                    1,
                    *last.get(&piece.id).unwrap_or(&s.last),
                    Some(piece),
                ));
            }
        }
    }
    for (&id, &qty) in &s.loot {
        drops.push(json!({"item_id":id,"name":book.name(id),"quantity":qty}));
        let n = remaining[&id];
        if n > 0 {
            let mut row = item(book, id, n, *last.get(&id).unwrap_or(&s.last), None);
            if !book.rules.drop_tiers {
                if let Some(peak) = largest.get(&id) {
                    let notable = row["excluded"] != true
                        && row["unit"].as_f64().unwrap_or_default() * (*peak as f64) >= 500_000.;
                    row["notable"] = json!(notable);
                }
                // Tracker.summarize combines stacks by copying the first
                // event and OR-ing only notable. A large total must not
                // create a pickup notification that never fired.
                if let Some(&count) = first.get(&id) {
                    let amount = row["unit"].as_f64().map(|unit| unit * count as f64);
                    row["alert"] = json!(
                        row["excluded"] != true && crate::alerts::tier(id, amount, false) >= 2
                    );
                }
            }
            loot.push(row)
        }
    }
    loot.sort_by(|a, b| {
        b["t"]
            .as_f64()
            .unwrap_or_default()
            .total_cmp(&a["t"].as_f64().unwrap_or_default())
    });
    order(&mut loot, "value");
    order(&mut drops, "quantity");
    let bags = state.and_then(|s| s.bag.as_ref()).map(|b| b.totals());
    let ids = s
        .consumption
        .keys()
        .chain(s.loot.keys().filter(|&&i| i / 1000000 == 2))
        .copied()
        .collect::<BTreeSet<_>>();
    let mut used=ids.into_iter().map(|id|{
    let n=s.consumption.get(&id).copied().unwrap_or_default();
    let per=(s.active>0.).then(||n as f64*3600./s.active);
    let left=bags.as_ref().map(|m|m.get(&id).copied().unwrap_or(0));
    let mins=per.filter(|v|*v>0.).zip(left).map(|(rate,q)|q as f64*60./rate);
    json!({"item_id":id,"name":book.name(id),"used":n,"acquired":s.loot.get(&id).copied().unwrap_or_default(),"cost":n as f64*book.price(id,true).unwrap_or(0.),"per_hour":per,"remaining":left,"minutes_left":mins,"excluded":book.rules.exclude_enabled&&book.rules.exclude_used.contains(&id)})
 }).collect::<Vec<_>>();
    order(&mut used, "used");
    order(&mut used, "cost");
    data["consumables"] = Value::Array(used);
    data["loot"] = Value::Array(loot);
    data["drops"] = Value::Array(drops);
    data["excluded"] = json!({"loot":[],"used":[]});
    data["item_names"] = json!({});
    if book.rules.exclude_enabled {
        data["excluded"] = json!({"loot":book.rules.exclude_loot,"used":book.rules.exclude_used});
        let mut names = json!({});
        for &id in book
            .rules
            .exclude_loot
            .iter()
            .chain(&book.rules.exclude_used)
        {
            names[id.to_string()] = book.name(id).into();
        }
        data["item_names"] = names
    }
}
fn skills(map: &BTreeMap<u32, u64>) -> Value {
    let mut rows = map
        .iter()
        .map(|(&id, &n)| {
            let name = if id == 0 {
                "普通攻击".into()
            } else {
                crate::assist::name(id as i32)
            };
            json!({"skill":id,"name":name,"follow_up":follow(id),"count":n})
        })
        .collect::<Vec<_>>();
    order(&mut rows, "count");
    Value::Array(rows)
}
#[test]
fn overlay_pickups_remain_individual_and_newest_first() {
    let mut s = Segment::default();
    s.loot.insert(2020027, 10);
    for i in 1..=10 {
        s.track
            .push(i as f64, crate::ledger::Event::Item(2020027, 1));
    }
    let mut v = json!({});
    goods(&mut v, &s, &Book::default(), &[(&s, 10.)], None);
    assert_eq!(v["recent"].as_array().unwrap().len(), 8);
    assert_eq!(v["recent"][0]["t"], 10.);
    assert_eq!(v["recent"][7]["value"], 750.);
    assert_eq!(v["loot"][0]["value"], 7500.);
}
fn combat(v: &mut Value, s: &Segment, book: &Book) {
    let m = &s.combat;
    let attack_count = s
        .skills
        .iter()
        .filter(|(id, _)| !follow(**id))
        .map(|(_, n)| n)
        .sum::<u64>();
    let damage = (m.measured || m.hits > 0 || m.damage > 0).then_some(m.damage);
    let average = damage
        .filter(|_| s.active > 0. && m.partial == 0)
        .map(|n| n as f64 / s.active);
    let mut rows = vec![
        json!({"character_id":0,"name":v["character"]["name"],"self":true,"away":false,"partial":m.partial!=0,"damage":damage,"hits":m.hits,"kills":s.kills,"average_dps":average,"exp_received":s.net_exp()}),
    ];
    if m.party_damage > 0 || m.party_hits > 0 || m.party_kills > 0 {
        rows.push(json!({"character_id":-1,"name":"队友合计","self":false,"away":false,"partial":true,"damage":m.party_damage,"hits":m.party_hits,"kills":m.party_kills,"average_dps":(s.active>0.).then(||m.party_damage as f64/s.active)}))
    }
    v["combat"] = Value::Array(rows);
    v["damage"] = json!(damage);
    v["average_dps"] = json!(average);
    v["attack_count"] = attack_count.into();
    v["attacks"] = skills(&s.skills);
    v["casts"] = skills(&s.casts);
    let mut mobs = s
        .mobs
        .iter()
        .map(|(&id,&kills)|{
          let name=book.mobs.get(&id).and_then(|m|m["name"].as_str()).map(str::to_owned).unwrap_or_else(||format!("#{id}"));
          let dist=s.distribution.get(&id);
          let samples=dist.map(|d|d.values().sum::<u64>()).unwrap_or_default();
          let counts=dist.into_iter().flatten().map(|(a,n)|json!({"attacks":a,"kills":n})).collect::<Vec<_>>();
          json!({"mob_id":id,"name":name,"kills":kills,"attack_samples":samples,"attack_distribution":counts})
        })
        .collect::<Vec<_>>();
    order(&mut mobs, "kills");
    v["mobs"] = Value::Array(mobs);
}
fn ground(s: &State, book: &Book, t: f64) -> Vec<Value> {
    let mut drops = Vec::new();
    for g in &s.ground {
        // The alert remains visible for one minute, including across a
        // portal. After that, keep only nearby or recently collected drops.
        let visible = t - g.at <= 60.
            || match g.gone {
                Some((when, _, _)) => t - when <= 15.,
                None => t - g.at <= 130. && g.map == s.location.map(|x| x.1),
            };
        if !visible {
            continue;
        }
        let id = g.item;
        // Tracker.drop_view refreshes the quote and name; alert visibility
        // and rank belong to the original sighting, even if prices arrive late.
        let value = book.ground_price(id, None).or(g.value);
        let mut row = json!({"object":g.object,"item_id":id,"name":book.name(id),"t":g.at,"map_id":g.map,"by_name":g.by_name,"value":value,"by":g.party.map(|p|if p{"party"}else{"me"}),"listed":g.listed,"alert":g.listed&&g.tier.is_none_or(|tier|tier>=2)});
        if let Some(tier) = g.tier {
            row["tier"] = tier.into()
        }
        if let Some((at, how, taker)) = g.gone {
            row["gone"] = at.into();
            row["how"] = how.into();
            row["taker_name"] = json!(g.taker_name);
            row["taker"] = json!(taker)
        }
        drops.push(row)
    }
    drops
}
pub fn character(s: &State, book: &Book, t: f64) -> Value {
    let mut buffs = s.desktop_buffs(t).collect::<Vec<_>>();
    for row in &mut buffs {
        if let Some(id) = row["item_id"].as_u64() {
            row["name"] = book.name(id as u32).into();
        }
    }
    let key = s
        .name
        .as_deref()
        .map(Value::from)
        .or_else(|| s.actor.map(Value::from));
    buffs.sort_by(|a, b| {
        a["seconds"]
            .as_f64()
            .partial_cmp(&b["seconds"].as_f64())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    json!({"key":key,"name":s.name,"level":(s.level>0).then_some(s.level),"job":s.job,"map_id":s.location.map(|v|v.1),"buffs":buffs,"pets":s.pets.view(t),"drops":ground(s,book,t)})
}
pub fn holdings(s: &State) -> Value {
    if s.balance.is_none() && s.bag.is_none() {
        return Value::Null;
    }
    // A local sequence is enough to disambiguate reconnects. Never expose
    // the TCP endpoints or the character name in the shopping snapshot.
    let mut value = json!({"session":s.generation.to_string(),"mesos":s.balance,"observed_at":s.observed as u64,"revision":s.revision,"categories":[],"items":[]});
    if let Some(b) = &s.bag {
        value["categories"] = json!([2, 3, 4]);
        value["items"] = Value::Array(
            b.totals()
                .into_iter()
                .map(|(id, n)| json!({"item_id":id,"quantity":n}))
                .collect(),
        );
        if let Some(gear) = b.gear.view() {
            value["equipment"] = Value::Array(gear)
        }
    }
    value
}
fn level_info(v: &mut Value, level: Option<u8>, xp: Option<u64>) {
    v["exp_now"] = json!(xp);
    let Some(limit) = level
        .and_then(|n| n.checked_sub(1))
        .and_then(|n| crate::profile::EXP.get(n as usize))
        .copied()
        .filter(|n| *n > 0)
    else {
        return;
    };
    let avg = v["exp_per_hour"].as_f64().filter(|a| *a != 0.);
    v["percent_per_hour"] = json!(avg.map(|a| a / limit as f64 * 100.));
    if let Some(x) = xp {
        v["exp_percent"] = json!(x as f64 / limit as f64 * 100.);
        // Tracker.summarize falls back only for a zero or absent recent
        // rate. The desktop renders a negative ETA as unknown after death.
        let rate = v["exp_per_hour_5m"].as_f64().filter(|a| *a != 0.).or(avg);
        v["eta_seconds"] = json!(rate.map(|a| (limit as f64 - x as f64) / a * 3600.))
    }
}

#[test]
fn death_does_not_show_a_positive_eta_from_an_older_average() {
    let mut v = json!({"exp_per_hour":200., "exp_per_hour_5m":-10.});
    level_info(&mut v, Some(1), Some(1));
    assert!(v["eta_seconds"].as_f64().unwrap() < 0.);
    v["exp_per_hour_5m"] = json!(0.);
    level_info(&mut v, Some(1), Some(1));
    assert!(v["eta_seconds"].as_f64().unwrap() > 0.);
    v["exp_per_hour"] = json!(0.);
    level_info(&mut v, Some(1), Some(1));
    assert!(v["eta_seconds"].is_null() && v["percent_per_hour"].is_null());
    level_info(&mut v, None, Some(42));
    assert_eq!(v["exp_now"], 42);
}
fn segment_row(p: &Segment, d: f64, book: &Book) -> Value {
    let buffs = p
        .buffs
        .iter()
        .filter(|(_, v)| **v >= 1.)
        .map(|(&id, &v)| (id, (v * 10.).round_ties_even() / 10.))
        .collect::<BTreeMap<_, _>>();
    json!({
        "map_id":p.map,"map_name":p.map.and_then(|k|book.map_name(k)),
        "level":p.level,"job":p.job,"started_at":p.start,
        "active_seconds":(d*10.).round_ties_even()/10.,
        "exp":p.exp,"kills":p.kills,"mesos":p.mesos,
        "drops":p.loot,"mobs":p.mobs,"buffs":buffs,"buff_totals":p.buff_totals,
        "max_hit":p.max_hit,"mp_cost":p.mp_cost,
        "seen_kills":p.seen_kills,"seen_drops":p.seen_drops
    })
}
pub fn row(
    s: &Segment,
    summary: &Stats,
    book: &Book,
    status: &str,
    live: Option<&State>,
    t: f64,
) -> Value {
    let active = status == "active";
    let mut consumed = 0.;
    let mut parts = vec![];
    for (i, &key) in s.indices.iter().enumerate() {
        if let Some(p) = summary.segments.get(key) {
            let n = if i + 1 == s.indices.len() {
                (s.active - consumed).max(0.)
            } else {
                p.duration()
            };
            parts.push((p, n));
            consumed += n
        }
    }
    if parts.is_empty() {
        parts.push((s, s.active))
    }
    let level = live.map(|l| l.level).filter(|n| *n > 0).or(s.level);
    let name = live.and_then(|l| l.name.as_deref()).or(s.name.as_deref());
    let key = name.map(Value::from).or_else(|| s.actor.map(Value::from));
    let job = live.and_then(|l| l.job).or(s.job);
    let job_name = job.map(|id| {
        crate::repair::JOBS
            .iter()
            .find(|(k, _)| *k == id)
            .map_or_else(|| format!("职业 {id}"), |(_, name)| name.to_string())
    });
    let (loot, cost, pending) = book.value(s, summary);
    let net = s.mesos as f64 + loot - cost - s.mesos_spent as f64;
    let rate = |v: f64| (s.active > 0.).then(|| v * 3600. / s.active);
    let mut v = json!({"id":crate::services::run_id(s.start,s.indices.first().copied().unwrap_or_default()),"status":status,"character":{"key":key,"name":name,"level":level,"job":job},"level":level,"job_name":job_name,"level_start":parts[0].0.level,"map_id":s.map,"map_name":s.map.and_then(|k|book.map_name(k)),"started_at":s.start,"ended_at":(status=="ended").then_some(s.last),"active_seconds":s.active.round_ties_even(),"idle_seconds":(t-s.start-s.active).max(0.).round_ties_even(),"exp":s.net_exp(),"exp_per_hour":(s.active>=30.).then(||s.net_exp() as f64*3600./s.active),"exp_lost":s.lost,"deaths":s.deaths,"exp_bridged":s.bridged,"gaps":s.bag_gaps,"kills":s.kills,"kills_per_hour":rate(s.kills as f64),"kills_estimated":s.kills_estimated});
    let extra = json!({"mesos":s.mesos,"mesos_spent":s.mesos_spent,"item_value":loot,"basic_value":book.basic(s),"consume_cost":cost,"net":net,"net_per_hour":rate(net),"cash_per_hour":rate(s.mesos as f64),"pending_prices":pending,"hp_lost":s.combat.hp_lost,"hp_drops":s.hp_drops,"pet_used":s.pet_uses,"buffs":[],"pets":[],"recent":[],"segments":Segment::map_sections(parts.iter().copied()).iter().map(|p|segment_row(p,p.active,book)).collect::<Vec<_>>()});
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let linked = |i: usize| {
        summary
            .segments
            .get(i)
            .map(|seg| (crate::services::run_id(seg.start, i), seg.start))
    };
    let chain = s.chain.and_then(linked);
    v["chain"] = json!(chain.as_ref().map(|c| &c.0));
    v["chain_started"] = json!(chain.as_ref().map(|c| c.1));
    v["previous_id"] = json!(s.previous.and_then(linked).map(|c| c.0));
    v["pause_reason"] = if status == "paused" {
        json!(summary.pause_reason(s.ledger_id()))
    } else {
        Value::Null
    };
    goods(&mut v, s, book, &parts, live);
    combat(&mut v, s, book);
    let mut finds=s.finds.iter().enumerate().map(|(i,&(at,id,party))|{
        let price=book.ground_price(id, s.find_pieces.get(&i));
        json!({"t":at,"name":book.name(id),"item_id":id,"by":party.map(|p|if p{"party"}else{"me"}),"by_name":s.find_names.get(&i),"value":price})
    }).take(100).collect::<Vec<_>>();
    order(&mut finds, "value");
    v["finds"] = Value::Array(finds);
    // Keep the same shape for ended runs and paused characters without a
    // live connection. An absent vital or EXP sample never means zero.
    for field in [
        "party_known",
        "vitals",
        "exp_now",
        "exp_percent",
        "eta_seconds",
        "percent_per_hour",
    ] {
        v[field] = Value::Null;
    }
    v["in_combat"] = Value::Bool(false);
    v["channel_change"] = if v["pause_reason"] == "disconnect" {
        json!(["capture"])
    } else {
        json!([])
    };
    if active {
        let mut reasons = vec![];
        if let Some(l) = live {
            if l.actor.is_none() {
                reasons.push("identity")
            }
            if t - s.start > 60. && l.client_at.is_none_or(|a| t - a > 60.) {
                reasons.push("attacks")
            }
            if t - s.start > 30. && l.bag.is_none() {
                reasons.push("bags")
            }
        } else if t - s.last > 15. {
            reasons.push("capture")
        }
        v["channel_change"] = json!(reasons);
    }
    crate::timeline::fill(&mut v, s, &parts, book, active, t);
    crate::party::fill(&mut v, s, live, t, active);
    level_info(&mut v, level, live.and_then(|l| l.experience));
    if let Some(l) = live {
        let c = character(l, book, t);
        v["buffs"] = c["buffs"].clone();
        v["pets"] = c["pets"].clone();
        v["in_combat"] = json!(l.fighting(summary, t));
        if let Some([hp, max]) = l.hp {
            v["vitals"] = json!({"hp":hp,"max_hp":max,"mp":l.mp.map(|x|x[0]),"max_mp":l.mp.map(|x|x[1]),"danger":l.assist.danger(max)})
        }
    }
    v
}

#[test]
fn repeated_equipment_and_unknown_rolls_keep_their_own_timestamps_and_attributes() {
    use crate::ledger::Event;
    let mut s = Stats::default();
    let mut book = Book::default();
    std::sync::Arc::make_mut(&mut book.rules).drop_tiers = false;
    let id = 1000001;
    for i in 1..=3 {
        s.account(Some(9), i as f64, Event::Gain(10));
    }
    for (t, roll) in [(4., Some(3)), (4.2, None), (4.4, Some(7))] {
        s.account(Some(9), t, Event::Item(id, 1));
        if let Some(n) = roll {
            let mut piece = Piece {
                id,
                mask: 1,
                ..Default::default()
            };
            piece.fields[0] = n;
            s.account(Some(9), t, Event::Gear(piece));
        }
    }
    s.account(Some(9), 5., Event::Item(2020027, 400));
    s.account(Some(9), 6., Event::Item(2020027, 400));
    let run = s.current_run(10.).unwrap();
    let v = row(&run, &s, &book, "active", None, 10.);
    assert_eq!(v["recent"][2]["stats"][0]["value"], 7);
    assert!(v["recent"][3]["stats"].is_null());
    assert_eq!(v["recent"][4]["stats"][0]["value"], 3);
    let loot = v["loot"].as_array().unwrap();
    let stack = loot.iter().find(|r| r["item_id"] == 2020027).unwrap();
    assert_eq!(stack["quantity"], 800);
    assert_eq!(stack["value"], 600000.);
    assert_eq!(stack["notable"], false);
    assert_eq!(stack["alert"], false);
    assert_eq!(stack["basis"], "按回复量");
    s.account(Some(9), 11., Event::Item(2020027, 750));
    let later = row(&s.current_run(12.).unwrap(), &s, &book, "active", None, 12.);
    let stack = &later["loot"][0];
    assert_eq!(stack["notable"], true);
    assert_eq!(stack["alert"], false);
    assert_eq!(later["recent"][0]["alert"], true);
    let gear = loot
        .iter()
        .filter(|r| r["item_id"] == id)
        .collect::<Vec<_>>();
    assert_eq!(gear.len(), 3);
    assert_eq!(gear[0]["t"], 4.4);
    assert_eq!(gear[1]["t"], 4.2);
    assert_eq!(gear[2]["t"], 4.);
}

#[test]
fn closing_exclusions_are_local_and_not_retroactive_or_used_for_public_map_values() {
    use crate::ledger::Event;
    for on in [false, true] {
        let mut s = Stats::default();
        let item = 2020027;
        let rules = std::sync::Arc::make_mut(&mut s.rules);
        rules.exclude_enabled = on;
        rules.exclude_loot.insert(item);
        rules.exclude_used.insert(item);
        for i in 1..=3 {
            s.account(Some(1), i as f64, Event::Gain(10));
        }
        s.account(Some(1), 4., Event::Item(item, 2));
        s.account(Some(1), 5., Event::Used(item, 1, false));
        s.control("end", 70.);
        let bytes = serde_json::to_vec(&s.runs[0]).unwrap();
        let saved: Segment = serde_json::from_slice(&bytes).unwrap();
        let mut book = Book::default();
        let changed = std::sync::Arc::make_mut(&mut book.rules);
        changed.exclude_enabled = !on;
        changed.exclude_loot.insert(item);
        changed.exclude_used.insert(item);
        let local = row(&saved, &s, &book, "ended", None, saved.last);
        assert_eq!(local["loot"][0]["excluded"], on);
        assert_eq!(local["consumables"][0]["excluded"], on);
        assert_eq!(local["recent"][0]["excluded"], on);
        assert_eq!(local["item_value"], if on { 0. } else { 1500. });
        assert_eq!(local["consume_cost"], if on { 0. } else { 750. });
        assert_eq!(local["timeline"]["net"][0], if on { 0 } else { 750 });
        assert_eq!(book.map_value(&saved), (1500, 750, 0));
        assert_eq!(book.rules.exclude_enabled, !on);
    }
}

#[test]
fn map_split_keeps_the_previous_maps_exclusions() {
    use crate::ledger::Event::*;
    let mut s = Stats::default();
    let item = 2020027;
    let rules = std::sync::Arc::make_mut(&mut s.rules);
    rules.exclude_enabled = true;
    rules.exclude_loot.insert(item);
    for (id, at) in [(5, 1.), (6, 80.)] {
        s.account(Some(7), at, Map(id, false));
        for i in 1..=3 {
            s.account(Some(7), at + i as f64, Gain(10));
        }
        s.account(Some(7), at + 4., Kill(0));
        s.account(Some(7), at + 5., Item(item, 1));
    }
    std::sync::Arc::make_mut(&mut s.rules).exclude_enabled = false;
    let book = Book::default();
    let (live, prior) = s.live_records(90.);
    assert_eq!(book.value(&live[0], &s).0, 750.);
    assert_eq!(book.value(&prior[0], &s).0, 0.);
    s.control("end", 150.);
    assert_eq!(book.value(&s.runs[0], &s).0, 0.);
    assert_eq!(book.value(&s.runs[1], &s).0, 750.);
}
