use market_core::protocol::EQUIPMENT_FIELDS;
use serde_json::{json, Value};
use sqlx::PgConnection;

pub(super) fn only_tooltip_added(before: &Value, after: &Value) -> bool {
    if !before["raw"]["tt"].is_null() || normalize(&after["raw"]["tt"]).is_none() {
        return false;
    }
    let mut original = after.clone();
    let raw = original["raw"].as_object_mut().expect("validated tooltip");
    if before["raw"].get("tt").is_some() {
        raw.insert("tt".into(), Value::Null);
    } else {
        raw.remove("tt");
    }
    before == &original
}

fn normalize(tt: &Value) -> Option<Value> {
    let fields = tt.get("st")?.as_object()?;
    if fields.is_empty() {
        return None;
    }
    let mut stats = Vec::new();
    for (source, value) in fields {
        let key = match source.as_str() {
            "watk" => "weapon_attack",
            "matk" => "magic_attack",
            "wdef" => "weapon_defense",
            "mdef" => "magic_defense",
            "acc" => "accuracy",
            "eva" => "avoid",
            "crit_rate" => "critical_rate",
            "crit_dmg" => "critical_damage",
            key => key,
        };
        let label = if key == "knockback" {
            "击退率"
        } else {
            EQUIPMENT_FIELDS.iter().find(|(stat, _)| *stat == key)?.1
        };
        let value = u16::try_from(value.as_u64()?).ok()?;
        stats.push(json!({"key":key,"label":label,"value":value}));
    }
    stats.sort_by(|a, b| a["key"].as_str().cmp(&b["key"].as_str()));
    let slots = |key: &str| -> Option<Option<u8>> {
        match tt.get(key) {
            None | Some(Value::Null) => Some(None),
            Some(n) => Some(Some(u8::try_from(n.as_u64()?).ok()?)),
        }
    };
    let remaining = slots("sl")?;
    let capacity = slots("sn")?;
    if remaining
        .zip(capacity)
        .is_some_and(|(left, max)| left > max)
    {
        return None;
    }
    // Spent slots do not tell us how many scrolls succeeded.
    let enhancements = remaining
        .zip(capacity)
        .filter(|(left, max)| left == max && *max > 0)
        .map(|_| 0);
    Some(
        json!({"status":"candidate","parser":"mesowatch_tooltip","note":"MesoWatch 逐件属性",
                "stats":stats,"unknown_fields":[],"remaining_upgrades":remaining,"enhancements":enhancements}),
    )
}

/// Resolve only the current item's unclassified records. This also picks up
/// tooltips stored before support was added, including an equal-version listing.
pub(super) async fn assign(conn: &mut PgConnection, item: i32) -> sqlx::Result<bool> {
    let rows: Vec<(bool, String, Value)> = sqlx::query_as(
        "SELECT true,source_key,source_payload #> '{raw,tt}' FROM sales WHERE item_id=$1
         AND source='mesowatch' AND variant_id IS NULL AND (source_payload->'raw') ? 'tt'
         UNION ALL SELECT false,source_key,raw->'tt' FROM external_market_listings WHERE item_id=$1
         AND source='mesowatch' AND variant_id IS NULL AND raw ? 'tt'",
    )
    .bind(item)
    .fetch_all(&mut *conn)
    .await?;
    let mut variants = std::collections::BTreeMap::new();
    let mut links = Vec::new();
    for (sale, key, tt) in rows {
        if let Some(stats) = normalize(&tt) {
            let hash = super::digest(&stats);
            variants.entry(hash.clone()).or_insert(stats);
            links.push(json!({"sale":sale,"key":key,"hash":hash}));
        }
    }
    if links.is_empty() {
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO equipment_variants(item_id,stats_hash,stats)
                 SELECT $1,decode(key,'hex'),value FROM jsonb_each($2)
                 ON CONFLICT(item_id,stats_hash) DO NOTHING",
    )
    .bind(item)
    .bind(json!(variants))
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "WITH links AS (
        SELECT x.sale,x.key,v.id FROM jsonb_to_recordset($2) x(sale bool,key text,hash text)
        JOIN equipment_variants v ON v.item_id=$1 AND v.stats_hash=decode(x.hash,'hex')
    ), sales_updated AS (
        UPDATE sales s SET variant_id=l.id FROM links l WHERE l.sale AND s.source='mesowatch'
        AND s.item_id=$1 AND s.source_key=l.key AND s.variant_id IS NULL
    ) UPDATE external_market_listings q SET variant_id=l.id FROM links l WHERE NOT l.sale
      AND q.item_id=$1 AND q.source='mesowatch' AND q.source_key=l.key AND q.variant_id IS NULL",
    )
    .bind(item)
    .bind(json!(links))
    .execute(conn)
    .await?;
    Ok(true)
}
