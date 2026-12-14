//! Whole grind runs: synced from a client to its account, shared publicly by
//! link (`/g/<code>`), plus the site-wide map leaderboard. The anonymous
//! per-map statistics stay in `grind.rs`.
#![allow(clippy::result_large_err)]

use axum::{
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use sqlx::PgPool;

use crate::api::{bearer, error, internal, reader, ClientAddr};
use crate::{auth, unix_now, AppState};

/// A run summary is a few dozen rows of loot, kills and skills; rate history
/// is capped by the client. Anything larger is not a run.
pub const MAX_RUN: usize = 192 * 1024;
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
/// Money fields hidden when a share leaves profit out.
const MONEY: [&str; 12] = [
    "mesos",
    "item_value",
    "consume_cost",
    "mesos_spent",
    "net",
    "net_per_hour",
    "net_per_hour_1m",
    "cash_per_hour",
    "loot",
    "consumables",
    "drops_value",
    "rate_history_net",
];

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/collector/grind-run", post(sync))
        .route("/api/v1/collector/grind-share", post(share))
        .route("/api/v1/collector/grind-compare", post(compare_collector))
        .route("/api/v1/collector/grind-live", post(live_push))
        .route("/api/v1/grind/share/{code}", get(shared))
        .route("/api/v1/grind/live", get(my_live))
        .route("/api/v1/grind/screen/live", post(screen_live))
        .route("/api/v1/grind/screen/run", post(screen_run))
        .route("/api/v1/grind/screen/price", post(screen_price))
        .route("/api/v1/grind/live/{run}/share", post(share_live))
        .route("/api/v1/grind/watch/{code}", get(watch))
        .route("/api/v1/grind/runs", get(my_runs))
        .route("/api/v1/grind/runs/{id}", get(my_run))
        .route("/api/v1/grind/runs/{id}/share", post(share_mine))
        .route("/api/v1/grind/leaderboard", get(leaderboard))
        .route("/api/v1/grind/everyone", get(everyone))
        .route("/api/v1/grind/everyone/runs/{id}", get(everyone_run))
        .route("/api/v1/admin/grind", get(admin_overview))
        .route("/api/v1/admin/grind/runs/{id}", get(admin_run))
}

/// `/g/<code>`: the site shell with the run in the title and link previews.
pub fn pages() -> Router<AppState> {
    Router::new().route("/g/{code}", get(share_page))
}

fn number(run: &Value, key: &str) -> Option<f64> {
    run.get(key)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
}

/// The fields a run must carry, checked before anything is stored.
pub struct RunRow {
    pub run_id: String,
    pub started_at: f64,
    pub ended_at: f64,
    pub map_id: Option<i32>,
    pub level: Option<i16>,
    pub job: Option<i32>,
    pub active_seconds: i32,
    pub exp: i64,
    pub net: i64,
    pub kills: i32,
}

pub fn validate(run: &Value, now: f64) -> Option<RunRow> {
    let run_id = run.get("id")?.as_str()?;
    if run_id.len() != 32 || !run_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let started_at = number(run, "started_at")?;
    let ended_at = number(run, "ended_at").unwrap_or(started_at);
    let active = number(run, "active_seconds")?;
    if started_at < now - 400. * 86400.
        || ended_at > now + 600.
        || ended_at < started_at
        || !(0.0..=7.0 * 86400.).contains(&active)
    {
        return None;
    }
    let character = run.get("character").cloned().unwrap_or(Value::Null);
    let int = |v: Option<f64>| v.map(|v| v.round() as i64);
    Some(RunRow {
        run_id: run_id.to_ascii_lowercase(),
        started_at,
        ended_at,
        map_id: int(number(run, "map_id")).and_then(|v| i32::try_from(v).ok()),
        level: int(number(run, "level").or_else(|| number(&character, "level")))
            .and_then(|v| i16::try_from(v).ok())
            .filter(|v| (1..=250).contains(v)),
        job: int(number(&character, "job")).and_then(|v| i32::try_from(v).ok()),
        active_seconds: active.round() as i32,
        exp: int(number(run, "exp"))
            .unwrap_or(0)
            .clamp(-10_000_000_000_000, 10_000_000_000_000),
        net: int(number(run, "net"))
            .unwrap_or(0)
            .clamp(-10_000_000_000_000, 10_000_000_000_000),
        kills: int(number(run, "kills")).unwrap_or(0).clamp(0, 10_000_000) as i32,
    })
}

/// Upserts a run; returns its row ID.
pub async fn store(
    db: &PgPool,
    collector: i64,
    run: &Value,
    now: f64,
) -> sqlx::Result<Option<i64>> {
    insert(db, collector, run, now, true).await
}

/// `replace`: a client's own upload overwrites what is stored; a provisional run closed by
/// the site (close_orphans) never overwrites a run the client already sent.
async fn insert(
    db: &PgPool,
    collector: i64,
    run: &Value,
    now: f64,
    replace: bool,
) -> sqlx::Result<Option<i64>> {
    let Some(row) = validate(run, now) else {
        return Ok(None);
    };
    let conflict = if replace {
        "ON CONFLICT (collector_id, run_id) DO UPDATE SET ended_at=excluded.ended_at, map_id=excluded.map_id,
           level=excluded.level, job=excluded.job, active_seconds=excluded.active_seconds, exp=excluded.exp,
           net=excluded.net, kills=excluded.kills, summary=excluded.summary, updated_at=now()"
    } else {
        "ON CONFLICT (collector_id, run_id) DO NOTHING"
    };
    sqlx::query_scalar(&format!(
        "INSERT INTO grind_runs (collector_id, run_id, started_at, ended_at, map_id, level, job, active_seconds,
           exp, net, kills, summary)
         VALUES ($1,$2,to_timestamp($3),to_timestamp($4),$5,$6,$7,$8,$9,$10,$11,$12)
         {conflict}
         RETURNING id"
    ))
    .bind(collector)
    .bind(&row.run_id)
    .bind(row.started_at)
    .bind(row.ended_at)
    .bind(row.map_id)
    .bind(row.level)
    .bind(row.job)
    .bind(row.active_seconds)
    .bind(row.exp)
    .bind(row.net)
    .bind(row.kills)
    .bind(run)
    .fetch_optional(db)
    .await
}

async fn client(
    state: &AppState,
    headers: &HeaderMap,
    scope: &str,
    per_minute: usize,
) -> Result<i64, Response> {
    let collector = match auth::authenticate(&state.db, bearer(headers)).await {
        Ok(Some(c)) => c,
        Ok(None) => return Err(error(StatusCode::UNAUTHORIZED, "Collector token required")),
        Err(e) => return Err(internal(e)),
    };
    if !state
        .limiter
        .allow(&format!("{scope}:{}", collector.id), per_minute)
    {
        return Err(error(StatusCode::TOO_MANY_REQUESTS, "Rate limited"));
    }
    Ok(collector.id)
}

fn body_run(body: &Bytes) -> Option<Value> {
    if body.len() > MAX_RUN {
        return None;
    }
    let value: Value = serde_json::from_slice(body).ok()?;
    let run = value.get("run")?.clone();
    run.is_object().then_some(run)
}

async fn sync(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let collector = match client(&state, &headers, "grind-run", 60).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(run) = body_run(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid grind run");
    };
    match store(&state.db, collector, &run, unix_now()).await {
        Ok(Some(id)) => Json(json!({"ok": true, "id": id})).into_response(),
        Ok(None) => error(StatusCode::BAD_REQUEST, "Invalid grind run"),
        Err(e) => internal(e),
    }
}

fn new_code() -> String {
    let mut bytes = [0u8; 7];
    getrandom::getrandom(&mut bytes).expect("rng");
    bytes
        .iter()
        .map(|b| CODE_ALPHABET[*b as usize % CODE_ALPHABET.len()] as char)
        .collect()
}

/// The share code of a stored run with these options, created once.
pub async fn share_code(
    db: &PgPool,
    run: i64,
    show_name: bool,
    show_profit: bool,
) -> sqlx::Result<String> {
    for _ in 0..5 {
        let code = new_code();
        let found: Option<String> = sqlx::query_scalar(
            "WITH inserted AS (
               INSERT INTO grind_shares (code, run, show_name, show_profit) VALUES ($1,$2,$3,$4)
               ON CONFLICT DO NOTHING RETURNING code)
             SELECT code FROM inserted
             UNION ALL SELECT code FROM grind_shares WHERE run=$2 AND show_name=$3 AND show_profit=$4
             LIMIT 1",
        )
        .bind(&code)
        .bind(run)
        .bind(show_name)
        .bind(show_profit)
        .fetch_optional(db)
        .await?;
        if let Some(code) = found {
            return Ok(code);
        }
    }
    Err(sqlx::Error::Protocol("no free share code".into()))
}

