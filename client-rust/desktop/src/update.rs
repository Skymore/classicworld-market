//! Preview and stable packages cannot replace each other. Only a future
//! rust_windows_x64 entry in the official manifest can stage a new native app.
use crate::{sync::request, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Cursor, Read},
    path::{Path, PathBuf},
};
const LIMIT: usize = 80 * 1024 * 1024;
fn version(v: &str) -> Option<[u32; 3]> {
    let parts = v
        .strip_prefix('v')?
        .split('.')
        .map(|s| {
            if s.is_empty() || s.len() > 6 || !s.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            s.parse().ok()
        })
        .collect::<Option<Vec<_>>>()?;
    parts.try_into().ok()
}
fn digest(buf: &[u8]) -> String {
    hex::encode(Sha256::digest(buf))
}
fn verify(data: &[u8], asset: &Value) -> Result<()> {
    if data.is_empty()
        || data.len() > LIMIT
        || asset["size"].as_u64() != Some(data.len() as u64)
        || asset["sha256"] != digest(data)
    {
        return Err("版本包校验失败".into());
    }
    Ok(())
}
// Only remove files just created by this extraction. Leave unrelated files alone.
#[derive(Default)]
struct Pending {
    path: PathBuf,
    files: Vec<PathBuf>,
    done: bool,
}
impl Drop for Pending {
    fn drop(&mut self) {
        if !self.done {
            for file in &self.files {
                let _ = fs::remove_file(file);
            }
            let _ = fs::remove_dir(&self.path);
        }
    }
}
fn extract(data: &[u8], tag: &str, dir: &Path) -> Result<PathBuf> {
    let mut z = zip::ZipArchive::new(Cursor::new(data))?;
    if z.len() > 32 {
        return Err("文件数超限".into());
    }
    let expected = format!("ClassicWorldRust-{tag}/");
    let mut names = std::collections::HashSet::new();
    let mut total = 0;
    fs::create_dir_all(dir)?;
    let stage = dir.join(format!("{tag}-{}.part", std::process::id()));
    fs::create_dir(&stage)?;
    let mut pending = Pending {
        path: stage.clone(),
        files: vec![],
        done: false,
    };
    for i in 0..z.len() {
        let mut file = z.by_index(i)?;
        let name = file
            .name()
            .strip_prefix(&expected)
            .ok_or("版本包目录错误")?
            .to_string();
        if !matches!(
            name.as_str(),
            "ClassicWorldRust.exe"
                | "ClassicWorldProbe.exe"
                | "README.md"
                | "COPYING.Rust"
                | "COPYING.MapleLib"
                | "COPYING.msnet"
                | "THIRD_PARTY_NOTICES.md"
                | "version.txt"
        ) || !names.insert(name.clone())
            || file.unix_mode().is_some_and(|x| x & 0o170000 == 0o120000)
        {
            return Err("版本包文件无效".into());
        }
        let path = stage.join(name);
        let mut out = File::create_new(&path)?;
        pending.files.push(path);
        let n = std::io::copy(
            &mut (&mut file).take(300 * 1024 * 1024 - total + 1),
            &mut out,
        )?;
        total += n;
        if total > 300 * 1024 * 1024 || n != file.size() {
            return Err("解压长度无效".into());
        }
        out.sync_all()?;
    }
    if fs::read_to_string(stage.join("version.txt"))?.trim() != tag {
        return Err("版本标识不一致".into());
    }
    let mut header = [0; 2];
    File::open(stage.join("ClassicWorldRust.exe"))?.read_exact(&mut header)?;
    if header != *b"MZ" {
        return Err("可执行文件无效".into());
    }
    let dest = dir.join(tag);
    if dest.exists() {
        return Err("该测试版本已存在".into());
    }
    fs::rename(stage, &dest)?;
    pending.done = true;
    Ok(dest)
}
fn stage(
    dir: &Path,
    info: &Value,
    get: impl FnOnce(&str) -> Result<Vec<u8>>,
) -> Result<Option<PathBuf>> {
    if info["schema"] != 1 || info["channel"] != "stable" {
        return Err("无效的更新清单".into());
    }
    let Some(asset) = info.get("rust_windows_x64") else {
        return Ok(None);
    };
    let tag = info["version"].as_str().ok_or("无版本号")?;
    if version(tag).ok_or("错误的版本号")?
        <= version(concat!("v", env!("CARGO_PKG_VERSION"))).unwrap()
    {
        return Ok(None);
    }
    let path = format!("/collector/{tag}/ClassicWorldRust-windows-x64-{tag}.zip");
    if asset["url"] != format!("https://download.ruit.me{path}")
        || !asset["size"]
            .as_u64()
            .is_some_and(|x| x > 0 && x <= LIMIT as u64)
    {
        return Err("更新来源或大小无效".into());
    }
    if dir.join(tag).exists() {
        return Err("已有同名版本目录，已跳过下载".into());
    }
    let data = get(&path)?;
    verify(&data, asset)?;
    extract(&data, tag, dir).map(Some)
}
pub fn check(dir: &Path) -> Result<String> {
    let info: Value = serde_json::from_slice(&request(
        "mxd.ruit.me",
        "/web/releases/stable.json",
        None,
        &[],
        1024 * 1024,
    )?)?;
    if let Some(dest) = stage(dir, &info, |p| {
        request("download.ruit.me", p, None, &[], LIMIT)
    })? {
        return Ok(format!("新版本已验证，保留当前版。目录 {}", dest.display()));
    }
    Ok(format!(
        "官网正式版 {}，没有更高的兼容 Rust 版本",
        info["version"].as_str().unwrap_or("未知")
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;
    #[test]
    fn reject_cross_channel_and_corruption() -> Result<()> {
        let mut info = json!({"schema":1,"channel":"stable","version":"v0.8.35","windows_x64":{}});
        assert!(stage(Path::new("."), &info, |_| panic!())?.is_none());
        info["rust_windows_x64"] = json!({"url":"https://invalid.test/","size":2});
        assert!(stage(Path::new("."), &info, |_| panic!()).is_err());
        assert!(verify(b"MZ", &json!({"size":2,"sha256":"0".repeat(64)})).is_err());
        Ok(())
    }
    #[test]
    fn isolated_staging() -> Result<()> {
        let mut z = zip::ZipWriter::new(Cursor::new(vec![]));
        for (name, b) in [
            ("ClassicWorldRust.exe", "MZtest"),
            ("version.txt", "v0.8.35"),
        ] {
            z.start_file(
                format!("ClassicWorldRust-v0.8.35/{name}"),
                zip::write::FileOptions::default(),
            )?;
            z.write_all(b.as_bytes())?;
        }
        let data = z.finish()?.into_inner();
        let root =
            std::env::temp_dir().join(format!("cw-stage-{}-{}", std::process::id(), crate::now()));
        fs::create_dir(&root)?;
        let info = json!({"schema":1,"channel":"stable","version":"v0.8.35","rust_windows_x64":{"url":"https://download.ruit.me/collector/v0.8.35/ClassicWorldRust-windows-x64-v0.8.35.zip","size":data.len(),"sha256":digest(&data)}});
        let mut unsafe_package = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in ["version.txt", "../outside"] {
            unsafe_package.start_file(
                format!("ClassicWorldRust-v0.8.35/{name}"),
                zip::write::FileOptions::default(),
            )?;
            unsafe_package.write_all(b"v0.8.35")?;
        }
        assert!(extract(&unsafe_package.finish()?.into_inner(), "v0.8.35", &root).is_err());
        assert_eq!(fs::read_dir(&root)?.count(), 0);
        let path = stage(&root, &info, |_| Ok(data))?.unwrap();
        assert!(stage(&root, &info, |_| panic!()).is_err());
        assert_eq!(fs::read(path.join("ClassicWorldRust.exe"))?, b"MZtest");
        for file in ["ClassicWorldRust.exe", "version.txt"] {
            fs::remove_file(path.join(file))?
        }
        fs::remove_dir(path)?;
        fs::remove_dir(root)?;
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn verify_local_package() -> Result<()> {
    let Some(source) = std::env::var_os("CW_TEST_PREVIEW_ZIP") else {
        return Ok(());
    };
    let root =
        std::env::temp_dir().join(format!("cw-verify-{}-{}", std::process::id(), crate::now()));
    let zip = std::fs::read(source)?;
    let out = extract(&zip, concat!("v", env!("CARGO_PKG_VERSION")), &root)?;
    let files = fs::read_dir(&out)?.collect::<std::io::Result<Vec<_>>>()?;
    assert_eq!(files.len(), 8);
    for f in files {
        assert!(f.metadata()?.len() > 0);
        fs::remove_file(f.path())?;
    }
    fs::remove_dir(out)?;
    fs::remove_dir(root)?;
    Ok(())
}
