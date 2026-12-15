//! Read the repository's generated NPC data at build time. Never execute Python.
use std::{env, fs, path::PathBuf};
fn main() {
    println!("cargo:rerun-if-changed=../../grind_data.py");
    let source = fs::read_to_string("../../grind_data.py").unwrap();
    let jobs = source
        .split_once("JOBS = {")
        .unwrap()
        .1
        .split_once('}')
        .unwrap()
        .0;
    let mut entries = Vec::new();
    for entry in jobs.split("),").map(str::trim).filter(|s| !s.is_empty()) {
        let (n, name) = entry.split_once(": ('").unwrap();
        entries.push((
            n.trim().parse::<u16>().unwrap(),
            name.split_once('\'').unwrap().0,
        ))
    }
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("jobs.rs"),
        format!("&{entries:?}"),
    )
    .unwrap();
    let path = "../../grind_npc_prices.py";
    println!("cargo:rerun-if-changed={path}");
    let file = fs::read_to_string(path).unwrap();
    let rows = file
        .split_once("NPC_SELL = {")
        .unwrap()
        .1
        .split_once('}')
        .unwrap()
        .0;
    let mut entries = vec![];
    for row in rows.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (a, b) = row.split_once(':').unwrap();
        entries.push((a.parse::<u32>().unwrap(), b.trim().parse::<u64>().unwrap()));
    }
    entries.sort_unstable();
    assert!(entries.len() > 1000 && entries.windows(2).all(|p| p[0].0 != p[1].0));
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("npc.rs"),
        format!("&{entries:?}"),
    )
    .unwrap();
}