async fn share(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let collector = match client(&state, &headers, "grind-share", 20).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(run) = body_run(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid grind run");
    };
    let options: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let flag = |key: &str| options.get(key).and_then(Value::as_bool).unwrap_or(true);
    let id = match store(&state.db, collector, &run, unix_now()).await {
        Ok(Some(id)) => id,
        Ok(None) => return error(StatusCode::BAD_REQUEST, "Invalid grind run"),
        Err(e) => return internal(e),
    };
    match share_code(&state.db, id, flag("show_name"), flag("show_profit")).await {
        Ok(code) => Json(json!({"ok": true, "code": code,
            "url": format!("https://{}/g/{code}", state.settings.hostname)}))
        .into_response(),
        Err(e) => internal(e),
    }
}

/// How a run compares with others on its map and level band (the site's run page shows the
/// same line): the client's own run detail asks here, its history is only on that PC.
async fn compare_collector(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(response) = client(&state, &headers, "grind-compare", 60).await {
        return response;
    }
    let Some(run) = body_run(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid grind run");
    };
    match comparison(&state.db, &run, unix_now()).await {
        Ok(found) => Json(json!({"comparison": found})).into_response(),
        Err(e) => internal(e),
    }
}

/// A run as a share shows it: no name or money when the sharer left them out.
pub fn public_view(mut run: Value, show_name: bool, show_profit: bool) -> Value {
    if let Some(object) = run.as_object_mut() {
        object.remove("rate_history_private");
        if !show_name {
            if let Some(Value::Object(character)) = object.get_mut("character") {
                character.remove("name");
                character.remove("key");
            }
        }
        if !show_profit {
            for key in MONEY {
                object.remove(key);
            }
            for key in ["drops", "finds"] {
                if let Some(Value::Array(rows)) = object.get_mut(key) {
                    for row in rows.iter_mut().filter_map(Value::as_object_mut) {
                        row.remove("value");
                    }
                }
            }
        }
        if !show_name {
            // Teammates' names go with the player's own.
            if let Some(Value::Array(rows)) = object.get_mut("finds") {
                for row in rows.iter_mut().filter_map(Value::as_object_mut) {
                    row.remove("by_name");
                }
            }
        }
    }
    run
}

/// Fills `map_name` on runs and their segments that the client sent without
/// one (its own name table is short), so no page has to show a bare map id.
pub async fn name_maps(db: &PgPool, runs: &mut [Value]) -> sqlx::Result<()> {
    fn missing(row: &Value) -> Option<i32> {
        let named = row
            .get("map_name")
            .and_then(Value::as_str)
            .is_some_and(|n| !n.trim().is_empty());
        (!named)
            .then(|| row.get("map_id").and_then(Value::as_i64))
            .flatten()
            .and_then(|id| i32::try_from(id).ok())
    }
    let mut ids: Vec<i32> = Vec::new();
    for run in runs.iter() {
        ids.extend(missing(run));
        if let Some(Value::Array(segments)) = run.get("segments") {
            ids.extend(segments.iter().filter_map(missing));
        }
    }
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(());
    }
    let names: std::collections::HashMap<i32, String> = sqlx::query_as::<_, (i32, String)>(
        "SELECT id, COALESCE(NULLIF(name_zh, ''), name_en) FROM maps
         WHERE id = ANY($1) AND COALESCE(NULLIF(name_zh, ''), name_en) IS NOT NULL",
    )
    .bind(&ids)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect();
    let fill = |row: &mut Value| {
        if let Some(name) = missing(row).and_then(|id| names.get(&id)) {
            if let Some(object) = row.as_object_mut() {
                object.insert("map_name".into(), json!(name));
            }
        }
    };
    for run in runs.iter_mut() {
        fill(run);
        if let Some(Value::Array(segments)) = run.get_mut("segments") {
            segments.iter_mut().for_each(fill);
        }
    }
    Ok(())
}

/// How this run's EXP/h compares with uploads from the same map and level
/// band (and job when there are enough). None below five comparable runs.
pub async fn comparison(db: &PgPool, run: &Value, now: f64) -> sqlx::Result<Option<Value>> {
    let (Some(map), Some(level), Some(active)) = (
        number(run, "map_id"),
        number(run, "level").or_else(|| run.get("character").and_then(|c| number(c, "level"))),
        number(run, "active_seconds").filter(|a| *a >= 300.0),
    ) else {
        return Ok(None);
    };
    let exp_h = number(run, "exp").unwrap_or(0.0) * 3600.0 / active;
    let job = run
        .get("character")
        .and_then(|c| number(c, "job"))
        .map(|j| j as i32);
    let band = ((level as i32 - 1) / 5) * 5 + 1;
    for by_job in [true, false] {
        if by_job && job.is_none() {
            continue;
        }
        let (count, below, median): (i64, i64, Option<f64>) = sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE g.exp * 3600.0 / g.active_seconds < $5),
               percentile_cont(0.5) WITHIN GROUP (ORDER BY g.exp * 3600.0 / g.active_seconds)
             FROM grind_segments g JOIN grind_sessions x ON x.id = g.session_id
             WHERE g.map_id = $1 AND g.level BETWEEN $2 AND $2 + 4 AND g.active_seconds >= 300
               AND x.ended_at >= to_timestamp($3) AND ($4::int IS NULL OR g.job = $4)",
        )
        .bind(map as i32)
        .bind(band as i16)
        .bind(now - 90.0 * 86400.0)
        .bind(if by_job { job } else { None })
        .bind(exp_h)
        .fetch_one(db)
        .await?;
        if count >= 5 {
            return Ok(Some(
                json!({"level_from": band, "level_to": band + 4, "job": if by_job { job } else { None },
                "runs": count, "exp_per_hour_median": median, "exp_better_than": below as f64 / count as f64}),
            ));
        }
    }
    Ok(None)
}

pub async fn load_share(db: &PgPool, code: &str, now: f64) -> sqlx::Result<Option<Value>> {
    if code.len() != 7 || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Ok(None);
    }
    let row: Option<(Value, bool, bool, i32, f64)> = sqlx::query_as(
        "UPDATE grind_shares s SET views = views + 1 FROM grind_runs r WHERE s.code=$1 AND r.id=s.run
         RETURNING r.summary, s.show_name, s.show_profit, s.views, extract(epoch FROM s.created_at)::float8",
    )
    .bind(code)
    .fetch_optional(db)
    .await?;
    let Some((mut summary, show_name, show_profit, views, created)) = row else {
        return Ok(None);
    };
    name_maps(db, std::slice::from_mut(&mut summary)).await?;
    let compare = comparison(db, &summary, now).await?;
    Ok(Some(
        json!({"code": code, "run": public_view(summary, show_name, show_profit), "show_name": show_name,
        "show_profit": show_profit, "views": views, "shared_at": created, "comparison": compare}),
    ))
}

async fn shared(
    State(state): State<AppState>,
    ClientAddr(addr): ClientAddr,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> Response {
    if let Err(response) = reader(&state, &headers, &addr, "grind-share").await {
        return response;
    }
    match load_share(&state.db, &code, unix_now()).await {
        Ok(Some(value)) => Json(value).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "Not found"),
        Err(e) => internal(e),
    }
}

/// Open runs a client may push at once (one per character it tracks).
pub const MAX_LIVE: usize = 4;
/// A live row older than this is a client that stopped or went offline.
const LIVE_SECONDS: i32 = 90;

/// Replaces a client's open runs; an empty list clears them. Returns how many were kept.
pub async fn store_live(
    db: &PgPool,
    collector: i64,
    runs: &[Value],
    now: f64,
) -> sqlx::Result<usize> {
    let kept: Vec<Value> = runs
        .iter()
        .filter(|run| run.is_object() && validate(run, now).is_some())
        .take(MAX_LIVE)
        .cloned()
        .collect();
    if kept.is_empty() {
        sqlx::query("DELETE FROM grind_live WHERE collector_id=$1")
            .bind(collector)
            .execute(db)
            .await?;
        return Ok(0);
    }
    sqlx::query(
        "INSERT INTO grind_live (collector_id, runs) VALUES ($1,$2)
         ON CONFLICT (collector_id) DO UPDATE SET runs=excluded.runs, updated_at=now()",
    )
    .bind(collector)
    .bind(Value::Array(kept.clone()))
    .execute(db)
    .await?;
    Ok(kept.len())
}

/// A client silent this long has closed or lost its connection; its open runs are saved
/// as they were last pushed. Longer than the client's own 10 minutes before it ends a
/// paused run, so a working client always ends its runs itself.
const ORPHAN_SECONDS: i32 = 900;
/// Shorter open runs are dropped rather than kept as history.
const ORPHAN_MIN_ACTIVE: f64 = 60.0;

