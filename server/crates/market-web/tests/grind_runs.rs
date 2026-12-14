mod common;
use common::TestDb;
use market_web::{grind, grind_runs, unix_now};
use serde_json::{json, Value};

fn run(now: f64, id: char, exp: i64) -> Value {
    json!({"id": id.to_string().repeat(32), "started_at": now - 4000.0, "ended_at": now - 100.0,
        "active_seconds": 3600, "exp": exp, "net": 20000, "kills": 500, "map_id": 10004141, "map_name": "第2军营",
        "exp_per_hour": exp, "net_per_hour": 20000, "mesos": 15000, "level": 68, "job_name": "猎人",
        "character": {"name": "Skyyyy", "key": "Skyyyy", "level": 68, "job": 310},
        "loot": [{"item_id": 4000049, "quantity": 664, "value": 38000}],
        "drops": [{"item_id": 4000049, "quantity": 664, "value": 38000}]})
}

async fn account(db: &TestDb, name: &str) -> i64 {
    sqlx::query_scalar("INSERT INTO accounts (public_id, google_sub) VALUES ($1, $1) RETURNING id")
        .bind(name)
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn runs_sync_once_share_by_code_and_list_only_for_the_linked_account() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let now = unix_now();
    let mine = db.collector("mine").await;
    let other = db.collector("other").await;
    let me = account(&db, "me").await;
    let them = account(&db, "them").await;
    sqlx::query("UPDATE collectors SET account_id=$1 WHERE id=$2")
        .bind(me)
        .bind(mine.id)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE collectors SET account_id=$1 WHERE id=$2")
        .bind(them)
        .bind(other.id)
        .execute(&db.pool)
        .await
        .unwrap();

    let first = grind_runs::store(&db.pool, mine.id, &run(now, 'a', 196000), now)
        .await
        .unwrap()
        .unwrap();
    // The same run synced again updates the row instead of adding one.
    let again = grind_runs::store(&db.pool, mine.id, &run(now, 'a', 200000), now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, again);
    grind_runs::store(&db.pool, other.id, &run(now, 'b', 1), now)
        .await
        .unwrap()
        .unwrap();
    assert!(
        grind_runs::store(&db.pool, mine.id, &json!({"id": "nope"}), now)
            .await
            .unwrap()
            .is_none()
    );

    assert!(grind_runs::owns(&db.pool, me, first).await.unwrap());
    assert!(!grind_runs::owns(&db.pool, them, first).await.unwrap());

    let listed = grind_runs::runs_of(&db.pool, me, 50).await.unwrap();
    let rows = listed.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["exp"], 200000);
    assert!(
        rows[0].get("loot").is_none(),
        "list rows leave out the bulky detail"
    );
    assert!(rows[0].get("segments").is_none());
    assert!(rows[0]["segment_count"].is_number(), "how many maps stays for the +N");

    // One code per run and option set; hidden fields stay hidden.
    let code = grind_runs::share_code(&db.pool, first, false, false)
        .await
        .unwrap();
    assert_eq!(
        grind_runs::share_code(&db.pool, first, false, false)
            .await
            .unwrap(),
        code
    );
    assert_ne!(
        grind_runs::share_code(&db.pool, first, true, true)
            .await
            .unwrap(),
        code
    );
    let shared = grind_runs::load_share(&db.pool, &code, now)
        .await
        .unwrap()
        .unwrap();
    assert!(shared["run"]["character"].get("name").is_none());
    assert!(shared["run"].get("net").is_none());
    assert_eq!(
        shared["run"]["drops"][0],
        json!({"item_id": 4000049, "quantity": 664})
    );
    assert_eq!(shared["views"], 1);
    assert_eq!(
        shared["comparison"],
        Value::Null,
        "no comparable uploads yet"
    );
    assert!(grind_runs::load_share(&db.pool, "zzzzzzz", now)
        .await
        .unwrap()
        .is_none());
    let (title, _) = grind_runs::preview(&shared);
    assert_eq!(title, "一位猎人在第2军营刷了1小时0分 · 一根蕉");
    db.close().await;
}

