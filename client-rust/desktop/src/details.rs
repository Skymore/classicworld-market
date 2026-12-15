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
pub fn item(book: &Book, id: u32, qty: u64, t: f64, piece: Option<&Piece>) -> Value {
    let price = piece
        .and_then(|p| book.gear(p))
        .or_else(|| book.rules.override_for(id, false))
        .or_else(|| book.price(id, false).map(|v| (v, book.basis(id))));
    let unit = price.map(|x| x.0);
    let excluded = book.rules.exclude_enabled && book.rules.exclude_loot.contains(&id);
    let tiers = book.rules.drop_tiers;
    let tier = crate::alerts::tier(id, unit, tiers);
    let value = unit.unwrap_or_default() * qty as f64;
    let notable = !excluded && if tiers { tier >= 4 } else { value >= 500000. };
    let mut v = json!({"item_id":id,"name":book.name(id),"quantity":qty,"t":t,"kind":"loot","priced":!excluded&&unit.is_some(),"unit":unit.unwrap_or_default(),"value":value,"basis":price.map(|x|x.1),"notable":notable,"alert":!excluded&&(tier>=2||!tiers&&notable),"excluded":excluded});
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
    let mut loot = Vec::new();
    let mut drops = Vec::new();
    let mut remaining = s.loot.clone();
    let mut last = BTreeMap::new();
    for (p, _) in parts {
        for &(at, id, _) in &p.track.recent {
            let val = last.entry(id).or_insert(at);
            *val = at.max(*val)
        }
    }
    // Preserve pickup order for the overlay. Aggregated stacks are for
    // accounting only and would overstate the value of a single pickup.
    let mut gear = BTreeMap::<u32, Vec<&Piece>>::new();
    for p in &s.gear {
        gear.entry(p.id).or_default().push(p);
    }
    let recent = parts
        .iter()
        .rev()
        .flat_map(|(p, _)| p.track.recent.iter())
        .take(8)
        .map(|&(when, id, n)| {
            let piece = gear.get_mut(&id).and_then(Vec::pop);
            item(book, id, n, when, piece)
        })
        .collect();
    data["recent"] = Value::Array(recent);
    for p in &s.gear {
        if let Some(n) = remaining.get_mut(&p.id).filter(|n| **n > 0) {
            *n -= 1;
            loot.push(item(
                book,
                p.id,
                1,
                *last.get(&p.id).unwrap_or(&s.last),
                Some(p),
            ))
        }
    }
    for (&id, &qty) in &s.loot {
        drops.push(json!({"item_id":id,"name":book.name(id),"quantity":qty}));
        let n = remaining[&id];
        if n > 0 {
            loot.push(item(book, id, n, *last.get(&id).unwrap_or(&s.last), None))
        }
    }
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
    order(&mut used, "cost");
    data["consumables"] = Value::Array(used);
    data["loot"] = Value::Array(loot);
    data["drops"] = Value::Array(drops);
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
    let average = (s.active > 0.).then(|| m.damage as f64 / s.active);
    let mut rows = vec![
        json!({"character_id":0,"name":v["character"]["name"],"self":true,"away":false,"partial":m.partial!=0,"damage":m.damage,"hits":m.hits,"kills":s.kills,"average_dps":average,"exp_received":s.net_exp()}),
    ];
    if m.party_damage > 0 || m.party_hits > 0 || m.party_kills > 0 {
        rows.push(json!({"character_id":-1,"name":"队友合计","self":false,"away":false,"partial":true,"damage":m.party_damage,"hits":m.party_hits,"kills":m.party_kills,"average_dps":(s.active>0.).then(||m.party_damage as f64/s.active)}))
    }
    v["combat"] = Value::Array(rows);
    v["damage"] = m.damage.into();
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
        if t - g.at > 150. || g.gone.is_some_and(|(when, _, _)| t - when > 5.) {
            continue;
        }
        let id = g.item;
        let value = book.price(id, false);
        let tier = crate::alerts::tier(id, value, book.rules.drop_tiers);
        if tier == 0 {
            continue;
        }
        let listed = g.party != Some(true) || book.rules.drop_party;
        let mut row = json!({"object":g.object,"item_id":id,"name":book.name(id),"t":g.at,"value":value,"by":g.party.map(|p|if p{"party"}else{"me"}),"listed":listed,"alert":listed&&tier>=2});
        if book.rules.drop_tiers {
            row["tier"] = tier.into()
        }
        if let Some((at, how, taker)) = g.gone {
            row["gone"] = at.into();
            row["how"] = how.into();
            row["taker"] = json!(taker)
        }
        drops.push(row)
    }
    drops
}
pub fn character(s: &State, book: &Book, t: f64) -> Value {
    let mut buffs = s.desktop_buffs(t).collect::<Vec<_>>();
    buffs.sort_by(|a, b| {
        a["seconds"]
            .as_f64()
            .partial_cmp(&b["seconds"].as_f64())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    json!({"name":s.name,"level":s.level,"job":s.job,"map_id":s.location.map(|v|v.1),"buffs":buffs,"pets":s.pets.view(t),"drops":ground(s,book,t)})
}
pub fn holdings(s: &State) -> Value {
    if s.balance.is_none() && s.bag.is_none() {
        return Value::Null;
    }
    let mut value = json!({"mesos":s.balance,"observed_at":s.observed,"revision":s.revision,"categories":[],"items":[]});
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
    let Some(limit) = level
        .and_then(|n| n.checked_sub(1))
        .and_then(|n| crate::profile::EXP.get(n as usize))
        .copied()
        .filter(|n| *n > 0)
    else {
        return;
    };
    let avg = v["exp_per_hour"].as_f64();
    v["percent_per_hour"] = json!(avg.map(|a| a * 100. / limit as f64));
    if let Some(x) = xp.filter(|&n| n <= limit) {
        v["exp_now"] = x.into();
        v["exp_percent"] = json!(x as f64 * 100. / limit as f64);
        let rate = v["exp_per_hour_5m"].as_f64().filter(|a| *a > 0.).or(avg);
        v["eta_seconds"] = json!(rate
            .filter(|a| *a > 0.)
            .map(|a| (limit - x) as f64 * 3600. / a))
    }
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
    let level = live.map(|l| l.level).or(s.level);
    let job = live.and_then(|l| l.job).or(s.job);
    let job_name = job.map(|id| {
        crate::repair::JOBS
            .iter()
            .find(|(k, _)| *k == id)
            .map_or_else(|| format!("职业 {id}"), |(_, name)| name.to_string())
    });
    let (loot, cost, pending) = book.value(s);
    let net = s.mesos as f64 + loot as f64 - cost as f64 - s.mesos_spent as f64;
    let rate = |v: f64| (s.active > 0.).then(|| v * 3600. / s.active);
    let mut v = json!({"id":crate::services::run_id(s.start,s.indices.first().copied().unwrap_or_default()),"status":status,"character":{"key":null,"name":live.and_then(|l|l.name.as_ref()),"level":level,"job":job},"level":level,"job_name":job_name,"level_start":parts[0].0.level,"map_id":s.map,"map_name":s.map.and_then(|k|book.maps.get(&k)).map(|m|&m["name"]),"started_at":s.start,"ended_at":(status=="ended").then_some(s.last),"active_seconds":s.active,"idle_seconds":(t-s.start-s.active).max(0.),"exp":s.net_exp(),"exp_per_hour":(s.active>=30.).then(||s.net_exp() as f64*3600./s.active),"exp_lost":s.lost,"deaths":s.deaths,"exp_bridged":s.bridged,"gaps":s.estimated_changes,"kills":s.kills,"kills_per_hour":rate(s.kills as f64),"kills_estimated":false});
    let extra = json!({"mesos":s.mesos,"mesos_spent":s.mesos_spent,"item_value":loot,"basic_value":book.basic(s),"consume_cost":cost,"net":net,"net_per_hour":rate(net),"cash_per_hour":rate(s.mesos as f64),"pending_prices":pending,"hp_lost":s.combat.hp_lost,"hp_drops":s.hp_drops,"pet_used":s.pet_uses,"buffs":[],"pets":[],"recent":[],"segments":parts.iter().map(|(p,d)|json!({"map_id":p.map,"level":p.level,"job":p.job,"started_at":p.start,"active_seconds":d,"exp":p.exp,"kills":p.kills,"mesos":p.mesos})).collect::<Vec<_>>()});
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    v["pause_reason"] = json!(summary.pause_reason(s.actor));
    goods(&mut v, s, book, &parts, live);
    combat(&mut v, s, book);
    let mut finds=s.finds.iter().filter_map(|&(at,id,party)|{
        let price=book.price(id,false);
        (crate::alerts::tier(id,price,book.rules.drop_tiers)>0).then(||json!({"t":at,"name":book.name(id),"item_id":id,"by":party.map(|p|if p{"party"}else{"me"}),"value":price}))
    }).take(100).collect::<Vec<_>>();
    order(&mut finds, "value");
    v["finds"] = Value::Array(finds);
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
    crate::timeline::fill(&mut v, s, &parts, book, active);
    crate::party::fill(&mut v, s, live, t, active);
    level_info(&mut v, level, live.and_then(|l| l.experience));
    if let Some(l) = live {
        let c = character(l, book, t);
        v["buffs"] = c["buffs"].clone();
        v["pets"] = c["pets"].clone();
        v["in_combat"] = json!((0.0..=10.).contains(&(t - l.assist.combat)));
        if let Some([hp, max]) = l.hp {
            let worst = f64::from(l.assist.max_loss[0].max(l.assist.history[0]));
            let share = 0.4 * f64::from(max);
            let danger = if worst > 0. {
                f64::from(max).min(worst.max((1.5 * worst).min(share)))
            } else {
                share
            };
            v["vitals"] = json!({"hp":hp,"max_hp":max,"mp":l.mp.map(|x|x[0]),"max_mp":l.mp.map(|x|x[1]),"danger":danger.round_ties_even() as u32})
        }
    }
    v
}
