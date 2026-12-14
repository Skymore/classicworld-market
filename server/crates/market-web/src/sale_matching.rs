//! Conservative inferred cross-source duplicates. Never erase raw evidence.
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use sqlx::PgConnection;

const WINDOW_MICROS: i64 = 6 * 3600 * 1_000_000;

type MatchKey = (i32, String, u64, String);

// PostgreSQL float8 equality treats -0 and 0 as equal.
fn price_bits(p: f64) -> u64 {
    if p == 0.0 {
        0f64.to_bits()
    } else {
        p.to_bits()
    }
}

/// Called inside a transaction, before computing statistics. Rebuilding
/// just these items handles either arrival order, replay and owner enrichment.
///
/// Rule: same item, seller (observed owner, else shop owner), unit price and
/// unit, within 6 hours; nearest pairs win one-to-one. Each side is read with
/// its own index and paired in memory: a single SQL join let the planner walk
/// every sale by shop and held the write lock for minutes on busy items.
/// (sale id, item, detected at µs, observation, slot, shop, unit price, price unit).
type CollectorSale = (
    i64,
    i32,
    i64,
    Option<i64>,
    Option<i32>,
    Option<i64>,
    Option<f64>,
    Option<String>,
    Option<String>, // seller fallback for market_sales
    Option<String>, // unit override for market_sales
);

type CozyRows = HashMap<MatchKey, Vec<(i64, i64)>>;
type CozyPair = (i64, i64, i64, i32);

/// Look up just the few Cozy observations that can match this sale.
/// The final sort below is independent of hash and query iteration order.
fn cozy_candidates(
    rows: &CozyRows,
    candidates: &mut Vec<CozyPair>,
    key: &MatchKey,
    at: i64,
    canonical: i64,
) {
    if let Some(group) = rows.get(key) {
        let start = group.partition_point(|r| r.0 < at - WINDOW_MICROS);
        for &(other_at, id) in group[start..].iter().take_while(|r| r.0 <= at + WINDOW_MICROS) {
            candidates.push(((other_at - at).abs(), id, canonical, key.0));
        }
    }
}

const MATCH_LOCK: i32 = 82739123;

/// Synchronous writers already hold the global write lock. Never wait for
/// a background history scan while blocking every other market upload.
pub(crate) async fn try_lock_items(conn: &mut PgConnection, items: &[i32]) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT NOT EXISTS (
             SELECT FROM unnest($1::int[]) AS t(item)
             WHERE NOT pg_try_advisory_xact_lock($2, item)
         )",
    )
    .bind(items)
    .bind(MATCH_LOCK)
    .fetch_one(conn)
    .await
}

