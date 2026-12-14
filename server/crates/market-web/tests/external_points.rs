//! Merge actual evidence points; source medians are never samples.
mod common;
use common::TestDb;
use market_core::protocol::validate;
use market_web::{
    external::{self, Points},
    ingest::{ingest, Received},
    unix_now,
    views::{self, Hours},
};
use serde_json::{json, Value};

#[tokio::test]
async fn cozy_replay_and_mesowatch_overlap_count_once() {
    let Some(db) = TestDb::new().await else { return; };
    let now = unix_now();
    sqlx::query("INSERT INTO items(id,name_en,category) VALUES (4010001,'Iron Ore','其他')")
        .execute(&db.pool).await.unwrap();
    let meso = points(now, 4010001, "Iron Ore", "item", &[500.]);
    external::import(&db.pool, &meso, "meso-first", now).await.unwrap();
    let mut cozy = points(now, 4010001, "Iron Ore", "item", &[500.]);
    cozy.source = "cozy".into();
    cozy.world = "Windia".into();
    cozy.items[0].source_item_id = "cozy:123".into();
    cozy.sales[0].source_item_id = "cozy:123".into();
    cozy.sales[0].source_key = "cozy:123:stable".into();
    cozy.listings[0].source_item_id = "cozy:123".into();
    cozy.listings[0].source_key = "cozy:123:quote-1".into();
    let first = external::import(&db.pool, &cozy, "cozy-first", now).await.unwrap();
    assert_eq!(first.sales_added, 1);
    // Both feeds reported a listing at the same instant. Tie order is
    // deterministic and a superseded row cannot hide a live one.
    let quotes = external::latest_quote_rows(&db.pool, now - 60.).await.unwrap();
    assert_eq!(quotes.len(), 1);
    assert_eq!(quotes[0]["source"], "cozy");
    assert!(external::latest_quote_rows(&db.pool, now).await.unwrap().is_empty());
    sqlx::query("UPDATE external_market_listings SET up=false WHERE source='cozy'")
        .execute(&db.pool).await.unwrap();
    let quotes = external::latest_quote_rows(&db.pool, now - 60.).await.unwrap();
    assert_eq!(quotes[0]["source"], "mesowatch");
    sqlx::query("UPDATE external_market_listings SET up=true WHERE source='cozy'")
        .execute(&db.pool).await.unwrap();
    let visible: i64 = sqlx::query_scalar("SELECT count(*) FROM market_sales WHERE item_id=4010001")
        .fetch_one(&db.pool).await.unwrap();
    assert_eq!(visible, 1);
    let matched: i64 = sqlx::query_scalar("SELECT count(*) FROM cozy_sale_matches WHERE item_id=4010001")
        .fetch_one(&db.pool).await.unwrap();
    assert_eq!(matched, 1);
    cozy.generated_at += 30.;
    cozy.sales[0].time += 30.; // Rescan moved the observation time, not its identity.
    cozy.items[0].listings_generated_at = Some(cozy.generated_at);
    cozy.listings[0].generated_at = cozy.generated_at;
    cozy.listings[0].source_key = "cozy:123:quote-2".into();
    let replay = external::import(&db.pool, &cozy, "cozy-replay", now+30.).await.unwrap();
    assert_eq!((replay.sales_added,replay.changed_sales,replay.listings_removed),(0,1,1));
    let visible: i64 = sqlx::query_scalar("SELECT count(*) FROM market_sales WHERE item_id=4010001")
        .fetch_one(&db.pool).await.unwrap();
    assert_eq!(visible, 1);
    db.close().await;
}