/// Open runs of clients that stopped pushing, saved as ended runs marked provisional
/// (2026-11-16: two players quit after a run on 野猪的领土 and it was on the site only while
/// live; the client kept it until its next launch). The client's own upload of the same run
/// later replaces it. Returns how many runs were saved.
pub async fn close_orphans(db: &PgPool, now: f64) -> sqlx::Result<usize> {
    let rows: Vec<(i64, Value, f64)> = sqlx::query_as(
        "SELECT collector_id, runs, extract(epoch FROM updated_at)::float8 FROM grind_live
         WHERE updated_at < now() - make_interval(secs => $1)",
    )
    .bind(ORPHAN_SECONDS)
    .fetch_all(db)
    .await?;
    let mut saved = 0;
    for (collector, runs, seen) in rows {
        for run in runs.as_array().into_iter().flatten() {
            if number(run, "active_seconds").unwrap_or(0.0) < ORPHAN_MIN_ACTIVE {
                continue;
            }
            let mut run = run.clone();
            let Some(fields) = run.as_object_mut() else {
                continue;
            };
            fields.insert("ended_at".into(), json!(seen));
            fields.insert("status".into(), json!("ended"));
            fields.insert("pause_reason".into(), json!("offline"));
            fields.insert("provisional".into(), json!(true));
            if insert(db, collector, &run, now, false).await?.is_some() {
                saved += 1;
            }
        }
        // Only if no newer push came in meanwhile.
        sqlx::query(
            "DELETE FROM grind_live WHERE collector_id=$1 AND updated_at < now() - make_interval(secs => $2)",
        )
        .bind(collector)
        .bind(ORPHAN_SECONDS)
        .execute(db)
        .await?;
    }
    Ok(saved)
}

pub async fn close_orphans_loop(db: PgPool) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
    loop {
        tick.tick().await;
        match close_orphans(&db, unix_now()).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(runs = n, "saved open grind runs of clients that stopped"),
            Err(error) => tracing::warn!(%error, "closing open grind runs failed"),
        }
    }
}

/// Open runs of every client linked to this account that pushed recently.
pub async fn live_of(db: &PgPool, account: i64) -> sqlx::Result<Value> {
    let rows: Vec<(Value, f64)> = sqlx::query_as(
        "SELECT l.runs, extract(epoch FROM l.updated_at)::float8 FROM grind_live l
         JOIN collectors c ON c.id = l.collector_id
         WHERE c.account_id = $1 AND l.updated_at > now() - make_interval(secs => $2)
         ORDER BY l.updated_at DESC",
    )
    .bind(account)
    .bind(LIVE_SECONDS)
    .fetch_all(db)
    .await?;
    let mut out = Vec::new();
    for (runs, at) in rows {
        for mut run in runs.as_array().cloned().unwrap_or_default() {
            if let Some(object) = run.as_object_mut() {
                object.insert("live_at".into(), json!(at));
            }
            out.push(run);
        }
    }
    Ok(Value::Array(out))
}

fn live_code() -> String {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).expect("rng");
    bytes
        .iter()
        .map(|b| CODE_ALPHABET[*b as usize % CODE_ALPHABET.len()] as char)
        .collect()
}

/// The watch code of one of the account's open runs (made once per run); None when it is not open.
pub async fn live_share_code(
    db: &PgPool,
    account: i64,
    run_id: &str,
) -> sqlx::Result<Option<String>> {
    let collector: Option<i64> = sqlx::query_scalar(
        "SELECT l.collector_id FROM grind_live l JOIN collectors c ON c.id = l.collector_id
         WHERE c.account_id = $1 AND l.updated_at > now() - make_interval(secs => $3)
           AND l.runs @> jsonb_build_array(jsonb_build_object('id', $2::text)) LIMIT 1",
    )
    .bind(account)
    .bind(run_id)
    .bind(LIVE_SECONDS)
    .fetch_optional(db)
    .await?;
    let Some(collector) = collector else {
        return Ok(None);
    };
    sqlx::query("INSERT INTO grind_live_shares (code, collector_id, run_id) VALUES ($1,$2,$3) ON CONFLICT (collector_id, run_id) DO NOTHING")
        .bind(live_code())
        .bind(collector)
        .bind(run_id)
        .execute(db)
        .await?;
    sqlx::query_scalar("SELECT code FROM grind_live_shares WHERE collector_id=$1 AND run_id=$2")
        .bind(collector)
        .bind(run_id)
        .fetch_optional(db)
        .await
}

/// The open run behind a watch code and when its client last pushed it; None once it ended.
pub async fn watch_run(db: &PgPool, code: &str) -> sqlx::Result<Option<(Value, f64)>> {
    if code.len() != 16 || !code.bytes().all(|b| CODE_ALPHABET.contains(&b)) {
        return Ok(None);
    }
    sqlx::query_as(
        "SELECT r.value, extract(epoch FROM l.updated_at)::float8
         FROM grind_live_shares s JOIN grind_live l ON l.collector_id = s.collector_id,
              jsonb_array_elements(l.runs) r(value)
         WHERE s.code = $1 AND r.value->>'id' = s.run_id AND l.updated_at > now() - make_interval(secs => $2)",
    )
    .bind(code)
    .bind(LIVE_SECONDS)
    .fetch_optional(db)
    .await
}

async fn share_live(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(run): Path<String>,
) -> Response {
    let session = match crate::contributors::writable(&state, &headers).await {
        Ok(s) => s,
        Err(response) => return response,
    };
    if run.len() != 32 || !run.bytes().all(|b| b.is_ascii_hexdigit()) {
        return error(StatusCode::NOT_FOUND, "Not found");
    }
    match live_share_code(&state.db, session.id, &run.to_ascii_lowercase()).await {
        Ok(Some(code)) => Json(json!({"ok": true, "code": code,
            "url": format!("https://{}/grind/watch/{code}", state.settings.hostname)}))
        .into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "ended"),
        Err(e) => internal(e),
    }
}

async fn watch(
    State(state): State<AppState>,
    ClientAddr(addr): ClientAddr,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> Response {
    if let Err(response) = reader(&state, &headers, &addr, "grind-watch").await {
        return response;
    }
    match watch_run(&state.db, &code).await {
        Ok(Some((mut run, at))) => {
            let _ = name_maps(&state.db, std::slice::from_mut(&mut run)).await;
            let mut response = Json(json!({"run": run, "live_at": at})).into_response();
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Ok(None) => error(StatusCode::NOT_FOUND, "ended"),
        Err(e) => internal(e),
    }
}

async fn live_push(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let collector = match client(&state, &headers, "grind-live", 30).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let runs = (body.len() <= MAX_RUN * 2)
        .then(|| serde_json::from_slice::<Value>(&body).ok())
        .flatten()
        .and_then(|v| v.get("runs").and_then(Value::as_array).cloned());
    let Some(runs) = runs else {
        return error(StatusCode::BAD_REQUEST, "Invalid live runs");
    };
    match store_live(&state.db, collector, &runs, unix_now()).await {
        Ok(kept) => Json(json!({"ok": true, "runs": kept})).into_response(),
        Err(e) => internal(e),
    }
}

/// The fields a run read from the screen on the website keeps as sent: what the status bar shows.
/// Mesos, pickups and potions used come as raw counts and are priced here (`price_screen_run`);
/// kills are not read, so nothing on the map boards comes from a page.
const SCREEN_FIELDS: [&str; 19] = [
    "id",
    "status",
    "pause_reason",
    "started_at",
    "ended_at",
    "active_seconds",
    "idle_seconds",
    "level",
    "level_start",
    "exp",
    "exp_now",
    "exp_percent",
    "exp_per_hour",
    "exp_per_hour_5m",
    "exp_per_hour_1m",
    "percent_per_hour",
    "eta_seconds",
    "rate_history",
    "vitals",
];

fn bounded(v: Option<&Value>, max: f64) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|n| n.is_finite() && (0.0..=max).contains(n))
}

