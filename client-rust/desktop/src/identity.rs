//! Anonymous collector identity. Existing member.json files are read-only.
//! New identities are encrypted for the current Windows user before any write.
use crate::{sync, Result};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
const SITE: &str = "https://mxd.ruit.me";
fn crypt(bytes: &[u8], protect: bool) -> Result<Vec<u8>> {
    protect_bytes(bytes, protect, &[])
}
pub(crate) fn protect_bytes(bytes: &[u8], protect: bool, salt: &[u8]) -> Result<Vec<u8>> {
    crypt_bounded(bytes, protect, salt, 4096)
}

pub(crate) const SNAPSHOT_LIMIT: usize = 2 * 1024 * 1024;
/// Only for local state snapshots with purpose-specific entropy. This does
/// not widen the credential, account or installed-version limits.
pub(crate) fn protect_snapshot(bytes: &[u8], protect: bool, salt: &[u8]) -> Result<Vec<u8>> {
    if salt.is_empty() {
        return Err("需要恢复用途标识".into());
    }
    let out = crypt_bounded(bytes, protect, salt, SNAPSHOT_LIMIT)?;
    if out.len() > SNAPSHOT_LIMIT {
        return Err("恢复信息超限".into());
    }
    Ok(out)
}

fn crypt_bounded(bytes: &[u8], protect: bool, salt: &[u8], limit: usize) -> Result<Vec<u8>> {
    let extra = CRYPT_INTEGER_BLOB {
        cbData: salt.len() as u32,
        pbData: salt.as_ptr().cast_mut(),
    };
    let entropy = if salt.is_empty() { null() } else { &extra };
    if bytes.is_empty() || bytes.len() > limit {
        return Err("身份数据长度无效".into());
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // SAFETY: input stays alive through synchronous DPAPI. The output is
    // Windows-allocated and copied before its matching LocalFree.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                null(),
                entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 || output.pbData.is_null() {
            return Err("Windows 无法保护或打开该身份".into());
        }
        let data = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(data)
    }
}
fn valid(t: &str) -> bool {
    (30..=512).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_graphic())
}
pub fn load(path: &Path) -> Result<String> {
    let c = sync::read(path)?;
    if c["endpoint"] != SITE {
        return Err("仅允许官网身份文件".into());
    }
    let t = match (c["token"].as_str(), c["dpapi"].as_str()) {
        (Some(t), None) => t.to_owned(),
        (None, Some(blob)) if blob.len() <= 8192 => {
            String::from_utf8(crypt(&hex::decode(blob)?, false)?)?
        }
        _ => return Err("身份文件无效".into()),
    };
    if !valid(&t) {
        return Err("身份格式无效".into());
    }
    Ok(t)
}
pub fn register() -> Result<String> {
    let dir = crate::home()?;
    create(&dir, || {
        Ok(serde_json::from_slice(&sync::request(
            "mxd.ruit.me",
            "/api/v1/register",
            None,
            b"{}",
            16384,
        )?)?)
    })?;
    Ok(format!(
        "本机采集身份已就绪。上传或查询价格时请选择 {}",
        dir.join("member.json").display()
    ))
}
// A one-time upgrade never overwrites a new anonymous identity. Re-encrypt
// the previous collector token before making it available to the Rust client.
pub(crate) fn inherit(home: &Path, old: &Path) -> Result<bool> {
    let source = old.join("member.json");
    if home.join("member.json").try_exists()? || !source.try_exists()? {
        return Ok(false);
    }
    let mut config = sync::read(&source)?;
    let token = load(&source)?;
    config["token"] = token.clone().into();
    create(home, || Ok(config))?;
    Ok(load(&home.join("member.json"))? == token)
}
fn create(dir: &Path, register: impl FnOnce() -> Result<Value>) -> Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join("member.json");
    if path.try_exists()? {
        load(&path)?;
        return Ok(());
    }
    let temp = dir.join("member.part");
    let mut f = fs::File::create_new(&temp)?;
    let result = (|| -> Result<()> {
        if path.try_exists()? {
            load(&path)?;
            return Ok(());
        }
        let c = register()?;
        let token = c["token"]
            .as_str()
            .filter(|t| valid(t))
            .ok_or("注册响应无效")?;
        let id = c["member_id"]
            .as_str()
            .filter(|v| v.len() == 24 && v.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("编号无效")?;
        if c["endpoint"] != SITE {
            return Err("非官网身份".into());
        }
        let blob = crypt(token.as_bytes(), true)?;
        f.write_all(&serde_json::to_vec(
            &json!({"endpoint":SITE,"member_id":id,"dpapi":hex::encode(blob)}),
        )?)?;
        f.sync_all()?;
        // The destination must not already exist, including during a race.
        fs::hard_link(&temp, &path)?;
        Ok(())
    })();
    drop(f);
    let _ = fs::remove_file(temp);
    result
}
#[test]
fn dpapi_exclusive_and_legacy() -> Result<()> {
    let dir =
        std::env::temp_dir().join(format!("cw-login-{}-{}", std::process::id(), crate::now()));
    let path = dir.join("member.json");
    let fake = "x".repeat(43);
    let mut c = json!({"endpoint":SITE,"member_id":"f".repeat(24),"token":fake});
    create(&dir, || Ok(c.clone()))?;
    create(&dir, || panic!())?;
    assert!(!fs::read_to_string(&path)?.contains(&fake));
    assert_eq!(load(&path)?, fake);
    fs::write(&path, serde_json::to_vec(&c)?)?;
    assert_eq!(load(&path)?, fake);
    c["endpoint"] = "https://invalid.test".into();
    fs::write(&path, serde_json::to_vec(&c)?)?;
    assert!(load(&path).is_err());
    assert!(create(&dir, || panic!()).is_err());
    fs::remove_file(path)?;
    fs::remove_dir(dir)?;
    Ok(())
}
