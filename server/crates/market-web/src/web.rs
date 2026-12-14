//! The `web/` tree. Assets at `/web/...` (same prefix as the Python servers, see `web_assets.py`) (cacheable), page routes (`/`,
//! `/prices`, `/sales`, `/watch`, `/alerts`, legacy `/v2`) return the SPA
//! shell `web/index.html`, and the screen collector lives at `/collect`.
//! Read from disk at runtime because `web/collect/pkg/` (the WASM) is a
//! build product, not a source file.

use std::path::Path;

use axum::{
    http::{header, HeaderValue},
    response::Response,
    Router,
};
use tower_http::{
    services::{ServeDir, ServeFile},
    set_header::SetResponseHeaderLayer,
};

use crate::AppState;

/// `wasm-unsafe-eval` lets the collector instantiate its WASM; `media-src
/// blob:` is the screen-share preview; `img-src https:` the item icons;
/// `manifest-src` the web app manifest.
/// `style-src 'unsafe-inline'` only covers style attributes: the UI passes
/// sizes as inline custom properties (`style="--s:28px"`); scripts stay strict.
pub(crate) const CSP: &str = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self'; \
    style-src 'self' 'unsafe-inline'; img-src 'self' https: data: blob:; media-src 'self' blob:; connect-src 'self' http://127.0.0.1:8780; \
    font-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// Client-routed pages (see `web/js/app.js`). Each also matches `/<page>/*`.
pub const PAGE_ROUTES: &[&str] = &[
    "/",
    "/prices",
    "/agent",
    "/selling",
    "/sales",
    "/watch",
    "/alerts",
    "/tools",
    "/hollow",
    "/market",
    "/account",
    "/device",
    "/privacy",
    "/contributors",
    "/traffic",
    "/grind",
    "/v2",
];

/// Entry URLs change with each frontend source build, including server-rendered pages.
pub(crate) fn frontend_asset_version() -> String {
    let root = std::env::var_os("WEB_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("web"));
    std::fs::read_to_string(root.join("react/asset-version.txt"))
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| value.len() == 16 && value.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or_else(|| "dev".to_owned())
}

pub fn routes(web_dir: &Path) -> Router<AppState> {
    let releases = std::env::var_os("COLLECTOR_RELEASE_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| web_dir.join("releases"));
    routes_with_releases(web_dir, &releases)
}

/// Keep collector downloads independent of immutable website deployments.
pub fn routes_with_releases(web_dir: &Path, releases: &Path) -> Router<AppState> {
    let cache = |value: &'static str| {
        SetResponseHeaderLayer::overriding(header::CACHE_CONTROL, HeaderValue::from_static(value))
    };
    // `/web` sets its own policy (`static_files`): hashed and versioned URLs
    // are immutable, HTML and unversioned entry files revalidate.
    let site = Router::new()
        .nest_service("/web", ServeDir::new(web_dir).precompressed_gzip())
        .layer(axum::middleware::from_fn_with_state(
            crate::static_files::StaticFiles::new(web_dir),
            crate::static_files::layer,
        ));
    // Revalidate collector downloads and the collector page on every use.
    let assets = Router::new()
        .nest_service("/web/releases", ServeDir::new(releases))
        .nest_service(
            "/collect",
            ServeDir::new(web_dir.join("collect"))
                .append_index_html_on_directories(true)
                .precompressed_gzip(),
        )
        .layer(cache("no-cache"))
        .merge(site);
    let index = web_dir.join("index.html");
    let mut shell = Router::new();
    for route in PAGE_ROUTES {
        // The HTML is identical except for the initial module/style hints.
        // Local fixtures and deployments without variants use the main shell.
        let entry = match *route {
            "/" | "/prices" | "/sales" | "/v2" => index.clone(),
            "/grind" | "/watch" | "/account" => {
                web_dir.join(format!("react/entry-{}.html", &route[1..]))
            }
            _ => web_dir.join("react/entry-default.html"),
        };
        let file = ServeFile::new(if entry.is_file() { &entry } else { &index });
        shell = shell.route_service(route, file.clone());
        if *route != "/" {
            shell = shell.route_service(&format!("{route}/{{*rest}}"), file);
        }
    }
    // The service worker must sit at the root to control every page.
    let root_files = root_file("/sw.js", web_dir, "text/javascript").merge(root_file(
        "/manifest.webmanifest",
        web_dir,
        "application/manifest+json",
    ));
    assets
        .merge(shell.merge(root_files).layer(cache("no-cache")))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP),
        ))
}

/// `web/<path>` at the site root with an explicit type (none on errors).
fn root_file(path: &'static str, web_dir: &Path, kind: &'static str) -> Router<AppState> {
    Router::new()
        .route_service(path, ServeFile::new(web_dir.join(&path[1..])))
        .layer(SetResponseHeaderLayer::overriding(
            header::CONTENT_TYPE,
            move |response: &Response| {
                response
                    .status()
                    .is_success()
                    .then(|| HeaderValue::from_static(kind))
            },
        ))
}