#[tokio::test]
async fn row_tooltips_enrich_sales_once_and_survive_listing_replays() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let now = unix_now();
    sqlx::query("INSERT INTO items(id,name_en,category) VALUES (1402007,'Zard','装备')")
        .execute(&db.pool)
        .await
        .unwrap();
    let mut input = points(now, 1402007, "Zard", "item", &[1250.]);
    let tt = json!({"st":{"watk":52,"dex":1},"sl":4,"sn":7,"src":"hover"});
    input.listings[0].raw["tt"] = tt.clone();
    external::import(&db.pool, &input, "initial", now)
        .await
        .unwrap();
    input.sales[0].raw["tt"] = tt;
    let result = external::import(&db.pool, &input, "add-tooltip", now)
        .await
        .unwrap();
    assert_eq!(
        (
            result.sales_added,
            result.changed_sales,
            result.duplicate_sales
        ),
        (0, 0, 1)
    );
    let quotes = external::quote_rows(&db.pool, &[1402007], now - 60.)
        .await
        .unwrap();
    let eq = &quotes[0]["equipment"];
    assert_eq!(eq["stats"][1]["key"], "weapon_attack");
    assert_eq!(eq["stats"][1]["value"], 52);
    assert_eq!(eq["remaining_upgrades"], 4);
    assert!(eq["enhancements"].is_null());
    let page = market_web::bestiary::queries::item_page(&db.pool, 1402007, now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page.market.sales.len(), 1);
    assert_eq!(
        page.market.sales[0].variant.as_ref().unwrap().id,
        page.market.listings[0].variant.as_ref().unwrap().id
    );
    input.sales[0].unit_price += 10.;
    assert_eq!(
        external::import(&db.pool, &input, "price-correction", now)
            .await
            .unwrap()
            .changed_sales,
        1
    );
    db.close().await;
}

#[tokio::test]
async fn external_equipment_stays_unknown_without_changing_known_gear_recommendations() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let now = unix_now();
    sqlx::query("INSERT INTO items(id,name_en,category) VALUES (1402007,'Zard','装备')")
        .execute(&db.pool)
        .await
        .unwrap();
    native(&db, now, 1402007, 50000, 1).await;
    let before: Value =
        sqlx::query_scalar("SELECT recommendation FROM item_stats WHERE item_id=1402007")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    let input = points(now, 1402007, "Zard", "item", &[1.]);
    let result = external::import(&db.pool, &input, "unknown-equipment", now)
        .await
        .unwrap();
    assert_eq!(result.sales_added, 1);
    assert!(result.skipped_items.is_empty());
    let after: Value =
        sqlx::query_scalar("SELECT recommendation FROM item_stats WHERE item_id=1402007")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(
        before, after,
        "unknown equipment must not dilute ordinary equipment recommendations"
    );
    assert!(!after["price"].is_null());
    let quotes = external::quote_rows(&db.pool, &[1402007], now - 3600.)
        .await
        .unwrap();
    assert_eq!(quotes[0]["variant"], "unknown");
    assert!(quotes[0]["equipment"].is_null());
    assert_eq!(quotes[0]["owner_name"], "Listing seller");
    let page = market_web::bestiary::queries::item_page(&db.pool, 1402007, now)
        .await
        .unwrap()
        .unwrap();
    assert!(page
        .market
        .listings
        .iter()
        .any(|row| row.variant.is_none() && row.owner_name.as_deref() == Some("Listing seller")));
    assert!(page.market.sales.iter().any(|row| row.variant.is_some()));
    assert!(page.market.sales.iter().any(|row| row.variant.is_none()));
    assert_eq!(external::prune_superseded(&db.pool).await.unwrap(), 0);
    assert!(
        external::import(&db.pool, &input, "unknown-equipment", now)
            .await
            .unwrap()
            .duplicate_import
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sales WHERE item_id=1402007")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        2
    );
    db.close().await;
}