/// A run from the website's screen reader, cut down to `SCREEN_FIELDS` plus checked raw counts
/// (`mesos`, `loot` as names and quantities, `consumables` as item IDs and uses), marked
/// `source: "screen"`; None when it is not an object.
pub fn screen_run_value(run: &Value) -> Option<Value> {
    let fields = run.as_object()?;
    let mut out = serde_json::Map::new();
    for key in SCREEN_FIELDS {
        if let Some(value) = fields.get(key) {
            out.insert(key.into(), value.clone());
        }
    }
    if let Some(Value::Array(points)) = out.get_mut("rate_history") {
        // Only the EXP rate is read; each point keeps its times and EXP.
        points.truncate(64);
        for point in points.iter_mut() {
            if let Some(object) = point.as_object_mut() {
                object.retain(|k, _| matches!(k.as_str(), "t" | "clock" | "exp"));
            }
        }
    }
    let loot: Vec<Value> = fields
        .get("loot")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(100)
        .filter_map(|row| {
            let name = row.get("name")?.as_str()?.trim();
            let quantity = bounded(row.get("quantity"), 100_000.0)?;
            if name.is_empty() || name.len() > 60 || quantity < 1.0 {
                return None;
            }
            let mut loot = json!({"name": name, "quantity": quantity.round(), "t": bounded(row.get("t"), 1e11)});
            if name.ends_with("...") {
                if let Some(tab) = row.get("tab").and_then(Value::as_str).filter(|s| tab_category(s).is_some()) {
                    loot["tab"] = json!(tab);
                }
            }
            Some(loot)
        })
        .collect();
    let used: Vec<Value> = fields
        .get("consumables")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(8)
        .filter_map(|row| {
            // Not known (None) is fine; an ID outside potions, food and pet food is not a consumable.
            let item = match row.get("item_id") {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.as_i64().filter(|id| (2_000_000..2_130_000).contains(id))?),
            };
            let used = bounded(row.get("used"), 100_000.0)?;
            let slot = bounded(row.get("slot"), 7.0);
            (used >= 1.0).then(|| json!({"item_id": item, "slot": slot, "used": used.round(),
                "estimated": row.get("estimated").and_then(Value::as_bool).unwrap_or(false),
                "remaining": bounded(row.get("remaining"), 100_000.0)}))
        })
        .collect();
    // The minimap's titles as read, with how often; `price_screen_run` turns them into the map.
    let titles: Vec<Value> = fields
        .get("map_titles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(8)
        .filter_map(|t| {
            let text = |k: &str| t.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty() && v.len() <= 60);
            let count = bounded(t.get("count"), 1e6)?;
            Some(json!({"street": text("street")?, "name": text("name")?, "count": count}))
        })
        .collect();
    if !titles.is_empty() {
        out.insert("map_titles".into(), Value::Array(titles));
    }
    let level = out.get("level").cloned().unwrap_or(Value::Null);
    out.insert("character".into(), json!({"level": level}));
    out.insert("source".into(), json!("screen"));
    out.insert("kills".into(), json!(0));
    out.insert("mesos".into(), json!(bounded(fields.get("mesos"), 1e10).unwrap_or(0.0).round()));
    out.insert("loot".into(), Value::Array(loot));
    out.insert("consumables".into(), Value::Array(used));
    // The pages draw these lists for every run.
    for key in ["mobs", "drops", "segments", "buffs", "attacks", "casts"] {
        out.insert(key.into(), json!([]));
    }
    Some(Value::Object(out))
}

/// Edit distance between two names (case ignored).
fn name_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.to_lowercase().chars().collect(), b.to_lowercase().chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for j in 0..b.len() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(*ca != b[j])).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// The catalogue import updates map and item names together. Keep IDs
/// ordered to break ties exactly as the old ORDER BY id query did.
pub(crate) struct ScreenNames {
    maps: Vec<MapRow>,
    items: HashMap<String, Vec<(i32, String)>>,
}

fn name_prefix(name: &str) -> String {
    name.chars().take(2).collect::<String>().to_lowercase()
}

impl ScreenNames {
    pub(crate) async fn load(db: &PgPool) -> sqlx::Result<Self> {
        let rows: Vec<(i32, String)> = sqlx::query_as(
            "SELECT id, name_en FROM items WHERE name_en <> '' ORDER BY id"
        ).fetch_all(db).await?;
        let mut items = HashMap::new();
        for (id, name) in rows {
            items.entry(name_prefix(&name)).or_insert_with(Vec::new).push((id, name));
        }
        Ok(Self { maps: map_list(db).await?, items })
    }
}

fn tab_category(tab: &str) -> Option<i32> {
    match tab {
        "Equip" => Some(1),
        "Use" => Some(2),
        "Setup" => Some(3),
        "Etc" => Some(4),
        "Cash" => Some(5),
        _ => None,
    }
}

// Ellipses are drawn by the game. A prefix shared by two items must not
// silently inherit the price of whichever happens to come first.
fn unique_prefix(items: &[(i32, String)], prefix: &str, tab: Option<&str>) -> Option<i32> {
    if prefix.contains('?') || prefix.chars().filter(|c| c.is_alphanumeric()).count() < 4 {
        return None;
    }
    let category = tab.and_then(tab_category);
    let mut hits = items.iter().filter(|(id, en)| {
        category.is_none_or(|n| id / 1_000_000 == n)
            && en.len() > prefix.len()
            && en.get(..prefix.len()).is_some_and(|start| prefix.eq_ignore_ascii_case(start))
    });
    let id = hits.next()?.0;
    hits.next().is_none().then_some(id)
}

/// Exact name first, otherwise search only the same two-letter prefix.
/// Missing glyphs may include the prefix itself, so they still use ILIKE.
async fn item_ids(db: &PgPool, index: &ScreenNames, loot: &[Value]) -> sqlx::Result<HashMap<usize, i32>> {
    let mut out = HashMap::new();
    for (i, row) in loot.iter().enumerate() {
        let Some(name) = row["name"].as_str() else { continue };
        let candidates = index.items.get(&name_prefix(name)).map_or(&[][..], Vec::as_slice);
        if let Some((id, _)) = candidates.iter().find(|(_, en)| name.eq_ignore_ascii_case(en)) {
            out.insert(i, *id);
            continue;
        }
        if let Some(prefix) = name.strip_suffix("...") {
            if let Some(id) = unique_prefix(candidates, prefix, row["tab"].as_str()) {
                out.insert(i, id);
            }
            continue;
        }
        // Read from the screen with glyphs that did not read ("Pum?kin Piece", "?elvic Bone"):
        // a "?" is a wildcard. Only accept a unique match.
        if name.contains('?') && name.chars().filter(|c| c.is_alphanumeric()).count() >= 4 {
            let pattern: String = name
                .chars()
                .map(|c| match c {
                    '?' => "%".to_string(),
                    '%' | '_' | '\\' => format!("\\{c}"),
                    c => c.to_string(),
                })
                .collect();
            let fits: Vec<(i32,)> = sqlx::query_as("SELECT id FROM items WHERE name_en ILIKE $1 ORDER BY id LIMIT 2")
                .bind(&pattern)
                .fetch_all(db)
                .await?;
            if let [(id,)] = fits[..] {
                out.insert(i, id);
            }
            continue;
        }
        let len = name.chars().count();
        let mut close: Vec<(usize, i32)> = candidates
            .iter()
            .filter(|(_, en)| en.chars().count().abs_diff(len) <= 2)
            .map(|(id, en)| (name_distance(name, en), *id))
            .filter(|(d, _)| *d <= 2)
            .collect();
        close.sort();
        if let Some(&(d, id)) = close.first() {
            if close.get(1).is_none_or(|next| next.0 > d) {
                out.insert(i, id);
            }
        }
    }
    Ok(out)
}

/// The map of a minimap title read from the screen: street and name together nearest by edit
/// distance (as shares of their lengths, case ignored), when clearly nearer than any other map.
/// A stretched screen misreads letters, so a near match is enough: "vicmrnrRned" / "Camp 2" is
/// Victoria Road's Camp 2.
pub async fn screen_map(db: &PgPool, street: &str, name: &str) -> sqlx::Result<Option<(i32, String)>> {
    Ok(match_map(&map_list(db).await?, street, name))
}

/// (id, English name, English street, Chinese name) of every released map.
type MapRow = (i32, String, String, String);

async fn map_list(db: &PgPool) -> sqlx::Result<Vec<MapRow>> {
    sqlx::query_as(
        "SELECT id, name_en, COALESCE(street_en, ''), COALESCE(NULLIF(name_zh, ''), NULLIF(name_tw, ''), name_en)
         FROM maps WHERE NOT unreleased",
    )
    .fetch_all(db)
    .await
}

/// A minimap title is compared against every released map. Myers' bit-vector
/// algorithm computes the same Levenshtein distance for the common case of a
/// short ASCII title. Keep the Unicode distance and normalization otherwise.
struct TitlePattern<'a> {
    text: &'a str,
    masks: [u64; 128],
    top: u64,
}

impl<'a> TitlePattern<'a> {
    fn new(text: &'a str) -> Self {
        let mut masks = [0; 128];
        let mut top = 0;
        if text.is_ascii() && (1..=64).contains(&text.len()) {
            for (pos, b) in text.bytes().enumerate() {
                top = 1u64 << pos;
                masks[b.to_ascii_lowercase() as usize] |= top;
            }
        }
        Self { text, masks, top }
    }

    fn share(&self, other: &str) -> f64 {
        if self.top == 0 || !other.is_ascii() {
            let len = self.text.chars().count().max(other.chars().count()).max(1);
            return name_distance(self.text, other) as f64 / len as f64;
        }
        let mut distance = self.text.len();
        // Signs of adjacent differences in one edit-distance column.
        let (mut pos, mut neg) = (!0u64, 0u64);
        for b in other.bytes() {
            let equal = self.masks[b.to_ascii_lowercase() as usize];
            let vertical = equal | neg;
            let horizontal = (((equal & pos).wrapping_add(pos)) ^ pos) | equal;
            let plus = neg | !(horizontal | pos);
            let minus = pos & horizontal;
            distance += usize::from(plus & self.top != 0);
            distance -= usize::from(minus & self.top != 0);
            let plus = (plus << 1) | 1;
            pos = (minus << 1) | !(vertical | plus);
            neg = plus & vertical;
        }
        distance as f64 / self.text.len().max(other.len()) as f64
    }
}

