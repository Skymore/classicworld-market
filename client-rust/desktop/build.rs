//! Read the repository's generated NPC data at build time. Never execute Python.
use std::{env, fs, path::PathBuf};
fn main() {
    println!("cargo:rerun-if-changed=../../grind_potions.py");
    println!("cargo:rerun-if-changed=../../grind_skills.py");
    let mut potions = Vec::new();
    let mut skills = Vec::new();
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for line in fs::read_to_string("../../grind_potions.py")
        .unwrap()
        .lines()
    {
        let Some((id, values)) = line.trim().split_once(": (") else {
            continue;
        };
        let n = id.parse::<u32>().unwrap();
        let a: [u32; 4] = values
            .split_once(')')
            .unwrap()
            .0
            .split(',')
            .map(|v| v.trim().parse().unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        potions.push((
            n,
            a,
            line.split_once('#')
                .map(|v| v.1.trim().to_owned())
                .unwrap_or_default(),
        ));
    }
    for line in fs::read_to_string("../../grind_skills.py").unwrap().lines() {
        let Some((id, values)) = line.trim().split_once(": (\"") else {
            continue;
        };
        skills.push((
            id.parse::<i32>().unwrap(),
            values.split('"').next().unwrap().to_owned(),
            values.contains("\"Final Attack"),
        ));
    }
    assert!(skills.len() > 100 && !potions.is_empty());
    fs::write(out.join("potions.rs"), format!("&{potions:?}")).unwrap();
    fs::write(out.join("skills.rs"), format!("&{skills:?}")).unwrap();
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
