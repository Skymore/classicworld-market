mod common;
use common::TestDb;
use market_core::protocol::validate;
use market_web::{
    ingest::{ingest, Received},
    stats, unix_now,
};
use serde_json::json;

// Its own test binary: the deferred switch is process-wide.
#[tokio::test]
async fn deferred_writes_only_mark_items_and_the_background_pass_writes_their_figures() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    stats::defer_recompute(true);
    let who = db.collector("deferred").await;
    let now = unix_now();
    let v = json!({"version":1,"world":"ClassicWorld","complete":true,"observation_id":"deferred-1",
        "observed_at":now - 5.,"shop_id":301,"title":"Shop",
        "location":{"channel":3,"room":1},"items":[{"item_id":4010001,"slot":1,"price":500,"bundle":1,"stock":8}]});
    let upload = validate(&v, now).unwrap();
    let raw = serde_json::to_vec(&v).unwrap();
    ingest(
        &db.pool,
        Received {
            collector: &who,
            upload: &upload,
            raw: &raw,
            received_at: now,
            now,
        },
    )
    .await
    .unwrap();
    let marked: Vec<i32> = sqlx::query_scalar("SELECT item_id FROM stats_dirty")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    assert_eq!(marked, vec![4010001]);
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM item_stats WHERE item_id=4010001")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(before, 0, "the write itself no longer recomputes");

    // Simulate failure after the read. Even if the server cannot run
    // cleanup, a failed pass must not consume its queue entry.
    sqlx::query("ALTER TABLE item_stats ADD CONSTRAINT test_failure CHECK (false)")
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(stats::recompute_dirty(&db.pool, now).await.is_err());
    sqlx::query("ALTER TABLE item_stats DROP CONSTRAINT test_failure")
        .execute(&db.pool)
        .await
        .unwrap();

    // An upload can touch the same item without changing seen_at. Re-mark
    // it during the pass and make sure the next worker still sees it.
    sqlx::raw_sql(
        "CREATE FUNCTION test_remark() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             UPDATE stats_dirty SET seen_at=seen_at WHERE item_id=NEW.item_id;
             RETURN NEW;
         END $$;
         CREATE TRIGGER remark AFTER INSERT ON item_stats
         FOR EACH ROW EXECUTE FUNCTION test_remark()",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(stats::recompute_dirty(&db.pool, now).await.unwrap(), 1);
    sqlx::query("DROP TRIGGER remark ON item_stats")
        .execute(&db.pool)
        .await
        .unwrap();
    let mut other = db.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(stats::WRITE_LOCK + 3)
        .execute(&mut *other)
        .await
        .unwrap();
    assert_eq!(stats::recompute_dirty(&db.pool, now).await.unwrap(), 0);
    other.rollback().await.unwrap();
    // Busy writers must never wait for acknowledgment and vice versa.
    let mut writer = db.pool.begin().await.unwrap();
    sqlx::query("UPDATE stats_dirty SET seen_at=seen_at WHERE item_id=4010001")
        .execute(&mut *writer)
        .await
        .unwrap();
    let pass = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        stats::recompute_dirty(&db.pool, now),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(pass, 1);
    writer.commit().await.unwrap();

    assert_eq!(stats::recompute_dirty(&db.pool, now).await.unwrap(), 1);
    let ask: Option<f64> =
        sqlx::query_scalar("SELECT lowest_ask FROM item_stats WHERE item_id=4010001")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(ask, Some(500.0));
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM stats_dirty")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
    assert_eq!(stats::recompute_dirty(&db.pool, now).await.unwrap(), 0);
}
