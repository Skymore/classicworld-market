#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod bridge;
mod business;
mod combat;
mod evidence;
mod gear;
mod history;
mod identity;
mod inventory;
mod ledger;
mod legacy;
mod live;
mod pets;
mod prices;
mod profile;
mod repair;
mod scanner;
mod sweep;
mod sync;
mod update;
mod wire;
const REPLAY_VERSION: &str = "r26-2026-12-15";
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
mod ui;
fn home() -> Result<std::path::PathBuf> {
    Ok(std::path::PathBuf::from(
        std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA unavailable")?,
    )
    .join("ClassicWorldRustPreview"))
}
fn main() -> Result<()> {
    use std::path::Path;
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let Some(command) = args.first() else {
        return ui::run(false);
    };
    let path = || args.get(1).map(Path::new).ok_or("需要文件路径");
    match command.to_str() {
        Some("--check-loopback") => {
            bridge::check_loopback()?;
            println!("本机转接与双向解码通过    IPv4→IPv4、IPv4→IPv6、IPv6→IPv4、IPv6→IPv6");
        }
        Some("--trial") => ui::run(false)?,
        Some("--trial-test") => {
            ui::run(true)?;
            println!("READY v{}", env!("CARGO_PKG_VERSION"));
        }
        Some("--self-test") => {
            ui::run(true)?;
            println!("ClassicWorld Rust {} UI OK", env!("CARGO_PKG_VERSION"));
        }
        Some("--version") => println!("{}", env!("CARGO_PKG_VERSION")),
        Some("--check-updates") => println!("{}", update::check(&home()?.join("updates"))?),
        Some("--upload") => println!(
            "{}",
            sync::upload(&home()?.join("pending"), path()?, |_| true)?
        ),
        Some("--prices") => {
            let mut s = business::Stats::default();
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
        Some("--capture") => {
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
        Some("--audit-history" | "--repair") => {
            let save = command == "--repair";
            println!("{}", repair::process(path()?, save, |_| true)?);
        }
        Some("--replay" | "--replay-chain") => {
            path()?;
            let mut stats = business::Stats::default();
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