#[tokio::test]
async fn leaderboard_and_comparison_use_the_map_uploads() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let now = unix_now();
    let who = db.collector("grinder").await;
    for (i, exp) in [60000, 90000, 120000, 150000, 180000]
        .into_iter()
        .enumerate()
    {
        let upload: grind::Upload = serde_json::from_value(json!({"event_id": format!("{i:032x}"),
            "started_at": now - 3600., "ended_at": now, "segments": [{"map_id": 10004141, "job": 310, "level": 68,
            "active_seconds": 1800, "exp": exp, "kills": 200, "kills_estimated": false, "mesos": 1000,
            "item_value": 5000, "consume_cost": 500}]})).unwrap();
        assert!(grind::ingest(&db.pool, who.id, &upload).await.unwrap());
    }
    let board = grind_runs::leaderboard_rows(&db.pool, Some(66), None, now)
        .await
        .unwrap();
    assert_eq!(board[0]["map_id"], 10004141);
    assert_eq!(board[0]["runs"], 5);
    assert_eq!(board[0]["exp_per_hour"].as_f64().unwrap().round(), 240000.0);
    // 196k/h beats 120k and 180k... per hour: 120k, 180k beat; 240k, 300k, 360k do not.
    let compared = grind_runs::comparison(&db.pool, &run(now, 'c', 196000), now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(compared["job"], 310);
    assert_eq!(compared["runs"], 5);
    assert_eq!(compared["exp_better_than"].as_f64().unwrap(), 0.4);
    db.close().await;
}

