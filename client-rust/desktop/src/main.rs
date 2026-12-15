#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod business;
mod history;
mod inventory;
mod ledger;
mod live;
mod profile;
mod scanner;
mod sync;
mod update;
mod wire;
const REPLAY_VERSION: &str = "r24-2026-12-15";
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
                live::capture(secs, &home()?.join("pending"), |_| true)?
            );
        }
        Some("--replay") => {
            path()?;
            let mut stats = business::Stats::default();
            for p in &args[1..] {
                replay::run(Path::new(p), &mut stats)?;
            }
            let mut data = serde_json::to_value(&stats)?;
            data["replay_version"] = REPLAY_VERSION.into();
            println!("{}", data);
        }
        _ => return Err("unknown command".into()),
    }
    Ok(())
}
