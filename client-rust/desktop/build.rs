//! Read the repository's generated NPC data at build time. Never execute Python.
use std::{env, fs, path::PathBuf};
fn main() {
    desktop_assets();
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

fn desktop_assets() {
    // Bundle the same immutable local UI as the legacy client. Never load
    // executable JS from the user's profile or from the website.
    let root = PathBuf::from("../../desktop_ui").canonicalize().unwrap();
    println!("cargo:rerun-if-changed=../../desktop_ui");
    let mut pending = vec![root.clone()];
    let mut entries = vec![];
    while let Some(dir) = pending.pop() {
        for file in fs::read_dir(dir).unwrap() {
            let file = file.unwrap();
            let path = file.path();
            if file.file_type().unwrap().is_dir() {
                pending.push(path);
                continue;
            }
            let name = path
                .strip_prefix(&root)
                .unwrap()
                .to_str()
                .unwrap()
                .replace('\\', "/");
            if !file.file_type().unwrap().is_file()
                || !matches!(
                    name.rsplit('.').next(),
                    Some("js" | "html" | "css" | "png" | "svg" | "mp3")
                )
            {
                continue;
            }
            entries.push((name, path));
        }
    }
    // The legacy shell embeds two local site routes (account and sweep).
    // Select the current Vite manifest, never the archived hashed generations.
    let web = PathBuf::from("../../web").canonicalize().unwrap();
    let manifest = web.join("react/.vite/manifest.json");
    println!("cargo:rerun-if-changed={}", manifest.display());
    let files: serde_json::Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    let mut include = |path: PathBuf| {
        let rel = path
            .strip_prefix(&web)
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        println!("cargo:rerun-if-changed={}", path.display());
        entries.push((format!("web/{rel}"), path));
    };
    include(web.join("index.html"));
    for part in files.as_object().unwrap().values() {
        for field in ["file", "css", "assets"] {
            let node = &part[field];
            for item in node
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(std::slice::from_ref(node))
            {
                if let Some(rel) = item.as_str() {
                    include(web.join("react").join(rel).canonicalize().unwrap());
                }
            }
        }
    }
    for sub in ["css", "js/lib", "img"] {
        for file in fs::read_dir(web.join(sub)).unwrap() {
            let p = file.unwrap().path();
            if p.is_file()
                && matches!(
                    p.extension().and_then(|e| e.to_str()),
                    Some("js" | "css" | "svg" | "png")
                )
            {
                include(p)
            }
        }
    }
    entries.push((
        "web/css/client.css".to_owned(),
        PathBuf::from("../../frontend/src/client/client.css")
            .canonicalize()
            .unwrap(),
    ));
    println!("cargo:rerun-if-changed=../../frontend/src/client/client.css");
    entries.sort();
    entries.dedup();
    let mut table = String::from("&[\n");
    for (name, path) in entries {
        table += &format!("({name:?},include_bytes!({path:?}) as &[u8]),\n");
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("assets.rs"), table + "]").unwrap();
    let meta = std::process::Command::new(env::var_os("CARGO").unwrap())
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--format-version=1",
            "--filter-platform",
            &env::var("TARGET").unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        meta.status.success(),
        "{}",
        String::from_utf8_lossy(&meta.stderr)
    );
    let packages: serde_json::Value = serde_json::from_slice(&meta.stdout).unwrap();
    let sys = packages["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "webview2-com-sys")
        .unwrap();
    let path = PathBuf::from(sys["manifest_path"].as_str().unwrap())
        .with_file_name("x64")
        .join("WebView2Loader.dll");
    fs::copy(path, out.join("loader.bin")).unwrap();
}