#[tokio::test]
async fn collector_upload_can_finish_while_external_rows_are_staged() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let now = unix_now();
    sqlx::query("INSERT INTO items(id,name_en,category) VALUES (4010001,'Iron Ore','其他')")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE FUNCTION pause_external_receipt() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN PERFORM pg_advisory_xact_lock(903001); RETURN NEW; END $$;
        CREATE TRIGGER pause_receipt BEFORE INSERT ON external_market_imports
        FOR EACH ROW EXECUTE FUNCTION pause_external_receipt();",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let mut gate = db.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(903001)")
        .execute(&mut *gate)
        .await
        .unwrap();
    let pool = db.pool.clone();
    let importer = tokio::spawn(async move {
        external::import(
            &pool,
            &points(now, 4010001, "Iron Ore", "item", &[100.]),
            "concurrent",
            now,
        )
        .await
        .unwrap()
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_locks WHERE locktype='advisory' AND objid=903001 AND NOT granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))")
                .fetch_one(&db.pool).await.unwrap();
            if waiting { break; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        native(&db, now, 4010001, 300, 1),
    )
    .await
    .unwrap();
    gate.commit().await.unwrap();
    assert_eq!(importer.await.unwrap().sales_added, 1);
    assert_eq!(product(&db, now).await["typical_count"], 2);
    db.close().await;
}

fn points(now: f64, item: i32, name: &str, unit: &str, prices: &[f64]) -> Points {
    let id = format!("basil:{item:08}");
    serde_json::from_value(json!({"version":1,"source":"mesowatch","world":"ClassicWorld","generated_at":now,
      "manifest":{"raw_points_only":true},"items":[{"source_item_id":id,"item_id":item,"name_en":name,
        "unit_basis":unit,"listings_generated_at":now}],
      "sales":prices.iter().enumerate().map(|(n,p)|json!({"source_key":format!("{id}:{n}"),"source_item_id":id,
        "time":now-50.0+n as f64,"kind":"found_sold","unit_price":p,"seller":format!("seller{n}"),
        "location":{"room":1,"channel":null},"raw":{"id":n,"qty":500}})).collect::<Vec<_>>(),
      "listings":[{"source_key":format!("{id}:listing"),"source_item_id":id,"time":now-5.0,"generated_at":now,
        "unit_price":500.0,"seller":"Listing seller","location":{"room":1},"up":true,"raw":{"stock":null}}]})).unwrap()
}

async fn native(db: &TestDb, now: f64, item: i32, price: i64, bundle: i32) {
    let c = db.collector("native").await;
    let mut value = json!({"version":1,"world":"ClassicWorld","complete":true,"observed_at":now-60.0,
      "observation_id":"native-sale","title":"Local shop","shop_id":1,"location":{"channel":1,"room":1},
      "items":[{"item_id":item,"slot":1,"price":price,"bundle":bundle,"stock":0}]});
    if item / 1_000_000 == 1 {
        value["items"][0]["equipment"] = json!({"status":"candidate","stats":[{"key":"weapon_attack","value":50}],"enhancements":0,"remaining_upgrades":7,"unknown_fields":[]});
    }
    let upload = validate(&value, now).unwrap();
    ingest(
        &db.pool,
        Received {
            collector: &c,
            upload: &upload,
            raw: &serde_json::to_vec(&value).unwrap(),
            received_at: now,
            now,
        },
    )
    .await
    .unwrap();
}

async fn product(db: &TestDb, now: f64) -> Value {
    views::market_summary(&db.pool, Hours::Recent, now, true)
        .await
        .unwrap()
        .1["products"][0]
        .clone()
}

