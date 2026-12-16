//! Read the repository's generated NPC data at build time. Never execute Python.
use std::{env, fs, path::PathBuf};
fn main() {
    desktop_assets();
    println!("cargo:rerun-if-changed=../../grind_mob_exp.py");
    let source = fs::read_to_string("../../grind_mob_exp.py").unwrap();
    let table = source
        .split_once("MOB_EXP = {")
        .unwrap()
        .1
        .split_once('}')
        .unwrap()
        .0;
    let mut values = table
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let (k, v) = s.split_once(':').unwrap();
            (
                k.trim().parse::<u32>().unwrap(),
                v.trim().parse::<u64>().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    values.sort_unstable();
    assert!(values.len() > 100 && values.windows(2).all(|a| a[0].0 != a[1].0));
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("mob_exp.rs"),
        format!("&{values:?}"),
    )
    .unwrap();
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
    let path = "../../grind_map_names.py";
    println!("cargo:rerun-if-changed={path}");
    let source = fs::read_to_string(path).unwrap();
    let mut names = Vec::new();
    for line in source
        .lines()
        .map(str::trim)
        .filter(|s| s.starts_with(|c: char| c.is_ascii_digit()))
    {
        let (id, raw) = line.split_once(": ").unwrap();
        let value = raw.trim_end_matches(',').trim_matches(char::from(39));
        names.push((id.parse::<u32>().unwrap(), value));
    }
    names.sort_unstable();
    assert!(names.len() > 300 && names.windows(2).all(|p| p[0].0 != p[1].0));
    fs::write(out.join("map_names.rs"), format!("&{names:?}")).unwrap();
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
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for (i, (name, mut path)) in entries.into_iter().enumerate() {
        if name.ends_with(".js") {
            let mut text = fs::read_to_string(&path).unwrap();
            if host_copy(&mut text) {
                path = out.join(format!("host-{i}.js"));
                fs::write(&path, text).unwrap();
            }
        }
        table += &format!("({name:?},include_bytes!({path:?}) as &[u8]),\n");
    }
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

// Localize the packaged React strings for the preview without changing the
// website, React handlers, or patching React-owned text nodes at run time.
fn host_copy(text: &mut String) -> bool {
    let mut changed = false;
    // The legacy bundle installs the website dictionary into a private module.
    // Extend its literal only in our packaged copy. Web routes keep their own dictionary.
    const ANCHOR: &str = "扫描采集:`스캔 수집`";
    if text.contains(ANCHOR) {
        let extra: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(include_str!("src/ko-desktop.json")).unwrap();
        let site: serde_json::Value = serde_json::from_str(include_str!(
            "../../server/crates/market-web/src/i18n/ko.json"
        ))
        .unwrap();
        let mut fields = String::new();
        for (key, value) in extra {
            if site.get(&key).is_none() {
                fields.push_str(&format!(
                    "{}:{value},",
                    serde_json::to_string(&key).unwrap()
                ));
            }
        }
        fields.push_str(ANCHOR);
        *text = text.replacen(ANCHOR, &fields, 1);
        changed = true;
    }
    for (old,new) in [
        ("游戏报文格式可能已变化，部分数字暂不可信；已自动开始录制，请把客户端更新到最新版。","经验或击杀报文可能缺失，请检查采集连接和版本。"),
        ("The game messages may have changed; some numbers are unreliable. Recording started; update the collector.","Experience or kill events may be missing. Check your connection and version."),
        ("allow-admin-powershell-15-minutes","allow-readonly-diagnostics-15-minutes"),
        ("允许一根蕉运维执行管理员 PowerShell 命令，持续 15 分钟","允许运维查看只读诊断信息，持续 15 分钟"),
        ("Let One Banana support run administrator PowerShell commands for 15 minutes","Allow read-only diagnostics for 15 minutes"),
        ("바나나 하나 운영자가 15분 동안 관리자 PowerShell 명령을 실행하도록 허용","15분 동안 읽기 전용 진단 허용"),
        ("可读取和修改电脑上的文件与设置。授权后停止扫描，命令与结果记录保留 7 天；终止会话不会撤销已完成的修改。","仅提供版本、运行状态和采集计数。按 F9 随时终止。"),
        ("Support can read and change files and settings on this PC. Scanning stops; commands and results are kept for 7 days. Ending the session does not undo finished changes.","Shares version, health and capture counts only. Press F9 to end."),
        ("PC의 파일과 설정을 읽고 바꿀 수 있습니다. 허용하면 스캔이 멈추고, 명령과 결과 기록은 7일간 보관됩니다. 세션을 끝내도 이미 한 변경은 되돌려지지 않습니다.","버전, 실행 상태와 수집 건수만 공유합니다. F9로 종료합니다."),
        ("管理员远程调试中","只读远程诊断中"),("Administrator remote debugging","Read-only diagnostics"),("관리자 원격 디버깅 중","읽기 전용 진단 중"),
        ("截图将与诊断日志一起提交，保留 7 天。","提交所选截图和采集计数，保留 7 天。"),
        ("The screenshot is sent with the diagnostic logs and kept for 7 days.","Sends the selected image and capture counts. Kept for 7 days."),
        ("스크린샷은 진단 로그와 함께 보내지며 7일간 보관됩니다.","선택한 이미지와 수집 건수는 7일간 보관됩니다."),
        ("自动更新已开启","自动检查更新"),("Automatic updates on","Automatic update checks"),("자동 업데이트 켜짐","자동 업데이트 확인"),
    ] {
        if text.contains(old) {
            *text = text.replace(old, new);
            changed = true;
        }
    }
    changed
}