fn match_map(maps: &[MapRow], street: &str, name: &str) -> Option<(i32, String)> {
    let title = TitlePattern::new(name);
    let area = TitlePattern::new(street);
    let mut scored: Vec<(f64, i32, &str, &str, &str)> = maps
        .iter()
        .map(|(id, en, st, zh)| (title.share(en) + area.share(st), *id, en.as_str(), zh.as_str(), st.as_str()))
        .collect();
    scored.sort_by(|a, b| a.0.total_cmp(&b.0));
    let &(best, id, en, zh, road) = scored.first()?;
    // Maps of one name and street (instances) are one map here: the margin counts other names.
    let other = scored.iter().find(|s| s.2 != en).map_or(f64::MAX, |s| s.0);
    // A single numeral in a long map title contributes less than 0.1.
    // Keep an explicitly read Roman suffix when it breaks a close tie
    // between siblings with the same base name and street.
    fn roman(text: &str) -> Option<(&str, &str)> {
        let (base, n) = text.trim_end_matches(|c: char| !c.is_alphanumeric()).rsplit_once(' ')?;
        matches!(n, "I" | "II" | "III" | "IV" | "V" | "VI" | "VII" | "VIII" | "IX" | "X").then_some((base, n))
    }
    let numbered = || {
        let Some((base, suffix)) = roman(en) else { return false };
        if roman(name).map(|(_, n)| n) != Some(suffix) {
            return false;
        }
        scored.iter().filter(|s| s.2 != en && s.0 - best < 0.1).all(|s| {
            s.4 == road && roman(s.2).is_some_and(|(b, n)| b == base && n != suffix)
        })
    };
    (best <= 0.75 && other > best && (other - best >= 0.1 || numbered())).then(|| (id, zh.to_string()))
}

// Same default valuation as grind_pricing.Prices. Some ordinary drops
// have neither trades nor a database sell price.
fn screen_loot_price(id: i32, typical: Option<f64>, npc: Option<f64>) -> (f64, Option<&'static str>) {
    static PRICES: std::sync::OnceLock<HashMap<i32, f64>> = std::sync::OnceLock::new();
    if id == 2020027 {
        return (750.0, Some("按回复量"));
    }
    let sell = npc.or_else(|| {
        PRICES.get_or_init(|| serde_json::from_str(include_str!("grind_npc_prices.json")).expect("NPC prices"))
            .get(&id).copied()
    });
    if let Some(t) = typical {
        if id / 10000 != 400 || sell.is_none_or(|s| t > s * 1.3) {
            return (t, Some("成交中位"));
        }
    }
    sell.map_or((0.0, None), |s| (s, Some("NPC 回收价")))
}

fn screen_cost(id: Option<i32>, typical: Option<f64>, shop: Option<f64>) -> f64 {
    match id {
        Some(2020027) => 750.0,
        Some(i) if matches!(i / 10000, 207 | 233) => 0.0,
        _ => typical.or(shop).unwrap_or(0.0),
    }
}

/// Resolve the map, item names and prices of a run read from the screen.
pub async fn price_screen_run(db: &PgPool, run: &mut Value, now: f64) -> sqlx::Result<()> {
    price_screen_run_cached(db, &crate::catalog_cache::CatalogCache::default(), run, now).await
}

pub async fn price_screen_run_cached(
    db: &PgPool, cache: &crate::catalog_cache::CatalogCache, run: &mut Value, now: f64,
) -> sqlx::Result<()> {
    let hours = number(run, "active_seconds").unwrap_or(0.0) / 3600.0;
    let Some(fields) = run.as_object_mut() else {
        return Ok(());
    };
    let has_names = ["map_titles", "loot"].iter().any(|&k|
        fields.get(k).and_then(Value::as_array).is_some_and(|rows| !rows.is_empty()));
    let index = if has_names { Some(cache.screen_names(db).await?) } else { None };
    // The run's map: each title read matched to a map, counts added up per map, the most read.
    let titles: Vec<Value> = fields.get("map_titles").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut votes: Vec<(i32, String, f64)> = Vec::new();
    let maps = index.as_ref().map_or(&[][..], |names| names.maps.as_slice());
    for t in &titles {
        let text = |k: &str| t.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        if let Some((id, zh)) = match_map(maps, &text("street"), &text("name")) {
            let count = t.get("count").and_then(Value::as_f64).unwrap_or(1.0);
            match votes.iter_mut().find(|v| v.0 == id) {
                Some(v) => v.2 += count,
                None => votes.push((id, zh, count)),
            }
        }
    }
    if let Some((id, zh, _)) = votes.into_iter().max_by(|a, b| a.2.total_cmp(&b.2)) {
        fields.insert("map_id".into(), json!(id));
        fields.insert("map_name".into(), json!(zh));
    }
    let loot: Vec<Value> = fields.get("loot").and_then(Value::as_array).cloned().unwrap_or_default();
    let used: Vec<Value> = fields.get("consumables").and_then(Value::as_array).cloned().unwrap_or_default();
    let ids = match index {
        Some(index) => item_ids(db, &index, &loot).await?,
        None => HashMap::new(),
    };
    let mut all: Vec<i32> = ids.values().copied().collect();
    all.extend(used.iter().filter_map(|r| r.get("item_id").and_then(Value::as_i64)).map(|v| v as i32));
    all.sort();
    all.dedup();
    let priced = if all.is_empty() {
        Value::Null
    } else {
        crate::grind::price_rows(db, &all, &[], &[], now).await?
    };
    let price = |id: i32| priced["prices"].get(id.to_string()).cloned().unwrap_or(Value::Null);
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64).filter(|n| *n > 0.0);
    let mut item_value = 0f64;
    let loot_rows: Vec<Value> = loot
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let name = row["name"].as_str().unwrap_or_default();
            let quantity = row["quantity"].as_f64().unwrap_or(0.0);
            let Some(&id) = ids.get(&i) else {
                return json!({"t": row["t"], "kind": "loot", "item_id": null, "name": name, "quantity": quantity,
                    "unit": 0, "basis": null, "value": 0, "priced": false, "notable": false});
            };
            let p = price(id);
            let (unit, basis) = screen_loot_price(id, num(&p, "typical"), num(&p, "npc_sell"));
            item_value += unit * quantity;
            json!({"t": row["t"], "kind": "loot", "item_id": id, "name": p.get("name").cloned().unwrap_or(json!(name)),
                "quantity": quantity, "unit": unit, "basis": basis, "value": unit * quantity, "priced": unit > 0.0, "notable": false})
        })
        .collect();
    let mut consume_cost = 0f64;
    let used_rows: Vec<Value> = used
        .iter()
        .map(|row| {
            let used = row["used"].as_f64().unwrap_or(0.0);
            let id = row.get("item_id").and_then(Value::as_i64).map(|v| v as i32);
            let p = id.map(price).unwrap_or(Value::Null);
            let unit = screen_cost(id, num(&p, "typical"), num(&p, "npc_shop"));
            consume_cost += unit * used;
            let slot = row["slot"].as_f64().map(|s| s as i64 + 1);
            json!({"item_id": id, "name": p.get("name").cloned().unwrap_or_else(|| json!(slot.map(|s| format!("快捷栏第 {s} 格")))),
                "used": used, "cost": unit * used, "remaining": row["remaining"], "estimated": row["estimated"],
                "per_hour": (hours > 0.0).then(|| used / hours), "minutes_left": null})
        })
        .collect();
    let drops: Vec<Value> = loot_rows
        .iter()
        .filter(|r| r["item_id"].is_number())
        .map(|r| json!({"item_id": r["item_id"], "name": r["name"], "quantity": r["quantity"]}))
        .collect();
    let mesos = fields.get("mesos").and_then(Value::as_f64).unwrap_or(0.0);
    let net = mesos + item_value - consume_cost;
    let per_hour = |v: f64| (hours > 0.0).then(|| v / hours);
    fields.insert("loot".into(), Value::Array(loot_rows));
    fields.insert("consumables".into(), Value::Array(used_rows));
    fields.insert("drops".into(), Value::Array(drops));
    fields.insert("item_value".into(), json!(item_value));
    fields.insert("consume_cost".into(), json!(consume_cost));
    fields.insert("mesos_spent".into(), json!(0));
    fields.insert("net".into(), json!(net.round()));
    fields.insert("net_per_hour".into(), json!(per_hour(net)));
    fields.insert("cash_per_hour".into(), json!(per_hour(mesos)));
    fields.insert("pending_prices".into(), json!(0));
    Ok(())
}