#[tokio::test]
async fn merges_points_recomputes_and_retries_without_duplicate_samples() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let now = unix_now();
    sqlx::query("INSERT INTO items(id,name_en,category) VALUES (4010001,'Iron Ore','其他')")
        .execute(&db.pool)
        .await
        .unwrap();
    native(&db, now, 4010001, 900, 1).await;
    let input = points(now, 4010001, "Iron Ore", "item", &[100., 300., 500., 700.]);
    assert_eq!(
        external::import(&db.pool, &input, "first", now)
            .await
            .unwrap()
            .sales_added,
        4
    );
    let p = product(&db, now).await;
    assert_eq!(p["typical"], 500.0);
    assert_eq!(p["typical_count"], 5);
    assert_eq!(p["sales_24h"], 5);
    assert_eq!(p["low"], 500.0);
    let quotes = views::latest_records(&db.pool, Hours::Recent, false, now)
        .await
        .unwrap();
    assert_eq!(quotes["records"][0]["unit_price"], 500.0);
    assert_eq!(quotes["records"][0]["stock"], Value::Null);
    assert_eq!(quotes["records"][0]["shop"], Value::Null);
    assert_eq!(quotes["records"][0]["owner_name"], "Listing seller");
    let sales = views::latest_records(&db.pool, Hours::Recent, true, now)
        .await
        .unwrap();
    assert_eq!(sales["records"][0]["sale_unit_price"], 700.0);
    assert_eq!(sales["records"][0]["quantity"], Value::Null);
    assert_eq!(sales["records"][0]["shop"], "");
    assert_eq!(sales["records"][0]["owner_name"], "seller3");

    assert!(
        external::import(&db.pool, &input, "first", now)
            .await
            .unwrap()
            .duplicate_import
    );
    let repeated = external::import(&db.pool, &input, "another-manifest", now)
        .await
        .unwrap();
    assert_eq!((repeated.sales_added, repeated.duplicate_sales), (0, 4));
    assert_eq!(product(&db, now).await["typical_count"], 5);
    let page = views::item_page(&db.pool, 4010001, now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page["sales"].as_array().unwrap().len(), 5);
    let external_sale = page["sales"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["source"] == "mesowatch")
        .unwrap();
    assert!(external_sale["quantity"].is_null());
    assert!(external_sale["bundle"].is_null());
    assert!(external_sale["visit_id"].is_null());
    let quote = page["listings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["source"] == "mesowatch")
        .unwrap();
    assert!(quote["stock"].is_null());
    let ssr = market_web::bestiary::queries::item_page(&db.pool, 4010001, now)
        .await
        .unwrap()
        .unwrap();
    assert!(ssr.market.listings.iter().any(|q| q.stock.is_none()
        && q.shop.is_empty()
        && q.owner_name.as_deref() == Some("Listing seller")));
    assert!(ssr
        .market
        .sales
        .iter()
        .any(|s| s.shop.is_empty() && s.owner_name.as_deref() == Some("seller0")));
    let query = views::SalesQuery {
        limit: 2,
        before: None,
        item_id: None,
        category: None,
    };
    let recent = views::recent_sales(&db.pool, &query, now + 1.)
        .await
        .unwrap();
    assert_eq!(recent["sales"].as_array().unwrap().len(), 2);
    assert_eq!(recent["sales"][0]["source"], "mesowatch");
    assert!(recent["next_before"].is_number());
    let mut changed = points(now, 4010001, "Iron Ore", "item", &[123.]);
    changed.sales[0].raw = json!({"id":"changed"});
    assert_eq!(
        external::import(&db.pool, &changed, "conflict", now)
            .await
            .unwrap()
            .changed_sales,
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM external_market_sale_conflicts")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(product(&db, now).await["typical_count"], 5);
    db.close().await;
}

#[tokio::test]
async fn stars_share_set_prices_and_item_name_conflicts_are_not_guessed() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let now = unix_now();
    sqlx::query(
        "INSERT INTO items(id,name_en,category) VALUES (2070001,'Wolbi Throwing Stars','消耗品')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    native(&db, now, 2070001, 50000, 500).await;
    let input = points(now, 2070001, "Wolbi Throwing Stars", "set", &[60000.]);
    external::import(&db.pool, &input, "stars", now)
        .await
        .unwrap();
    assert_eq!(product(&db, now).await["typical"], 55000.0);
    let mismatch = points(now, 2070001, "A different item", "set", &[1.]);
    let result = external::import(&db.pool, &mismatch, "bad-name", now)
        .await
        .unwrap();
    assert_eq!(result.skipped_items.len(), 1);
    assert_eq!(result.sales_added, 0);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM external_market_imports WHERE fingerprint LIKE 'bad-name:%'"
        )
        .fetch_one(&db.pool)
        .await
        .unwrap(),
        0
    );
    let mut bad = points(now, 2070001, "Wolbi Throwing Stars", "set", &[1.]);
    bad.items[0].unit_basis = "item".into();
    assert!(external::import(&db.pool, &bad, "bad-unit", now)
        .await
        .is_err());
    db.close().await;
}