#[tokio::test]
async fn live_runs_reach_only_the_linked_account_and_clear_when_empty() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let now = unix_now();
    let mine = db.collector("live-mine").await;
    let me = account(&db, "live-me").await;
    let them = account(&db, "live-them").await;
    sqlx::query("UPDATE collectors SET account_id=$1 WHERE id=$2")
        .bind(me)
        .bind(mine.id)
        .execute(&db.pool)
        .await
        .unwrap();
    let mut open = run(now, 'c', 150000);
    open["ended_at"] = Value::Null;
    open["status"] = json!("active");
    let kept = grind_runs::store_live(&db.pool, mine.id, &[open, json!({"id": "bad"})], now)
        .await
        .unwrap();
    assert_eq!(kept, 1);
    let live = grind_runs::live_of(&db.pool, me).await.unwrap();
    assert_eq!(live.as_array().unwrap().len(), 1);
    assert_eq!(live[0]["status"], "active");
    assert!(live[0]["live_at"].as_f64().unwrap() > now - 60.0);
    assert_eq!(
        grind_runs::live_of(&db.pool, them).await.unwrap(),
        json!([])
    );
    // A watch link opens the open run without signing in, and only while it stays open.
    let run_id = "c".repeat(32);
    assert_eq!(
        grind_runs::live_share_code(&db.pool, them, &run_id)
            .await
            .unwrap(),
        None
    );
    let code = grind_runs::live_share_code(&db.pool, me, &run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(code.len(), 16);
    assert_eq!(
        grind_runs::live_share_code(&db.pool, me, &run_id)
            .await
            .unwrap(),
        Some(code.clone())
    );
    let (watched, _) = grind_runs::watch_run(&db.pool, &code)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watched["id"], json!(run_id));
    assert!(grind_runs::watch_run(&db.pool, "x")
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        grind_runs::store_live(&db.pool, mine.id, &[], now)
            .await
            .unwrap(),
        0
    );
    assert_eq!(grind_runs::live_of(&db.pool, me).await.unwrap(), json!([]));
    assert!(grind_runs::watch_run(&db.pool, &code)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn a_client_that_stopped_pushing_leaves_its_open_run_as_provisional_history() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let now = unix_now();
    let quiet = db.collector("quiet").await;
    let mut open = run(now, 'c', 21196);
    open.as_object_mut().unwrap().remove("ended_at");
    grind_runs::store_live(&db.pool, quiet.id, &[open.clone()], now)
        .await
        .unwrap();
    // Still pushing a minute ago: nothing happens.
    assert_eq!(grind_runs::close_orphans(&db.pool, now).await.unwrap(), 0);
    sqlx::query(
        "UPDATE grind_live SET updated_at = now() - interval '20 minutes' WHERE collector_id=$1",
    )
    .bind(quiet.id)
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(grind_runs::close_orphans(&db.pool, now).await.unwrap(), 1);
    let (summary, exp): (Value, i64) =
        sqlx::query_as("SELECT summary, exp FROM grind_runs WHERE collector_id=$1")
            .bind(quiet.id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(exp, 21196);
    assert_eq!(summary["provisional"], json!(true));
    assert_eq!(summary["pause_reason"], json!("offline"));
    let live: i64 = sqlx::query_scalar("SELECT count(*) FROM grind_live WHERE collector_id=$1")
        .bind(quiet.id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(live, 0);
    // The client's own upload, next launch, replaces it.
    grind_runs::store(&db.pool, quiet.id, &run(now, 'c', 23000), now)
        .await
        .unwrap();
    let (summary, exp): (Value, i64) =
        sqlx::query_as("SELECT summary, exp FROM grind_runs WHERE collector_id=$1")
            .bind(quiet.id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!((exp, summary.get("provisional")), (23000, None));
    // A stale live row never overwrites what the client sent.
    grind_runs::store_live(&db.pool, quiet.id, &[open], now)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE grind_live SET updated_at = now() - interval '20 minutes' WHERE collector_id=$1",
    )
    .bind(quiet.id)
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(grind_runs::close_orphans(&db.pool, now).await.unwrap(), 0);
    let exp: i64 = sqlx::query_scalar("SELECT exp FROM grind_runs WHERE collector_id=$1")
        .bind(quiet.id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(exp, 23000);
}

#[test]
fn everyone_sees_runs_without_names() {
    let mut run = json!({"id": "a".repeat(32), "map_name": "野猪的领土", "share_code": "abc",
        "character": {"name": "PepperSwaggg", "key": "PepperSwaggg", "level": 47, "job": 410},
        "combat": [{"name": "PepperSwaggg", "self": true, "character_id": 1, "damage": 9},
                   {"name": "EmberTime", "self": false, "character_id": 2, "damage": 5},
                   {"name": "QPCAA", "self": false, "character_id": 3, "damage": 4}],
        "finds": [{"name": "双枝短刀", "by": "party", "by_name": "Wickyo"}],
        "mobs": [{"name": "野猪"}]});
    grind_runs::anonymize(&mut run);
    let text = run.to_string();
    for name in ["PepperSwaggg", "EmberTime", "QPCAA", "Wickyo", "abc"] {
        assert!(!text.contains(name), "{name} left in {text}");
    }
    assert_eq!(run["character"], json!({"level": 47, "job": 410}));
    let names: Vec<&str> = run["combat"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["本人", "队友 1", "队友 2"]);
    assert_eq!(
        (
            run["map_name"].as_str(),
            run["mobs"][0]["name"].as_str(),
            run["finds"][0]["name"].as_str()
        ),
        (Some("野猪的领土"), Some("野猪"), Some("双枝短刀"))
    ); // items, mobs and maps stay
}

#[tokio::test]
async fn screen_owner_does_not_wait_for_market_writes() {
    let Some(db) = TestDb::new().await else { return };
    let me = account(&db, "screen-writer").await;
    let mut writer = db.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(x'63776d77'::int::bigint)")
        .execute(&mut *writer).await.unwrap();
    // Two tabs may start together. Neither creating nor looking up their
    // inactive owner changes membership of the public contribution board.
    let result = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let (first, second) = tokio::try_join!(
            grind_runs::screen_collector(&db.pool, me),
            grind_runs::screen_collector(&db.pool, me)
        ).unwrap();
        assert_eq!(first, second);
        assert_eq!(grind_runs::screen_collector(&db.pool, me).await.unwrap(), first);
    }).await;
    writer.rollback().await.unwrap();
    db.close().await;
    result.expect("screen sync blocked by unrelated market writer");
}

#[tokio::test]
async fn screen_runs_belong_to_the_account_without_a_device() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let now = unix_now();
    let me = account(&db, "screen-me").await;
    let collector = grind_runs::screen_collector(&db.pool, me).await.unwrap();
    // One row per account, never active (no token login, not a device, not on the board).
    assert_eq!(grind_runs::screen_collector(&db.pool, me).await.unwrap(), collector);
    let (active, source): (bool, String) =
        sqlx::query_as("SELECT active, source FROM collectors WHERE id=$1")
            .bind(collector)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(!active);
    assert_eq!(source, "screen");

    // A page may send anything: the status bar's fields are kept, mesos, pickups and potions only
    // as checked raw counts that the site prices itself.
    let posted = json!({"id": "c".repeat(32), "status": "active", "started_at": now - 1800.0,
        "active_seconds": 1800, "level": 75, "exp": 812345, "exp_per_hour": 1720000,
        "exp_percent": 59.89, "net": 99999999, "kills": 5000, "map_id": 10004141, "mesos": 3000,
        "item_value": 99999999,
        "loot": [{"name": "Pelvic Bone", "quantity": 4, "t": now - 60.0, "value": 99999999},
                 {"name": "Pelvic Bnoe", "quantity": 1}, {"name": "Unknown Thing", "quantity": 2}],
        "consumables": [{"item_id": 2000002, "slot": 6, "used": 30, "remaining": 316}, {"item_id": 4000000, "used": 3}],
        "vitals": {"hp": 1241, "max_hp": 1953, "mp": 839, "max_mp": 1582},
        "map_titles": [{"street": "VicteHa Road", "name": "Canqr 2", "count": 3}, {"street": "victoria RoaJ", "name": "Camp 2", "count": 2},
                       {"street": "Deep Passage", "name": "Di!aonIated Tmn1i", "count": 4}, {"street": "zzzz", "name": "qqqq", "count": 9}],
        "rate_history": [{"t": now - 60.0, "clock": now - 60.0, "exp": 1700000, "net": 5}]});
    let mut run = grind_runs::screen_run_value(&posted).unwrap();
    assert_eq!(run["source"], "screen");
    assert_eq!(run["kills"], 0);
    assert!(run.get("map_id").is_none() && run.get("item_value").is_none());
    assert!(run["rate_history"][0].get("net").is_none());
    assert_eq!(run["character"]["level"], 75);
    assert_eq!(run["loot"].as_array().unwrap().len(), 3);
    assert!(run["loot"][0].get("value").is_none(), "a page's own values are dropped");
    assert_eq!(run["consumables"].as_array().unwrap().len(), 1, "only potions and food are consumables");
    assert_eq!(run["mobs"], json!([]));
    sqlx::query("INSERT INTO items(id,name_en,name_zh,category) VALUES (4000017,'Pelvic Bone','骨盆','其他'),(2000002,'White Potion','白色药水','消耗')")
        .execute(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO item_stats (item_id, typical, sample_size, as_of) VALUES (4000017, 250, 10, now())")
        .execute(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO maps(id,name_en,name_zh,street_en) VALUES (10004141,'Camp 2','第2军营','Victoria Road'),
        (10004151,'Camp 3','第3军营','Victoria Road'),(10006161,'Dilapidated Tomb','破败的坟墓','Deep Passage')")
        .execute(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO npcs(id,name_en) VALUES (9000001,'Potion seller')").execute(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO npc_shops(npc_id,item_id,price,source) VALUES (9000001,2000002,320,'fixture')")
        .execute(&db.pool).await.unwrap();
    grind_runs::price_screen_run(&db.pool, &mut run, now).await.unwrap();
    // "Pelvic Bnoe" (a misread letter) is the same item; the unknown name stays unpriced.
    assert_eq!(run["loot"][0]["item_id"], 4000017);
    assert_eq!(run["loot"][0]["name"], "骨盆");
    assert_eq!(run["loot"][0]["value"], 1000.0);
    assert_eq!(run["loot"][1]["item_id"], 4000017);
    assert!(run["loot"][2]["item_id"].is_null());
    assert_eq!(run["item_value"], 1250.0);
    assert_eq!(run["consumables"][0]["name"], "白色药水");
    assert_eq!(run["consumables"][0]["cost"], 9600.0);
    assert_eq!(run["net"], 3000.0 + 1250.0 - 9600.0);
    assert_eq!(run["vitals"]["hp"], 1241);
    // Two spellings of Camp 2 (5 reads) beat Dilapidated Tomb (4); an unreadable title matches nothing.
    assert_eq!(run["map_id"], 10004141);
    assert_eq!(run["map_name"], "第2军营");
    assert_eq!(grind_runs::screen_map(&db.pool, "Deep Passage", "Di!aonIated Tmn1i").await.unwrap(), Some((10006161, "破败的坟墓".into())));
    assert_eq!(grind_runs::screen_map(&db.pool, "zzzz", "qqqq").await.unwrap(), None);

    assert_eq!(grind_runs::store_live(&db.pool, collector, &[run.clone()], now).await.unwrap(), 1);
    let live = grind_runs::live_of(&db.pool, me).await.unwrap();
    assert_eq!(live[0]["source"], "screen");
    assert_eq!(live[0]["exp_percent"], 59.89);
    let code = grind_runs::live_share_code(&db.pool, me, &"c".repeat(32)).await.unwrap().unwrap();
    assert_eq!(grind_runs::watch_run(&db.pool, &code).await.unwrap().unwrap().0["level"], 75);

    let mut ended = run.clone();
    ended["status"] = json!("ended");
    ended["ended_at"] = json!(now);
    let row = grind_runs::store(&db.pool, collector, &ended, now).await.unwrap().unwrap();
    assert!(grind_runs::owns(&db.pool, me, row).await.unwrap());
    let listed = grind_runs::runs_of(&db.pool, me, 50).await.unwrap();
    assert_eq!(listed[0]["source"], "screen");
    assert_eq!(listed[0]["exp"], 812345);
    assert_eq!(listed[0]["net"], -5350.0);
}

#[tokio::test]
async fn screen_name_index_tracks_catalog_imports_but_never_caches_prices() {
    let Some(db) = TestDb::new().await else { return };
    let cache = market_web::catalog_cache::CatalogCache::default();
    let now = unix_now();
    let price = |name: &'static str| {
        let (pool, cache) = (&db.pool, &cache);
        async move {
            let mut run = json!({"loot": [{"name": name, "quantity": 2}], "active_seconds": 60});
            grind_runs::price_screen_run_cached(pool, cache, &mut run, now).await.unwrap();
            run["loot"][0].clone()
        }
    };
    sqlx::query("INSERT INTO items(id,name_en,name_zh,category) VALUES
        (4000017,'Pelvic Bone','骨盆','其他'), (4000018,'Pelvic Cone','测试','其他')")
        .execute(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO item_stats(item_id,typical,sample_size,as_of) VALUES (4000017,250,10,now())")
        .execute(&db.pool).await.unwrap();
    assert_eq!(price("pelvic bone").await["value"], 500.0);
    sqlx::query("UPDATE item_stats SET typical=500 WHERE item_id=4000017").execute(&db.pool).await.unwrap();
    assert_eq!(price("Pelvic Bone").await["value"], 1000.0);
    assert_eq!(price("Pelvic Bnoe").await["item_id"], 4000017);
    assert!(price("Pelvic Zone").await["item_id"].is_null());
    assert!(price("Pelvic ?one").await["item_id"].is_null());
    sqlx::query("UPDATE items SET name_en='Revised Label' WHERE id=4000017").execute(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO catalog_versions(dataset,version) VALUES('items','new-names')")
        .execute(&db.pool).await.unwrap();
    assert_eq!(price("Revised Label").await["item_id"], 4000017);
    assert!(price("Pelvic ?one").await["item_id"].is_number());
}

#[tokio::test]
async fn identical_abbreviations_in_two_tabs_keep_independent_prices() {
    let Some(db) = TestDb::new().await else { return };
    let now = unix_now();
    sqlx::query("INSERT INTO items(id,name_en,name_zh,category) VALUES
        (4000300,'Ancient Fairy Dust','粉末','其他'), (1000300,'Ancient Fairy Hat','帽子','装备')")
        .execute(&db.pool).await.unwrap();
    sqlx::query("INSERT INTO item_stats(item_id,typical,sample_size,as_of) VALUES
        (4000300,250,10,now()), (1000300,400,10,now())").execute(&db.pool).await.unwrap();
    let mut run = grind_runs::screen_run_value(&json!({
        "id": "c".repeat(32), "status": "active", "started_at": now - 90.0,
        "active_seconds": 90, "level": 50, "exp": 20,
        "loot": [
            {"name":"Ancient Fairy...", "tab":"Etc", "quantity":2},
            {"name":"Ancient Fairy...", "tab":"Equip", "quantity":1},
            {"name":"Ancient Fairy...", "tab":"Unknown", "quantity":3},
            {"name":"Ancient Fairy...", "tab":"Use", "quantity":1}
        ]
    })).unwrap();
    assert!(run["loot"][2].get("tab").is_none());
    grind_runs::price_screen_run(&db.pool, &mut run, now).await.unwrap();
    let loot = &run["loot"];
    assert_eq!(loot[0]["item_id"], 4000300);
    assert_eq!(loot[0]["value"], 500.0);
    assert_eq!(loot[1]["item_id"], 1000300);
    assert!(loot[2]["item_id"].is_null());
    assert!(loot[3]["item_id"].is_null());
}