/// The account's own row for runs read from the screen on the website. Never active: it
/// has no usable token, is not a device and is not on the contributor board; it only owns
/// runs, so the account's live view, history and share links treat them like a client's.
pub async fn screen_collector(db: &PgPool, account: i64) -> sqlx::Result<i64> {
    // An UPSERT with UPDATE OF account_id fires the statement-level
    // contribution_membership_lock even when the owner never changes.
    // Recurring syncs are read-only here and need no market writer lock.
    let public_id = format!("web-grind-{account}");
    let lookup = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT id FROM collectors WHERE public_id=$1 AND account_id=$2 AND source='screen' AND NOT active",
        )
        .bind(&public_id)
        .bind(account)
    };
    if let Some(id) = lookup().fetch_optional(db).await? {
        return Ok(id);
    }
    let mut token = [0u8; 32];
    getrandom::getrandom(&mut token).expect("rng");
    let created = sqlx::query_scalar(
        "INSERT INTO collectors (public_id, token_hash, source, account_id, active, listed)
         VALUES ($1, $2, 'screen', $3, false, false)
         ON CONFLICT (public_id) DO NOTHING
         RETURNING id",
    )
    .bind(&public_id)
    .bind(crate::auth::token_hash(&hex::encode(token)))
    .bind(account)
    .fetch_optional(db)
    .await?;
    match created {
        Some(id) => Ok(id),
        // A concurrent tab may have won the insert. Use a new snapshot
        // to see its committed row and check the identity again.
        None => lookup().fetch_one(db).await,
    }
}

async fn screen_account(state: &AppState, headers: &HeaderMap, scope: &str, per_minute: usize) -> Result<i64, Response> {
    let session = crate::contributors::writable(state, headers).await?;
    if !state.limiter.allow(&format!("{scope}:{}", session.id), per_minute) {
        return Err(error(StatusCode::TOO_MANY_REQUESTS, "Rate limited"));
    }
    screen_collector(&state.db, session.id).await.map_err(internal)
}

/// `POST /api/v1/grind/screen/live {runs: [run]}`: the open run of the website's screen
/// reader (an empty list when it stops), shown in the account's live view and watch links.
async fn screen_live(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let collector = match screen_account(&state, &headers, "grind-screen-live", 30).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let runs = (body.len() <= MAX_RUN)
        .then(|| serde_json::from_slice::<Value>(&body).ok())
        .flatten()
        .and_then(|v| v.get("runs").and_then(Value::as_array).cloned());
    let Some(runs) = runs else {
        return error(StatusCode::BAD_REQUEST, "Invalid live runs");
    };
    let now = unix_now();
    let mut runs: Vec<Value> = runs.iter().take(1).filter_map(screen_run_value).collect();
    for run in runs.iter_mut() {
        if let Err(e) = price_screen_run_cached(&state.db, &state.catalog, run, now).await {
            return internal(e);
        }
    }
    match store_live(&state.db, collector, &runs, now).await {
        Ok(kept) => Json(json!({"ok": true, "kept": kept, "runs": runs})).into_response(),
        Err(e) => internal(e),
    }
}

/// `POST /api/v1/grind/screen/run {run}`: a finished run of the website's screen reader,
/// kept in the account's history; also clears its live row.
async fn screen_run(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let collector = match screen_account(&state, &headers, "grind-screen-run", 20).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(mut run) = body_run(&body).and_then(|run| screen_run_value(&run)) else {
        return error(StatusCode::BAD_REQUEST, "Invalid grind run");
    };
    let now = unix_now();
    if let Err(e) = price_screen_run_cached(&state.db, &state.catalog, &mut run, now).await {
        return internal(e);
    }
    match store(&state.db, collector, &run, now).await {
        Ok(Some(id)) => {
            let _ = store_live(&state.db, collector, &[], now).await;
            Json(json!({"ok": true, "row": id})).into_response()
        }
        Ok(None) => error(StatusCode::BAD_REQUEST, "Invalid grind run"),
        Err(e) => internal(e),
    }
}

/// `POST /api/v1/grind/screen/price {run}`: the screen reader's run priced and its map matched,
/// nothing saved. Signed-out visitors use it for the live card and the summary at the end.
async fn screen_price(State(state): State<AppState>, ClientAddr(addr): ClientAddr, headers: HeaderMap, body: Bytes) -> Response {
    if !crate::contributors::origin_ok(&state, &headers) {
        return error(StatusCode::FORBIDDEN, "invalid_request");
    }
    if !state.limiter.allow(&format!("grind-screen-price:{addr}"), 20) {
        return error(StatusCode::TOO_MANY_REQUESTS, "Rate limited");
    }
    let Some(mut run) = body_run(&body).and_then(|run| screen_run_value(&run)) else {
        return error(StatusCode::BAD_REQUEST, "Invalid grind run");
    };
    match price_screen_run_cached(&state.db, &state.catalog, &mut run, unix_now()).await {
        Ok(()) => Json(json!({"run": run})).into_response(),
        Err(e) => internal(e),
    }
}

