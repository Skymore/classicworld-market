//! One-time handoff from the packaged ClassicWorldCollector updater.
//! Treat plan.json as untrusted. Never run its argv, touch its home/handoff,
//! move an installation tree, or terminate processes.
use super::{digest, Candidate, Result, Value, LIMIT};
use std::{
    fs::{self, File},
    io::Write,
    os::windows::fs::MetadataExt,
    path::Path,
    time::{Duration, Instant},
};

const OLD: &str = "ClassicWorldCollector.exe";
const BACKUP: &str = "ClassicWorldCollector-before-OneBanana.exe";
const V: &str = concat!("v", env!("CARGO_PKG_VERSION"));

fn regular(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path)?.file_attributes() & 0x400 != 0 {
        return Err("拒绝重定向路径".into());
    }
    Ok(())
}
fn read(path: &Path, max: u64) -> Result<Vec<u8>> {
    regular(path)?;
    let meta = fs::metadata(path)?;
    if !meta.is_file() || meta.len() > max {
        return Err("升级文件无效".into());
    }
    Ok(fs::read(path)?)
}
fn original(install: &Path) -> Result<String> {
    let meta: Value =
        serde_json::from_slice(&read(&install.join("install-manifest.json"), 4 << 20)?)?;
    let hash = digest(&read(&install.join(OLD), LIMIT as u64)?);
    let key = format!(
        "v{} {}",
        meta["version"].as_str().ok_or("缺少旧版本号")?,
        hash
    );
    if !include_str!("classic-hashes.txt").lines().any(|s| s == key) {
        return Err("旧程序与公开版本不匹配，请单独解压 OneBanana".into());
    }
    Ok(hash)
}
// Existing files are only reusable if byte-identical after an interrupted attempt.
fn preserve(path: &Path, data: &[u8]) -> Result<()> {
    match File::create_new(path) {
        Ok(mut f) => {
            f.write_all(data)?;
            f.sync_all()?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if read(path, LIMIT as u64)? != data {
                return Err("已有文件不同，保留原文件".into());
            }
        }
        Err(e) => return Err(e.into()),
    }
    Ok(())
}
fn replace(install: &Path, old_hash: &str, bytes: &[u8]) -> Result<()> {
    let target = install.join(OLD);
    let stage = install.join(format!(".OneBanana-{}-{}.pending", V, std::process::id()));
    preserve(&stage, bytes)?;
    let until = Instant::now() + Duration::from_secs(150);
    loop {
        if digest(&read(&target, LIMIT as u64)?) != old_hash || read(&stage, LIMIT as u64)? != bytes
        {
            return Err("升级期间程序已更改".into());
        }
        match fs::rename(&stage, &target) {
            Ok(()) => return Ok(()),
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(750))
            }
            Err(e) => return Err(e.into()),
        }
    }
}
pub fn migrate(path: &Path) -> Result<()> {
    run(path, &std::env::current_exe()?, false)
}
fn run(path: &Path, exe: &Path, testing: bool) -> Result<()> {
    let path = path.canonicalize()?;
    let plan: Value = serde_json::from_slice(&read(&path, 2 << 20)?)?;
    let root = path.parent().ok_or("缺少更新目录")?;
    let bundle = root.join("unpacked").join("ClassicWorldCollector");
    regular(&root.join("unpacked"))?;
    regular(&bundle)?;
    let install = Path::new(plan["install"].as_str().ok_or("缺少安装目录")?);
    if !install.is_absolute() || install.to_string_lossy().starts_with(r"\\") {
        return Err("需要本机安装目录".into());
    }
    regular(install)?;
    let install = install.canonicalize()?;
    if path.file_name() != Some("plan.json".as_ref())
        || plan["version"] != V
        || exe.canonicalize()? != bundle.join(OLD)
        || Path::new(plan["bundle"].as_str().ok_or("缺少更新包")?).canonicalize()? != bundle
        || install.starts_with(root)
        || bundle.starts_with(&install)
    {
        return Err("升级目录或版本不符".into());
    }
    let old_hash = original(&install)?;
    let bytes = read(exe, LIMIT as u64)?;
    let hash = digest(&bytes);
    if plan["hashes"][OLD] != hash {
        return Err("安装包已更改".into());
    }
    let dir = install.join(format!("OneBanana-{V}"));
    if !dir.try_exists()? {
        fs::create_dir(&dir)?;
    }
    regular(&dir)?;
    for name in [
        "README.md",
        "COPYING.Rust",
        "COPYING.MapleLib",
        "COPYING.msnet",
        "THIRD_PARTY_NOTICES.md",
    ] {
        let data = read(&bundle.join(name), 8 << 20)?;
        if plan["hashes"][name] != digest(&data) {
            return Err("说明或许可已更改".into());
        }
        preserve(&dir.join(name), &data)?;
    }
    preserve(&dir.join("OneBanana.exe"), &bytes)?;
    preserve(&dir.join("version.txt"), V.as_bytes())?;
    let c = Candidate {
        path: dir,
        hash,
        archive: String::new(),
        version: V.to_string(),
    };
    let old = read(&install.join(OLD), LIMIT as u64)?;
    if digest(&old) != old_hash {
        return Err("旧版文件已变更".into());
    }
    preserve(&install.join(BACKUP), &old)?;
    replace(&install, &old_hash, &bytes)?;
    let result = c.handoff(testing, || {}, || true).and_then(|child| {
        if let Some(mut child) = child {
            if !child.wait()?.success() {
                return Err("OneBanana 异常退出".into());
            }
        }
        Ok(())
    });
    if result.is_err() {
        replace(&install, &c.hash, &old)?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn immutable_backup_and_rollback() -> Result<()> {
        let d = std::env::temp_dir().join(format!(
            "cw-upgrade-{}-{}",
            std::process::id(),
            crate::now()
        ));
        fs::create_dir(&d)?;
        preserve(&d.join(OLD), b"old")?;
        preserve(&d.join(BACKUP), b"old")?;
        assert!(preserve(&d.join(BACKUP), b"new").is_err());
        replace(&d, &digest(b"old"), b"new")?;
        replace(&d, &digest(b"new"), b"old")?;
        assert_eq!(fs::read(d.join(OLD))?, b"old");
        assert_eq!(fs::read(d.join(BACKUP))?, b"old");
        fs::remove_file(d.join(BACKUP))?;
        fs::remove_file(d.join(OLD))?;
        fs::remove_dir(d)?;
        Ok(())
    }
    #[test]
    fn staged_classic_upgrade() -> Result<()> {
        let Some(p) = std::env::var_os("CW_CLASSIC_PLAN") else {
            return Ok(());
        };
        let path = Path::new(&p);
        let program = path
            .parent()
            .unwrap()
            .join("unpacked/ClassicWorldCollector")
            .join(OLD);
        run(path, &program, true)
    }
}
