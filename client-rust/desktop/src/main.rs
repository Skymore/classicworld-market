#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod alerts;

mod account;
mod account_events;
mod assignment;
mod assist;
mod bindings;
mod bridge;
mod business;
mod buyer;
mod channels;
mod cloud;
mod collector;
mod combat;
mod details;
#[cfg(feature = "internal-tools")]
mod diagnostics;
mod grind_cloud;
mod grind_restart;
#[cfg(not(feature = "internal-tools"))]
mod diagnostics {
    use windows_sys::Win32::Foundation::HWND;
    pub fn active() -> bool {
        false
    }
    pub fn status() -> serde_json::Value {
        serde_json::Value::Null
    }
    pub fn stop(_: HWND) {}
    pub fn tick(_: HWND) -> bool {
        false
    }
}
mod evidence;
mod gear;
mod history;
mod identity;
mod inventory;
mod ledger;
mod legacy;
mod live;
mod memory;
mod overlay_input;
mod party;
mod pets;
mod prices;
mod priority;
mod profile;
mod rebuild;
mod recording;
mod repair;
mod scan_guard;
mod scanner;
mod services;
mod settings;
mod settlement;
mod sweep;
mod sync;
mod timeline;
mod update;
mod wire;
const REPLAY_VERSION: &str = "r33-2026-12-16";
fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
mod replay;
mod route;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
mod desktop;
mod ui;
mod watch;
mod web;
fn home() -> Result<std::path::PathBuf> {
    Ok(std::path::PathBuf::from(
        std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA unavailable")?,
    )
    .join("ClassicWorldRustPreview"))
}
fn main() -> Result<()> {
    use std::path::Path;
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        return scan_guard::supervise();
    }
    let init = settings::init();
    if args.first().is_some_and(|s| s == "--managed-desktop") && init.is_err() {
        ui::settings_warning()
    }
    let command = &args[0];
    if command == "--managed-desktop" {
        return scan_guard::managed();
    }
    let path = || args.get(1).map(Path::new).ok_or("需要文件路径");
    if !matches!(
        command.to_str(),
        Some(
            "--version"
                | "--build-channel"
                | "--self-test"
                | "--scanner-self-test"
                | "--apply-update"
                | "--trial-test"
                | "--trial-failure-test"
                | "--import-settings"
                | "--check-settings"
        )
    ) {
        init?;
    }
    match command.to_str() {
        Some("--check-settings") => {
            settings::Settings::read(path()?)?;
            println!("OneBanana settings OK")
        }
        Some("--import-settings") => {
            settings::current().import(path()?)?.save()?;
            println!("OneBanana settings saved")
        }
        Some("--settings") => println!("{}", settings::current().text()?),
        Some("--build-channel") => println!(
            "{}",
            if cfg!(feature = "internal-tools") {
                "internal"
            } else {
                "public"
            }
        ),
        Some("--check-accelerator") if cfg!(feature = "internal-tools") => {
            println!("{}", live::accelerator_status()?)
        }
        Some("--check-loopback") if cfg!(feature = "internal-tools") => {
            let rounds = args
                .get(1)
                .map_or(Ok(1), |v| v.to_string_lossy().parse::<u32>())?;
            if !(1..=100).contains(&rounds) {
                return Err("回环测试轮数须在 1 到 100 之间".into());
            }
            for i in 1..=rounds {
                bridge::check_loopback()?;
                if rounds > 1 {
                    println!("loopback {i}/{rounds} OK");
                }
            }
            println!("本机转接与双向解码通过（单栈和双栈、直连、HTTP CONNECT、SOCKS4、SOCKS5 和两级代理共 64 组，另含双栈并发、备用入口与停止后转发）    IPv4→IPv4、IPv4→IPv6、IPv6→IPv4、IPv6→IPv6");
        }
        Some("--trial") => ui::run(false)?,
        Some("--trial-failure-test") => {
            ui::run(true)?;
            println!("READY v{}", env!("CARGO_PKG_VERSION"));
            std::thread::sleep(std::time::Duration::from_millis(2600));
            std::process::exit(17);
        }
        Some("--trial-test") => {
            ui::run(true)?;
            println!("READY v{}", env!("CARGO_PKG_VERSION"));
        }
        Some("--apply-update") => update::migrate(path()?)?,
        Some("--scanner-self-test") => {
            scanner::self_test()?;
            println!("Scanner self-test passed");
        }
        Some("--self-test") => {
            bridge::check_codec()?;
            println!("Codec self-test passed");
            ui::run(true)?;
            println!("OneBanana {} UI OK", env!("CARGO_PKG_VERSION"));
        }
        Some("--version") => println!("{}", env!("CARGO_PKG_VERSION")),
        Some("--check-updates") => println!("{}", update::check(&home()?.join("updates"))?),
        Some("--upload") => println!(
            "{}",
            sync::upload(&home()?.join("pending"), path()?, |_| true)?
        ),
        Some("--prices") => {
            let mut s = business::Stats::totals();
            for file in args
                .get(2..)
                .filter(|a| !a.is_empty())
                .ok_or("需指定录像")?
            {
                replay::run(Path::new(file), &mut s)?;
            }
            println!("{}", prices::Book::refresh(&s, path()?)?);
        }
        Some("--upload-extra") => println!(
            "{}",
            sync::upload(&home()?.join("statistics"), path()?, |_| true)?
        ),
        Some("--scan") => println!("{}", scanner::png(path()?)?),
        Some("--capture") if cfg!(feature = "internal-tools") => {
            let secs = args
                .get(1)
                .and_then(|x| x.to_str())
                .unwrap_or("60")
                .parse::<u64>()?
                .clamp(1, 86400);
            println!(
                "{}",
                live::capture(secs, &home()?.join("pending"), |_| true, None, None)?
            );
        }
        Some("--import-market-history") => println!(
            "{}",
            business::market::migrate(path()?, &home()?.join("market-history"), |_| true)?
        ),
        Some("--audit-history" | "--repair") => {
            let save = command == "--repair";
            println!("{}", repair::process(path()?, save, |_| true)?);
        }
        Some("--replay" | "--replay-chain") => {
            path()?;
            let mut stats = business::Stats::totals();
            if command == "--replay-chain" {
                replay::run_files(
                    &args[1..]
                        .iter()
                        .map(std::path::PathBuf::from)
                        .collect::<Vec<_>>(),
                    &mut stats,
                    &mut |_| true,
                    None,
                )?
            } else {
                for p in &args[1..] {
                    replay::run(Path::new(p), &mut stats)?;
                }
            }
            // CLI totals are a compact interchange format. The desktop and
            let mut data = serde_json::to_value(&stats)?;
            let prices = prices::Book::load();
            data["value"] = prices.summary(&stats).into();
            let records = evidence::uploads(&stats, &prices);
            data["eligible_runs"] = records.len().into();
            data["bad_runs"] = records
                .iter()
                .filter(|r| r.clean(now()).is_err())
                .count()
                .into();
            data["replay_version"] = REPLAY_VERSION.into();
            println!("{}", data);
        }
        _ => return Err("unknown command".into()),
    }
    Ok(())
}