async fn my_live(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let account = match account(&state, &headers).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    match live_of(&state.db, account).await {
        Ok(runs) => {
            let mut response = Json(json!({"runs": runs})).into_response();
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Err(e) => internal(e),
    }
}

async fn admin(state: &AppState, headers: &HeaderMap) -> Result<i64, Response> {
    let account = account(state, headers).await?;
    match crate::contributors::is_admin(state, account).await {
        Ok(true) => Ok(account),
        Ok(false) => Err(error(StatusCode::FORBIDDEN, "admin_only")),
        Err(e) => Err(internal(e)),
    }
}

/// (runs, updated at, collector, owner's nickname, owner's sign-in) of a live row.
type LiveRow = (Value, f64, i64, Option<String>, Option<String>);
/// (run id, summary, collector, owner's nickname, owner's sign-in).
type OwnedRun = (i64, Value, i64, Option<String>, Option<String>);

/// How the owner signs in (user name, else Google address), for admins: a temporary
/// nickname says nothing about who it is, and the screen reader has no character name.
const OWNER_SIGN_IN: &str = "COALESCE((SELECT username FROM account_passwords WHERE account_id = a.id), a.email)";

fn owner_json(collector: i64, nickname: &Option<String>, sign_in: &Option<String>) -> Value {
    json!({"collector": collector, "nickname": nickname, "account": sign_in})
}

/// Without names, for everyone who is not an admin: the character, the account, party
/// members in the damage table (本人 / 队友 1, 2…), who found a drop, the share code.
pub fn anonymize(run: &mut Value) {
    let Some(object) = run.as_object_mut() else {
        return;
    };
    if let Some(character) = object.get_mut("character").and_then(Value::as_object_mut) {
        character.remove("name");
        character.remove("key");
        character.remove("id");
    }
    object.remove("owner");
    object.remove("share_code");
    object.remove("party");
    if let Some(players) = object.get_mut("combat").and_then(Value::as_array_mut) {
        let mut mates = 0;
        for player in players.iter_mut().filter_map(Value::as_object_mut) {
            let own = player.get("self").and_then(Value::as_bool).unwrap_or(false);
            let label = if own {
                "本人".to_string()
            } else {
                mates += 1;
                format!("队友 {mates}")
            };
            player.insert("name".into(), json!(label));
            player.remove("character_id");
        }
    }
    for list in ["finds", "drops", "recent", "ground"] {
        if let Some(rows) = object.get_mut(list).and_then(Value::as_array_mut) {
            for row in rows.iter_mut().filter_map(Value::as_object_mut) {
                for key in ["by_name", "taker_name", "taker"] {
                    row.remove(key);
                }
            }
        }
    }
}

async fn viewer_is_admin(state: &AppState, headers: &HeaderMap) -> Result<bool, Response> {
    match crate::contributors::session(state, headers).await? {
        Some(session) => crate::contributors::is_admin(state, session.id)
            .await
            .map_err(internal),
        None => Ok(false),
    }
}

/// Everyone: every client's open runs and latest runs; names only for admins.
async fn everyone(
    State(state): State<AppState>,
    ClientAddr(addr): ClientAddr,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = reader(&state, &headers, &addr, "grind-everyone").await {
        return response;
    }
    match viewer_is_admin(&state, &headers).await {
        Ok(full) => overview(&state, full).await,
        Err(response) => response,
    }
}

/// Everyone: one run of any client; names only for admins.
async fn everyone_run(
    State(state): State<AppState>,
    ClientAddr(addr): ClientAddr,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(response) = reader(&state, &headers, &addr, "grind-everyone").await {
        return response;
    }
    match viewer_is_admin(&state, &headers).await {
        Ok(full) => one_run(&state, &id, full).await,
        Err(response) => response,
    }
}

/// Admins: every account's open runs and latest runs, each with its owner.
async fn admin_overview(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = admin(&state, &headers).await {
        return response;
    }
    overview(&state, true).await
}

async fn overview(state: &AppState, full: bool) -> Response {
    let live: Result<Vec<LiveRow>, _> = sqlx::query_as(&format!(
        "SELECT l.runs, extract(epoch FROM l.updated_at)::float8, l.collector_id, a.nickname, {OWNER_SIGN_IN}
         FROM grind_live l JOIN collectors c ON c.id = l.collector_id LEFT JOIN accounts a ON a.id = c.account_id
         WHERE l.updated_at > now() - make_interval(secs => $1) ORDER BY l.updated_at DESC"
    ))
    .bind(LIVE_SECONDS)
    .fetch_all(&state.db)
    .await;
    let runs: Result<Vec<OwnedRun>, _> = sqlx::query_as(&format!(
        "SELECT r.id, r.summary - 'rate_history' - 'loot' - 'consumables' - 'segments' - 'attacks' - 'casts' - 'mobs' - 'drops' - 'finds'
                - 'recent' - 'buffs' - 'combat' - 'damage', r.collector_id, a.nickname, {OWNER_SIGN_IN}
         FROM grind_runs r JOIN collectors c ON c.id = r.collector_id LEFT JOIN accounts a ON a.id = c.account_id
         ORDER BY r.started_at DESC LIMIT 300"
    ))
    .fetch_all(&state.db)
    .await;
    let (live, runs) = match (live, runs) {
        (Ok(l), Ok(r)) => (l, r),
        (Err(e), _) | (_, Err(e)) => return internal(e),
    };
    let mut open = Vec::new();
    for (list, at, collector, nickname, sign_in) in &live {
        for mut run in list.as_array().cloned().unwrap_or_default() {
            if let Some(object) = run.as_object_mut() {
                object.insert("live_at".into(), json!(at));
                object.insert("owner".into(), owner_json(*collector, nickname, sign_in));
            }
            if !full {
                anonymize(&mut run);
            }
            open.push(run);
        }
    }
    let finished: Vec<Value> = runs
        .into_iter()
        .map(|(id, mut run, collector, nickname, sign_in)| {
            if let Some(object) = run.as_object_mut() {
                object.insert("row".into(), json!(id));
                object.insert("owner".into(), owner_json(collector, &nickname, &sign_in));
            }
            if !full {
                anonymize(&mut run);
            }
            run
        })
        .collect();
    let mut response = Json(json!({"live": open, "runs": finished, "names": full})).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Admins: one run of any account.
async fn admin_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(response) = admin(&state, &headers).await {
        return response;
    }
    one_run(&state, &id, true).await
}

async fn one_run(state: &AppState, id: &str, full: bool) -> Response {
    let Ok(id) = id.parse::<i64>() else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    let row: Result<Option<(Value, i64, Option<String>, Option<String>)>, _> = sqlx::query_as(&format!(
        "SELECT r.summary, r.collector_id, a.nickname, {OWNER_SIGN_IN} FROM grind_runs r JOIN collectors c ON c.id = r.collector_id
         LEFT JOIN accounts a ON a.id = c.account_id WHERE r.id=$1"
    ))
    .bind(id)
    .fetch_optional(&state.db)
    .await;
    match row {
        Ok(Some((mut run, collector, nickname, sign_in))) => {
            let _ = name_maps(&state.db, std::slice::from_mut(&mut run)).await;
            let compare = comparison(&state.db, &run, unix_now()).await.ok().flatten();
            if !full {
                anonymize(&mut run);
                return Json(json!({"row": id, "run": run, "comparison": compare, "names": false}))
                    .into_response();
            }
            Json(
                json!({"row": id, "run": run, "comparison": compare, "names": true,
                        "owner": owner_json(collector, &nickname, &sign_in)}),
            )
            .into_response()
        }
        Ok(None) => error(StatusCode::NOT_FOUND, "Not found"),
        Err(e) => internal(e),
    }
}

async fn account(state: &AppState, headers: &HeaderMap) -> Result<i64, Response> {
    match crate::contributors::session(state, headers).await? {
        Some(session) => Ok(session.id),
        None => Err(error(StatusCode::UNAUTHORIZED, "login_required")),
    }
}

/// Runs of every client linked to this account, newest first, without the bulky rows.
pub async fn runs_of(db: &PgPool, account: i64, limit: i64) -> sqlx::Result<Value> {
    // The list leaves out the heavy parts; how many maps a run went through stays (the "+N").
    let rows: Vec<(i64, Value, Option<String>, i32)> = sqlx::query_as(
        "SELECT r.id, r.summary - 'rate_history' - 'loot' - 'consumables' - 'segments' - 'attacks' - 'casts' - 'mobs' - 'drops' - 'finds'
                - 'recent' - 'buffs' - 'combat' - 'damage',
           (SELECT code FROM grind_shares s WHERE s.run=r.id ORDER BY created_at LIMIT 1),
           CASE WHEN jsonb_typeof(r.summary->'segments') = 'array' THEN jsonb_array_length(r.summary->'segments') ELSE 0 END
         FROM grind_runs r JOIN collectors c ON c.id = r.collector_id
         WHERE c.account_id = $1 ORDER BY r.started_at DESC LIMIT $2",
    )
    .bind(account)
    .bind(limit)
    .fetch_all(db)
    .await?;
    let mut runs: Vec<Value> = rows
        .into_iter()
        .map(|(id, mut run, code, segments)| {
            if let Some(object) = run.as_object_mut() {
                object.insert("row".into(), json!(id));
                object.insert("share_code".into(), json!(code));
                object.insert("segment_count".into(), json!(segments));
            }
            run
        })
        .collect();
    name_maps(db, &mut runs).await?;
    Ok(Value::Array(runs))
}

async fn my_runs(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let account = match account(&state, &headers).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    match runs_of(&state.db, account, 300).await {
        Ok(runs) => Json(json!({"runs": runs})).into_response(),
        Err(e) => internal(e),
    }
}

async fn my_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let account = match account(&state, &headers).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Ok(id) = id.parse::<i64>() else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    let row: Result<Option<(Value, Option<String>)>, _> = sqlx::query_as(
        "SELECT r.summary, (SELECT code FROM grind_shares s WHERE s.run=r.id ORDER BY created_at LIMIT 1)
         FROM grind_runs r JOIN collectors c ON c.id = r.collector_id WHERE r.id=$1 AND c.account_id=$2",
    )
    .bind(id)
    .bind(account)
    .fetch_optional(&state.db)
    .await;
    match row {
        Ok(Some((mut run, code))) => {
            let _ = name_maps(&state.db, std::slice::from_mut(&mut run)).await;
            let compare = comparison(&state.db, &run, unix_now()).await.ok().flatten();
            Json(json!({"row": id, "run": run, "share_code": code, "comparison": compare}))
                .into_response()
        }
        Ok(None) => error(StatusCode::NOT_FOUND, "Not found"),
        Err(e) => internal(e),
    }
}

/// Whether the run was synced by one of the account's clients.
pub async fn owns(db: &PgPool, account: i64, run: i64) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM grind_runs r JOIN collectors c ON c.id = r.collector_id
         WHERE r.id=$1 AND c.account_id=$2)",
    )
    .bind(run)
    .bind(account)
    .fetch_one(db)
    .await
}

/// Share one of the signed-in account's runs from the website.
async fn share_mine(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let session = match crate::contributors::writable(&state, &headers).await {
        Ok(s) => s,
        Err(response) => return response,
    };
    let Ok(id) = id.parse::<i64>() else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    match owns(&state.db, session.id, id).await {
        Ok(true) => {}
        Ok(false) => return error(StatusCode::NOT_FOUND, "Not found"),
        Err(e) => return internal(e),
    }
    let options: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let flag = |key: &str| options.get(key).and_then(Value::as_bool).unwrap_or(true);
    match share_code(&state.db, id, flag("show_name"), flag("show_profit")).await {
        Ok(code) => Json(json!({"ok": true, "code": code,
            "url": format!("https://{}/g/{code}", state.settings.hostname)}))
        .into_response(),
        Err(e) => internal(e),
    }
}

/// Maps ranked by median EXP/h per level band, from the anonymous uploads.
pub async fn leaderboard_rows(
    db: &PgPool,
    band: Option<i16>,
    job: Option<i32>,
    now: f64,
) -> sqlx::Result<Value> {
    type Row = (
        i16,
        i32,
        Option<String>,
        Option<String>,
        i64,
        f64,
        f64,
        f64,
        f64,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "WITH s AS (
           SELECT ((g.level - 1) / 5) * 5 + 1 AS band, g.map_id, g.session_id, g.active_seconds,
                  g.exp * 3600.0 / g.active_seconds AS exp_h,
                  (g.mesos + g.item_value - g.consume_cost) * 3600.0 / g.active_seconds AS net_h,
                  g.kills * 3600.0 / g.active_seconds AS kills_h
           FROM grind_segments g JOIN grind_sessions x ON x.id = g.session_id
           WHERE g.level IS NOT NULL AND g.active_seconds >= 300 AND x.ended_at >= to_timestamp($1)
             AND ($2::int2 IS NULL OR ((g.level - 1) / 5) * 5 + 1 = $2) AND ($3::int IS NULL OR g.job = $3))
         SELECT s.band::int2, s.map_id, COALESCE(NULLIF(m.name_zh, ''), m.name_en), m.name_en,
           count(DISTINCT s.session_id)::int8, sum(s.active_seconds)::float8 / 3600,
           percentile_cont(0.5) WITHIN GROUP (ORDER BY s.exp_h), percentile_cont(0.5) WITHIN GROUP (ORDER BY s.net_h),
           percentile_cont(0.5) WITHIN GROUP (ORDER BY s.kills_h)
         FROM s LEFT JOIN maps m ON m.id = s.map_id
         GROUP BY s.band, s.map_id, m.name_zh, m.name_en
         ORDER BY s.band, percentile_cont(0.5) WITHIN GROUP (ORDER BY s.exp_h) DESC LIMIT 300",
    )
    .bind(now - 30.0 * 86400.0)
    .bind(band)
    .bind(job)
    .fetch_all(db)
    .await?;
    Ok(Value::Array(rows.into_iter().map(|(band, map, zh, en, runs, hours, exp, net, kills)| json!({
        "level_from": band, "level_to": band + 4, "map_id": map, "name": zh, "name_en": en, "runs": runs,
        "hours": hours, "exp_per_hour": exp, "net_per_hour": net, "kills_per_hour": kills})).collect()))
}