#[tokio::test]
async fn pruning_removes_only_superseded_inactive_quotes_and_retains_watermark() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let now = unix_now();
    sqlx::query("INSERT INTO items(id,name_en,category) VALUES (4010001,'Iron Ore','其他')")
        .execute(&db.pool)
        .await
        .unwrap();
    let input = points(now - 100., 4010001, "Iron Ore", "item", &[]);
    external::import(&db.pool, &input, "prune-test", now)
        .await
        .unwrap();
    // A prior importer left an inactive quote under a newer item watermark.
    sqlx::query("UPDATE external_market_listings SET up=false")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(external::prune_superseded(&db.pool).await.unwrap(), 0);
    sqlx::query("UPDATE external_market_item_state SET generated_at=to_timestamp($1)")
        .bind(now - 50.)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(external::prune_superseded(&db.pool).await.unwrap(), 1);
    external::import(&db.pool, &input, "prune-old-retry", now)
        .await
        .unwrap();
    assert!(external::quote_rows(&db.pool, &[4010001], now - 3600.)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM external_market_item_state")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        1
    );
    db.close().await;
}

#[tokio::test]
async fn older_quotes_cannot_return_after_a_newer_empty_snapshot() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let now = unix_now();
    sqlx::query("INSERT INTO items(id,name_en,category) VALUES (4010001,'Iron Ore','其他')")
        .execute(&db.pool)
        .await
        .unwrap();
    let original = points(now - 100., 4010001, "Iron Ore", "item", &[500.]);
    external::import(&db.pool, &original, "old", now)
        .await
        .unwrap();
    assert_eq!(
        external::quote_rows(&db.pool, &[4010001], now - 3600.)
            .await
            .unwrap()
            .len(),
        1
    );
    let mut empty = points(now - 50., 4010001, "Iron Ore", "item", &[]);
    empty.listings.clear();
    external::import(&db.pool, &empty, "new-empty", now)
        .await
        .unwrap();
    assert!(external::quote_rows(&db.pool, &[4010001], now - 3600.)
        .await
        .unwrap()
        .is_empty());
    external::import(&db.pool, &original, "late-old-export", now)
        .await
        .unwrap();
    assert!(external::quote_rows(&db.pool, &[4010001], now - 3600.)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(product(&db, now).await["typical_count"], 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM external_market_listings")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        0
    );
    db.close().await;
}

#[tokio::test]
async fn retries_partial_import_and_does_not_refresh_unrelated_items() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let now = unix_now();
    sqlx::query("INSERT INTO items(id,name_en,category) VALUES (4010001,'Iron Ore','其他'),(4010000,'Bronze Ore','其他')")
        .execute(&db.pool).await.unwrap();
    let bronze = points(now - 100., 4010000, "Bronze Ore", "item", &[42.]);
    external::import(&db.pool, &bronze, "bronze", now)
        .await
        .unwrap();
    let before: Value =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM item_stats s WHERE item_id=4010000")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    let iron = points(now, 4010001, "Iron Ore", "item", &[100., 200.]);
    external::import(&db.pool, &iron, "iron", now + 1.)
        .await
        .unwrap();
    let after: Value =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM item_stats s WHERE item_id=4010000")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(before, after);
    let mut mixed = points(now + 2., 4010001, "Iron Ore", "item", &[999., 200., 300.]);
    mixed.items.extend(bronze.items);
    mixed.items[1].unit_basis = "invalid".into();
    assert!(external::import(&db.pool, &mixed, "partial", now + 2.)
        .await
        .is_err());
    // The first item's valid new event survived the later item's validation failure.
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sales WHERE item_id=4010001")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        3
    );
    mixed.items[1].unit_basis = "item".into();
    let retried = external::import(&db.pool, &mixed, "partial", now + 2.)
        .await
        .unwrap();
    assert_eq!(retried.sales_added, 0);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM external_market_sale_conflicts")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        2
    );
    db.close().await;
}