pub async fn reconcile(conn: &mut PgConnection, items: &[i32]) -> sqlx::Result<()> {
    // The background stats worker runs outside the market write lock. A CLI
    // import can otherwise read the same old pairs and insert them twice.
    // Serialize only overlapping items, in a consistent order. Keep this a
    // separate statement so READ COMMITTED takes a fresh snapshot after waiting.
    sqlx::query(
        "SELECT pg_advisory_xact_lock($2, item)
         FROM (SELECT DISTINCT item FROM unnest($1::int[]) AS t(item) ORDER BY item) ordered",
    )
    .bind(items)
    .bind(MATCH_LOCK)
    .execute(&mut *conn)
    .await?;
    let mut collector: Vec<CollectorSale> =
        sqlx::query_as(
            "SELECT id,item_id,(extract(epoch FROM detected_at)*1000000)::bigint,observation_id,slot,shop_id,
                    market_unit_price(item_id,price,bundle),market_price_unit(item_id),source_seller,source_unit
             FROM sales WHERE source='collector' AND item_id=ANY($1) AND shop_id IS NOT NULL",
        )
        .bind(items)
        .fetch_all(&mut *conn)
        .await?;
    // Under the per-item locks, the collector observations and
    // unmatched MesoWatch rows below are exactly the two sides of
    // market_sales needed by Cozy. Avoid a second history scan with two
    // anti-joins and two owner joins for every updated item.
    let cozy: Vec<(i64, i32, String, f64, String, i64)> = sqlx::query_as(
        "SELECT id,item_id,source_seller,source_price,source_unit,
                (extract(epoch FROM detected_at)*1000000)::bigint
         FROM sales WHERE source='cozy' AND item_id=ANY($1)
           AND NULLIF(btrim(source_seller),'') IS NOT NULL")
        .bind(items).fetch_all(&mut *conn).await?;
    let mut cozy_rows = CozyRows::new();
    for (id, item, seller, price, unit, at) in cozy {
        cozy_rows.entry((item, seller, price_bits(price), unit)).or_default().push((at, id));
    }
    for group in cozy_rows.values_mut() {
        group.sort_unstable();
    }
    let mut cozy_pairs = Vec::new();
    if collector.is_empty() && cozy_rows.is_empty() {
        replace(conn, items, Vec::new()).await?;
        return reconcile_cozy(conn, items, cozy_pairs).await;
    }
    // Each candidate shares its item with both sales. Sales from different
    // items can never compete for one link, so only the within-item source
    // key order matters. This preserves database collation and NULLS LAST
    // while allowing an incremental sort on the item-ordered index.
    let external: Vec<(i64, i32, String, f64, String, i64, i64, bool)> = sqlx::query_as(
        "SELECT id,item_id,source_seller,source_price,COALESCE(source_unit,market_price_unit(item_id)),
                (extract(epoch FROM detected_at)*1000000)::bigint,dense_rank() OVER (PARTITION BY item_id ORDER BY source_key),
                source_unit IS NOT NULL
         FROM sales WHERE source='mesowatch' AND item_id=ANY($1)
           AND NULLIF(btrim(source_seller),'') IS NOT NULL
           AND source_price IS NOT NULL",
    )
    .bind(items)
    .fetch_all(&mut *conn)
    .await?;
    let mut groups: HashMap<MatchKey, Vec<(i64, i64, i64)>> = HashMap::new();
    for (id, item, seller, price, unit, at, key_rank, has_unit) in external {
        if !has_unit {
            cozy_candidates(&cozy_rows, &mut cozy_pairs, &(item, seller, price_bits(price), unit), at, id);
            continue;
        }
        groups
            .entry((item, seller, price_bits(price), unit))
            .or_default()
            .push((at, key_rank, id));
    }
    for g in groups.values_mut() {
        g.sort_unstable();
    }
    // A collector row cannot match either feed without a price and a
    // timestamp in range. Filter before random reads of shops and owners.
    // Keep units and exact names for the full comparison below.
    let mut times: HashMap<(i32, u64), Vec<i64>> = HashMap::new();
    for (key, rows) in &groups {
        times.entry((key.0, key.2)).or_default().extend(rows.iter().map(|r| r.0));
    }
    for (key, rows) in &cozy_rows {
        times.entry((key.0, key.2)).or_default().extend(rows.iter().map(|r| r.0));
    }
    for stamps in times.values_mut() {
        stamps.sort_unstable();
    }
    collector.retain(|row| {
        let Some(price) = row.6 else { return false };
        let Some(stamps) = times.get(&(row.1, price_bits(price))) else { return false };
        let start = stamps.partition_point(|&t| t < row.2 - WINDOW_MICROS);
        stamps.get(start).is_some_and(|&t| t <= row.2 + WINDOW_MICROS)
    });
    drop(times);

    let mut observation_ids: Vec<i64> = collector.iter().filter_map(|r| r.3).collect();
    observation_ids.sort_unstable();
    observation_ids.dedup();
    let owners: HashMap<i64, String> = sqlx::query_as(
        "SELECT observation_id,name FROM observation_shop_owners WHERE observation_id=ANY($1)",
    )
    .bind(&observation_ids)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    // sales.shop_id references shops. An observed owner always takes
    // precedence, so only read shops for observations without one.
    let mut shop_ids: Vec<i64> = collector.iter()
        .filter(|r| !r.3.is_some_and(|o| owners.contains_key(&o)))
        .filter_map(|r| r.5)
        .collect();
    shop_ids.sort_unstable();
    shop_ids.dedup();
    let shops: HashMap<i64, Option<String>> =
        sqlx::query_as("SELECT id,owner_name FROM shops WHERE id=ANY($1)")
            .bind(&shop_ids)
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .collect();

    struct Candidate {
        external: i64,
        collector: i64,
        item: i32,
        delta: i64,
        key_rank: i64,
        at: i64,
        observation: Option<i64>,
        slot: Option<i32>,
    }
    let mut candidates = Vec::new();
    let mut key = (0, String::new(), 0, String::new());
    for (id, item, at, observation, slot, shop, price, unit, fallback, unit_override) in collector {
        let (Some(price), Some(unit)) = (price, unit) else {
            continue;
        };
        let seller = observation.and_then(|o| owners.get(&o))
            .or_else(|| shop.and_then(|s| shops.get(&s)).and_then(Option::as_ref));
        if !cozy_rows.is_empty() {
            if let Some(name) = seller.or(fallback.as_ref()) {
                key.0 = item;
                key.1.clone_from(name);
                key.2 = price_bits(price);
                key.3.clone_from(unit_override.as_ref().unwrap_or(&unit));
                cozy_candidates(&cozy_rows, &mut cozy_pairs, &key, at, id);
            }
        }
        let Some(seller) = seller else { continue };
        key.0 = item;
        key.1.clone_from(seller);
        key.2 = price_bits(price);
        key.3 = unit;
        let Some(group) = groups.get(&key) else {
            continue;
        };
        let start = group.partition_point(|e| e.0 < at - WINDOW_MICROS);
        for &(e_at, key_rank, e_id) in group[start..]
            .iter()
            .take_while(|e| e.0 <= at + WINDOW_MICROS)
        {
            candidates.push(Candidate {
                external: e_id,
                collector: id,
                item,
                delta: (e_at - at).abs(),
                key_rank,
                at,
                observation,
                slot,
            });
        }
    }
    // ORDER BY delta,e.source_key,c.detected_at,c.observation_id,c.slot,c.id (NULLS LAST).
    fn nulls_last<T: Ord>(a: &Option<T>, b: &Option<T>) -> Ordering {
        match (a, b) {
            (Some(a), Some(b)) => a.cmp(b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    }
    candidates.sort_unstable_by(|a, b| {
        a.delta
            .cmp(&b.delta)
            .then(a.key_rank.cmp(&b.key_rank))
            .then(a.at.cmp(&b.at))
            .then_with(|| nulls_last(&a.observation, &b.observation))
            .then_with(|| nulls_last(&a.slot, &b.slot))
            .then(a.collector.cmp(&b.collector))
            .then(a.external.cmp(&b.external))
    });
    let mut external = HashSet::new();
    let mut collector = HashSet::new();
    let mut chosen = Vec::new();
    for c in candidates {
        // One native event can suppress at most one external event, even for
        // identical prices/quantities in several slots. Nearest pairs win.
        if external.contains(&c.external) || collector.contains(&c.collector) {
            continue;
        }
        external.insert(c.external);
        collector.insert(c.collector);
        chosen.push((c.external, c.collector, c.item, c.delta as f64 / 1e6));
    }
    if !cozy_rows.is_empty() {
        for (key, sales) in groups {
            if !cozy_rows.contains_key(&key) {
                continue;
            }
            for (at, _, id) in sales {
                if !external.contains(&id) {
                    cozy_candidates(&cozy_rows, &mut cozy_pairs, &key, at, id);
                }
            }
        }
    }
    replace(conn, items, chosen).await?;
    reconcile_cozy(conn, items, cozy_pairs).await
}

/// Match each Cozy row against one visible collector or MesoWatch event.
async fn reconcile_cozy(
    conn: &mut PgConnection,
    items: &[i32],
    mut candidates: Vec<CozyPair>,
) -> sqlx::Result<()> {
    candidates.sort_unstable();
    let mut used_cozy=HashSet::new();
    let mut used_other=HashSet::new();
    let mut chosen=Vec::new();
    for (delta,cozy_id,other_id,item) in candidates {
        if used_cozy.contains(&cozy_id) || used_other.contains(&other_id) { continue; }
        used_cozy.insert(cozy_id);
        used_other.insert(other_id);
        chosen.push((cozy_id,other_id,item,delta as f64/1e6));
    }
    let existing: Vec<(i64,i64,i32,f64)> = sqlx::query_as(
        "SELECT cozy_sale_id,canonical_sale_id,item_id,delta_seconds
         FROM cozy_sale_matches WHERE item_id=ANY($1)")
        .bind(items).fetch_all(&mut *conn).await?;
    let key = |r: &(i64,i64,i32,f64)| (r.0,r.1,r.2,r.3.to_bits());
    let wanted: HashSet<_> = chosen.iter().map(key).collect();
    let kept: HashSet<_> = existing.iter().map(key).collect();
    let stale: Vec<i64> = existing.iter().filter(|r| !wanted.contains(&key(r))).map(|r|r.0).collect();
    if !stale.is_empty() {
        sqlx::query("DELETE FROM cozy_sale_matches WHERE item_id=ANY($1) AND cozy_sale_id=ANY($2)")
            .bind(items).bind(&stale).execute(&mut *conn).await?;
    }
    let new: Vec<_> = chosen.into_iter().filter(|r| !kept.contains(&key(r))).collect();
    if !new.is_empty() {
        sqlx::query("INSERT INTO cozy_sale_matches(cozy_sale_id,canonical_sale_id,item_id,delta_seconds)
            SELECT * FROM UNNEST($1::bigint[],$2::bigint[],$3::int[],$4::float8[])")
            .bind(new.iter().map(|r|r.0).collect::<Vec<_>>())
            .bind(new.iter().map(|r|r.1).collect::<Vec<_>>())
            .bind(new.iter().map(|r|r.2).collect::<Vec<_>>())
            .bind(new.iter().map(|r|r.3).collect::<Vec<_>>())
            .execute(conn).await?;
    }
    Ok(())
}

/// Writes only the difference: rebuilding hundreds of busy items rewrote
/// ~250k unchanged rows per background pass (2026-11-17).
async fn replace(
    conn: &mut PgConnection,
    items: &[i32],
    chosen: Vec<(i64, i64, i32, f64)>,
) -> sqlx::Result<()> {
    let existing: Vec<(i64, i64, i32, f64)> = sqlx::query_as(
        "SELECT external_sale_id,collector_sale_id,item_id,delta_seconds
         FROM cross_source_sale_matches WHERE item_id=ANY($1)",
    )
    .bind(items)
    .fetch_all(&mut *conn)
    .await?;
    let key = |r: &(i64, i64, i32, f64)| (r.0, r.1, r.2, r.3.to_bits());
    let wanted: HashSet<_> = chosen.iter().map(key).collect();
    let kept: HashSet<_> = existing.iter().map(key).collect();
    let stale: Vec<i64> = existing
        .iter()
        .filter(|r| !wanted.contains(&key(r)))
        .map(|r| r.0)
        .collect();
    let chosen: Vec<_> = chosen
        .into_iter()
        .filter(|r| !kept.contains(&key(r)))
        .collect();
    if !stale.is_empty() {
        sqlx::query("DELETE FROM cross_source_sale_matches WHERE item_id=ANY($1) AND external_sale_id=ANY($2)")
            .bind(items)
            .bind(&stale)
            .execute(&mut *conn)
            .await?;
    }
    if !chosen.is_empty() {
        sqlx::query("INSERT INTO cross_source_sale_matches(external_sale_id,collector_sale_id,item_id,delta_seconds)
            SELECT * FROM UNNEST($1::bigint[],$2::bigint[],$3::int[],$4::float8[])")
            .bind(chosen.iter().map(|r| r.0).collect::<Vec<_>>())
            .bind(chosen.iter().map(|r| r.1).collect::<Vec<_>>())
            .bind(chosen.iter().map(|r| r.2).collect::<Vec<_>>())
            .bind(chosen.iter().map(|r| r.3).collect::<Vec<_>>())
            .execute(conn).await?;
    }
    Ok(())
}

/// Explicit historical backfill; commit/release the upload lock for each item.
pub async fn backfill(db: &sqlx::PgPool, now: f64) -> sqlx::Result<u64> {
    // Suppress redundant clock refreshes during the explicit historical pass.
    // This is the refresh coordinator, NOT the collector's write lock; uploads
    // still run between the individual item transactions below.
    let mut coordinator = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(crate::stats::WRITE_LOCK + 1)
        .execute(&mut *coordinator)
        .await?;
    let items: Vec<i32> = sqlx::query_scalar("SELECT DISTINCT e.item_id FROM sales e WHERE e.source IN ('mesowatch','cozy')
        AND EXISTS(SELECT 1 FROM sales c WHERE c.item_id=e.item_id AND c.source<>e.source) ORDER BY e.item_id")
        .fetch_all(db).await?;
    for item in items {
        let mut tx = db.begin().await?;
        crate::stats::lock_writes(&mut tx).await?;
        let as_of: f64 = sqlx::query_scalar("UPDATE market_state SET version=version+1 RETURNING COALESCE(extract(epoch FROM as_of)::float8,$1)")
            .bind(now).fetch_one(&mut *tx).await?;
        crate::stats::recompute_items(&mut tx, &[item], as_of, now, &Default::default()).await?;
        crate::realtime::notify_market(&mut tx, Some(&[item])).await?;
        tx.commit().await?;
        tokio::task::yield_now().await;
    }
    let count = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM cross_source_sale_matches")
        .fetch_one(db)
        .await?;
    coordinator.commit().await?;
    Ok(count as u64)
}