async fn leaderboard(
    State(state): State<AppState>,
    ClientAddr(addr): ClientAddr,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    if let Err(response) = reader(&state, &headers, &addr, "grind-leaderboard").await {
        return response;
    }
    let param = |name: &str| {
        query
            .as_deref()
            .unwrap_or("")
            .split('&')
            .find_map(|pair| pair.strip_prefix(name).and_then(|v| v.strip_prefix('=')))
            .and_then(|v| v.parse::<i32>().ok())
    };
    let band = param("level").and_then(|l| i16::try_from(((l.clamp(1, 250) - 1) / 5) * 5 + 1).ok());
    match leaderboard_rows(&state.db, band, param("job"), unix_now()).await {
        Ok(rows) => (
            [(header::CACHE_CONTROL, "public, max-age=300")],
            Json(json!({"days": 30, "rows": rows})),
        )
            .into_response(),
        Err(e) => internal(e),
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn wan(value: f64) -> String {
    if value.abs() >= 1e8 {
        format!("{:.1}亿", value / 1e8)
    } else if value.abs() >= 1e4 {
        format!("{:.1}万", value / 1e4)
    } else {
        format!("{}", value.round() as i64)
    }
}

/// Title and description for link previews, from the shared run.
pub fn preview(share: &Value) -> (String, String) {
    let run = &share["run"];
    let who = run["character"]["name"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| {
            run["job_name"]
                .as_str()
                .map(|j| format!("一位{j}"))
                .unwrap_or_else(|| "一位冒险家".into())
        });
    let map = run["map_name"].as_str().unwrap_or("冒险岛");
    let minutes = (number(run, "active_seconds").unwrap_or(0.0) / 60.0).round() as i64;
    let length = if minutes >= 60 {
        format!("{}小时{}分", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}分钟")
    };
    let title = format!("{who}在{map}刷了{length} · 一根蕉");
    let mut parts = vec![];
    if let Some(v) = number(run, "exp_per_hour") {
        parts.push(format!("经验 {}/时", wan(v)));
    }
    if let Some(v) = number(run, "net_per_hour") {
        parts.push(format!("收益 {}/时", wan(v)));
    }
    if let Some(v) = number(run, "kills") {
        parts.push(format!("击杀 {}", v as i64));
    }
    parts.push("一根蕉客户端自动记录经验、掉落和收益".into());
    (title, parts.join(" · "))
}

async fn share_page(State(state): State<AppState>, Path(code): Path<String>) -> Response {
    let root = std::env::var_os("WEB_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "web".into());
    let Ok(shell) = std::fs::read_to_string(root.join("index.html")) else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    let mut meta = String::new();
    if let Ok(Some(found)) = load_share(&state.db, &code, unix_now()).await {
        let (title, description) = preview(&found);
        let url = format!("https://{}/g/{code}", state.settings.hostname);
        meta = format!(
            "<meta property=\"og:type\" content=\"website\"><meta property=\"og:site_name\" content=\"一根蕉\">\
             <meta property=\"og:title\" content=\"{t}\"><meta property=\"og:description\" content=\"{d}\">\
             <meta property=\"og:url\" content=\"{u}\"><meta name=\"description\" content=\"{d}\">\
             <meta name=\"twitter:card\" content=\"summary\"><title>{t}</title>",
            t = escape(&title), d = escape(&description), u = escape(&url));
    }
    let mut html = shell;
    if !meta.is_empty() {
        if let (Some(start), Some(end)) = (html.find("<title>"), html.find("</title>")) {
            html.replace_range(start..end + "</title>".len(), &meta);
        }
    }
    let mut response = Html(html).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_uses_client_prices() {
        assert_eq!(screen_loot_price(4000158, None, None).0, 73.0);
        assert_eq!(screen_loot_price(4000157, Some(70.0), None).0, 63.0);
        assert_eq!(screen_loot_price(4000156, Some(80.0), None).0, 80.0);
        assert_eq!(screen_cost(Some(2000003), Some(160.0), Some(200.0)), 160.0);
        assert_eq!(screen_cost(Some(2020027), None, None), 750.0);
    }

    #[test]
    fn short_labels_need_one_matching_item_in_the_right_bag() {
        let mut items = vec![(1000300, "Ancient Fairy Hat".into()), (4000300, "Ancient Fairy Dust".into())];
        assert_eq!(unique_prefix(&items, "Ancient Fairy", None), None);
        assert_eq!(unique_prefix(&items, "ancient fairy", Some("Etc")), Some(4000300));
        assert_eq!(unique_prefix(&items, "Ancient Fairy", Some("Equip")), Some(1000300));
        assert_eq!(unique_prefix(&items, "Ancient Fairy", Some("Use")), None);
        assert_eq!(unique_prefix(&items, "Anc", Some("Etc")), None);
        items.push((4000301, "Ancient Fairy Wing".into()));
        assert_eq!(unique_prefix(&items, "Ancient Fairy", Some("Etc")), None);
    }

    #[test]
    fn title_pattern_matches_unicode_edit_distance() {
        for len in [0, 1, 2, 7, 20, 60, 63, 64, 65] {
            let name: String = "Aaz 23!?".chars().cycle().take(len).collect();
            let pattern = TitlePattern::new(&name);
            for other in ["", "aAZ 23", "山谷", "Aaz 23!??", &name, &name.repeat(2), &name.to_uppercase()] {
                let width = name.chars().count().max(other.chars().count()).max(1);
                assert_eq!(pattern.share(other), name_distance(&name, other) as f64 / width as f64);
            }
        }
    }

    #[test]
    fn roman_map_suffix_disambiguates_long_titles() {
        let maps: Vec<MapRow> = ["I", "II", "III", "IV"].iter().enumerate()
            .map(|(i, n)| (i as i32, format!("Remains <Tomb> {n}"), "Victoria Road".into(), "遗迹".into())).collect();
        assert_eq!(match_map(&maps, "victoria RoaJ", "Remains -TomI< IV !").unwrap().0, 3);
        assert!(match_map(&maps, "Victoria Road", "Remains <Tomb> ?").is_none());
    }

    #[test]
    fn shares_hide_name_and_money_when_asked() {
        let run = json!({"character": {"name": "Skyyyy", "key": "Skyyyy", "job": 310}, "net": 5, "mesos": 3,
            "loot": [1], "drops": [{"item_id": 1, "quantity": 2, "value": 9}], "kills": 4});
        let view = public_view(run.clone(), false, false);
        assert_eq!(view["character"], json!({"job": 310}));
        assert!(view.get("net").is_none() && view.get("loot").is_none());
        assert_eq!(view["drops"][0], json!({"item_id": 1, "quantity": 2}));
        assert_eq!(public_view(run.clone(), true, true), run);
    }

    #[test]
    fn previews_name_the_run() {
        let share = json!({"run": {"character": {"name": "Skyyyy"}, "map_name": "第2军营", "active_seconds": 9119,
            "exp_per_hour": 196000.0, "net_per_hour": 10000.0, "kills": 1973}});
        let (title, description) = preview(&share);
        assert_eq!(title, "Skyyyy在第2军营刷了2小时32分 · 一根蕉");
        assert!(description.starts_with("经验 19.6万/时 · 收益 1.0万/时 · 击杀 1973"));
        let anonymous = json!({"run": {"job_name": "猎人", "active_seconds": 600}});
        assert!(preview(&anonymous)
            .0
            .starts_with("一位猎人在冒险岛刷了10分钟"));
    }

    #[test]
    fn runs_need_an_id_and_sane_times() {
        let now = 1_800_000_000.0;
        let good = json!({"id": "a".repeat(32), "started_at": now - 100.0, "ended_at": now, "active_seconds": 90,
            "exp": 5, "net": -3, "kills": 2, "map_id": 10004141, "character": {"level": 68, "job": 310}});
        let row = validate(&good, now).unwrap();
        assert_eq!(
            (row.level, row.job, row.map_id, row.net),
            (Some(68), Some(310), Some(10004141), -3)
        );
        let mut bad = good.clone();
        bad["id"] = json!("x");
        assert!(validate(&bad, now).is_none());
        let mut future = good;
        future["ended_at"] = json!(now + 3600.0);
        assert!(validate(&future, now).is_none());
    }
}
