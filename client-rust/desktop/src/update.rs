//! Only the rust_windows_x64 field can update a running OneBanana installation.
mod classic;
use crate::{sync::request, Result};
pub use classic::migrate;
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
    // Only accept one layout per archive. Normalize the previous package
    // names on extraction; never trust a local executable based on its name.
    let legacy = z
        .by_name(&format!("ClassicWorldRust-{tag}/ClassicWorldRust.exe"))
        .is_ok();
    let expected = format!(
        "{}-{tag}/",
        if legacy {
            "ClassicWorldRust"
        } else {
            "OneBanana"
        }
    );
    let mut names = std::collections::HashSet::new();
    let mut total = 0;
    fs::create_dir_all(dir)?;
    let stage = dir.join(format!("{tag}-{}.part", crate::account::random()?));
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
        let name = match (legacy, name.as_str()) {
            (true, "ClassicWorldRust.exe") => "OneBanana.exe".to_owned(),
            (true, "ClassicWorldProbe.exe") => "OneBananaProbe.exe".to_owned(),
            (true, "OneBanana.exe" | "OneBananaProbe.exe") => return Err("混合版本包".into()),
            _ => name,
        };
        if !matches!(
            name.as_str(),
            "OneBanana.exe"
                | "OneBananaProbe.exe"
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
    File::open(stage.join("OneBanana.exe"))?.read_exact(&mut header)?;
    if header != *b"MZ" {
        return Err("可执行文件无效".into());
    }
    let dest = dir.join(tag);
    if dest.exists() {
        return Err("该版本已存在".into());
    }
    fs::rename(stage, &dest)?;
    pending.done = true;
    Ok(dest)
}
pub(crate) struct Candidate {
    path: PathBuf,
    hash: String,
    archive: String,
    version: String,
}
fn stage(
    dir: &Path,
    info: &Value,
    get: impl FnOnce(&str) -> Result<Vec<u8>>,
) -> Result<Option<Candidate>> {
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
    let brand = if asset["url"]
        == format!(
            "https://download.ruit.me/collector/{tag}/ClassicWorldRust-windows-x64-{tag}.zip"
        ) {
        "ClassicWorldRust"
    } else {
        "OneBanana"
    };
    let path = format!("/collector/{tag}/{brand}-windows-x64-{tag}.zip");
    if asset["url"] != format!("https://download.ruit.me{path}")
        || !asset["size"]
            .as_u64()
            .is_some_and(|x| x > 0 && x <= LIMIT as u64)
    {
        return Err("更新来源或大小无效".into());
    }
    let archive = asset["sha256"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .ok_or("更新摘要无效")?;
    if dir.join(format!("blocked-{archive}")).try_exists()? {
        return Err("已跳过异常版本，等待新包".into());
    }
    let data = get(&path)?;
    verify(&data, asset)?;
    // Take the executable digest from the checked archive, never the local
    // version marker. A stale or altered local copy can't authorize a launch.
    let mut zip = zip::ZipArchive::new(Cursor::new(&data))?;
    let mut exe = vec![];
    zip.by_name(&format!("{brand}-{tag}/{brand}.exe"))?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut exe)?;
    if exe.len() > LIMIT || !exe.starts_with(b"MZ") {
        return Err("新版程序无效".into());
    }
    let path = if dir.join(tag).exists() {
        dir.join(tag)
    } else {
        extract(&data, tag, dir)?
    };
    let candidate = Candidate {
        path,
        hash: digest(&exe),
        archive: archive.to_owned(),
        version: tag.to_string(),
    };
    if dir
        .join(format!("failed-{}", candidate.hash))
        .try_exists()?
    {
        return Err("此包曾异常退出，已保留当前版本，等待新包".into());
    }
    candidate.lock()?;
    Ok(Some(candidate))
}
impl Candidate {
    fn lock(&self) -> Result<File> {
        use std::os::windows::fs::MetadataExt;
        use std::os::windows::fs::OpenOptionsExt;
        let path = self.path.join("OneBanana.exe");
        if fs::symlink_metadata(&self.path)?.file_attributes() & 0x400 != 0
            || fs::symlink_metadata(&path)?.file_attributes() & 0x400 != 0
        {
            return Err("拒绝重定向目录".into());
        }
        let mut file = File::options().read(true).share_mode(1).open(path)?;
        if file.metadata()?.len() > LIMIT as u64 {
            return Err("程序过大".into());
        }
        let mut bytes = vec![];
        file.read_to_end(&mut bytes)?;
        if digest(&bytes) != self.hash {
            return Err("磁盘程序与官网包不一致".into());
        }
        Ok(file)
    }
    fn handoff(
        &self,
        testing: bool,
        started: impl FnOnce(),
        mut proceed: impl FnMut() -> bool,
    ) -> Result<Option<std::process::Child>> {
        use std::{
            io::BufRead,
            process::{Command, Stdio},
            sync::mpsc,
            thread,
            time::Duration,
        };
        let _guard = self.lock()?;
        let mut child = Command::new(self.path.join("OneBanana.exe"))
            .arg(if testing { "--trial-test" } else { "--trial" })
            .current_dir(&self.path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        started();
        let out = child.stdout.take().ok_or("没有启动管道")?;
        let (tx, rx) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut line = String::new();
            if std::io::BufReader::new(out.take(128))
                .read_line(&mut line)
                .is_ok()
            {
                let _ = tx.send(line);
            }
        });
        let mut check = || -> Result<()> {
            let ready = rx.recv_timeout(Duration::from_secs(10))?;
            if ready.trim() != format!("READY {}", self.version) {
                return Err("新版启动标识不符".into());
            }
            if testing {
                for _ in 0..40 {
                    if let Some(rc) = child.try_wait()? {
                        return if rc.success() {
                            Ok(())
                        } else {
                            Err("窗口测试失败".into())
                        };
                    }
                    thread::sleep(Duration::from_millis(50))
                }
                return Err("测试超时".into());
            }
            for _ in 0..20 {
                if !proceed() || child.try_wait()?.is_some() {
                    return Err("新版本未能保持运行".into());
                }
                thread::sleep(Duration::from_millis(100));
            }
            Ok(())
        };
        let result = check();
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result?;
        Ok((!testing).then_some(child))
    }
}
fn fetch(dir: &Path, staged: Option<[u32; 3]>) -> Result<(String, Option<Candidate>)> {
    let info: Value = serde_json::from_slice(&request(
        "mxd.ruit.me",
        "/web/releases/stable.json",
        None,
        &[],
        1024 * 1024,
    )?)?;
    // The old checker keeps a usable package available while checking for
    // newer pushes. Compare versions before spending bandwidth on the zip.
    if let (Some(current), Some(tag)) = (staged, info["version"].as_str()) {
        if version(tag).is_some_and(|v| v <= current) {
            return Ok((tag.to_string(), None));
        }
    }
    let candidate = stage(dir, &info, |path| {
        request("download.ruit.me", path, None, &[], LIMIT)
    })?;
    Ok((
        info["version"].as_str().unwrap_or("未知").to_owned(),
        candidate,
    ))
}
pub fn check(dir: &Path) -> Result<String> {
    let (tag, next) = fetch(dir, None)?;
    Ok(match next {
        Some(c) => format!("已验证 {tag}。目录 {}", c.path.display()),
        None => format!("官网正式版 {tag}，没有更高的兼容 Rust 版本"),
    })
}
pub const SUPERVISING: &str = "新版运行中，旧版本待命";
fn quarantine(dir: &Path, c: &Candidate) -> Result<()> {
    for marker in [
        dir.join(format!("failed-{}", c.hash)),
        dir.join(format!("blocked-{}", c.archive)),
    ] {
        match File::create_new(marker) {
            Ok(f) => f.sync_all()?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
// A desktop shortcut may still point at the previous launcher. Persist only
// an acknowledgement of the verified build which ran to a clean shutdown.
// This receipt contains no executable path and never authorizes a download.
fn receipt(dir: &Path, c: &Candidate) -> PathBuf {
    dir.join(format!("installed-{}-{}", c.archive, c.hash))
}
fn remember(dir: &Path, c: &Candidate) -> Result<()> {
    let p = receipt(dir, c);
    let bytes =
        crate::identity::protect_bytes(c.version.as_bytes(), true, b"OneBanana installed v1")?;
    let tmp = dir.join(format!("installed-{}.part", crate::account::random()?));
    let mut file = File::create_new(&tmp)?;
    let result = (|| -> Result<()> {
        std::io::Write::write_all(&mut file, &bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &p)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
fn previously_installed(dir: &Path, c: &Candidate) -> bool {
    if c.hash.len() != 64
        || c.archive.len() != 64
        || dir.join(format!("blocked-{}", c.archive)).exists()
        || dir.join(format!("failed-{}", c.hash)).exists()
    {
        return false;
    }
    let mut data = Vec::new();
    let Ok(file) = File::open(receipt(dir, c)) else {
        return false;
    };
    file.take(4097).read_to_end(&mut data).is_ok()
        && crate::identity::protect_bytes(&data, false, b"OneBanana installed v1")
            .is_ok_and(|v| v == c.version.as_bytes())
}
fn supervise(dir: &Path, c: &Candidate, child: &mut std::process::Child) -> Result<()> {
    if child.wait()?.success() {
        return Ok(());
    }
    quarantine(dir, c)?;
    Err(format!(
        "{} 异常退出，已回退到 OneBanana v{}。正在恢复采集，扫描需手动启动",
        c.version,
        env!("CARGO_PKG_VERSION")
    )
    .into())
}
pub const SWITCHED: &str = "已切换至通过启动检查的新版本";
// The public event stream carries hints only. Never obtain a download
// location, hash or command from it. fetch() always checks the official manifest.
#[derive(Default)]
struct ReleaseEvents {
    line: Vec<u8>,
    update: bool,
    data: Vec<u8>,
    size: usize,
}
impl ReleaseEvents {
    fn feed(&mut self, bytes: &[u8], mut notice: impl FnMut([u32; 3])) -> Result<()> {
        for &b in bytes {
            if b != b'\n' {
                if self.line.len() >= 4096 {
                    return Err("通知行过长".into());
                }
                self.line.push(b);
                continue;
            }
            if self.line.last() == Some(&b'\r') {
                self.line.pop();
            }
            self.size += self.line.len();
            if self.size > 8192 {
                return Err("通知过长".into());
            }
            if self.line.is_empty() {
                if self.update {
                    let info: Value = serde_json::from_slice(&self.data)?;
                    if let Some(v) = info["version"].as_str().and_then(version) {
                        notice(v)
                    }
                }
                self.update = false;
                self.size = 0;
                self.data.clear();
            } else if let Some(v) = self.line.strip_prefix(b"event:") {
                self.update = v.strip_prefix(b" ").unwrap_or(v) == b"collector-update";
            } else if let Some(v) = self.line.strip_prefix(b"data:") {
                self.data.extend_from_slice(v);
                self.data.push(b'\n');
            }
            self.line.clear();
        }
        Ok(())
    }
}
pub(crate) fn subscribe() -> std::sync::mpsc::Receiver<()> {
    use std::time::Duration;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let current = version(concat!("v", env!("CARGO_PKG_VERSION"))).unwrap();
        let mut highest = current;
        let mut retry = 2;
        loop {
            let mut events = ReleaseEvents::default();
            let mut closed = false;
            let start = std::time::Instant::now();
            let _ = crate::sync::release_stream(|chunk| {
                events.feed(chunk, |v| {
                    if v > highest {
                        highest = v;
                        closed = matches!(
                            tx.try_send(()),
                            Err(std::sync::mpsc::TrySendError::Disconnected(_))
                        );
                    }
                })?;
                Ok(!closed)
            });
            if closed {
                return;
            }
            if start.elapsed() >= Duration::from_secs(45) {
                retry = 2;
            }
            std::thread::sleep(Duration::from_secs(retry));
            retry = (retry * 2).min(120);
        }
    });
    rx
}
#[test]
fn split_release_events_are_bounded_and_only_accept_versions() -> Result<()> {
    let mut parser = ReleaseEvents::default();
    let mut tags = vec![];
    for part in b":keepalive\n\nevent: other\ndata: {\"version\":\"v5.5.5\"}\n\nevent: collector-update\r\ndata: {\"version\":\"v0.8.45\"}\r\n\r\nevent: collector-update\ndata: {\"version\":null}\n\n".chunks(3){
        parser.feed(part,|v| tags.push(v))?;
    }
    assert_eq!(tags, [[0, 8, 45]]);
    assert!(parser.feed(&[b'x'; 4097], |_| panic!()).is_err());
    Ok(())
}
#[test]
fn check_public_stream_when_requested() -> Result<()> {
    if std::env::var_os("CW_TEST_RELEASE_STREAM").is_none() {
        return Ok(());
    }
    let mut parser = ReleaseEvents::default();
    let mut tag = None;
    crate::sync::release_stream(|chunk| {
        parser.feed(chunk, |v| tag = Some(v))?;
        Ok(tag.is_none())
    })?;
    assert!(tag.is_some());
    Ok(())
}
// Preparing a signed-off asset does not own the foreground job slot. Only
// handoff needs exclusive access to capture, hotkeys and the current window.
#[derive(Default)]
pub(crate) struct Checker {
    rx: Option<std::sync::mpsc::Receiver<Result<Option<Candidate>>>>,
    ready: Option<Candidate>,
    queued: bool,
    state: &'static str,
}
impl Checker {
    pub fn status(&self) -> (&'static str, Option<&str>) {
        (self.state, self.ready.as_ref().map(|c| c.version.as_str()))
    }
    pub fn check(&mut self) {
        let staged = self.ready.as_ref().and_then(|c| version(&c.version));
        self.start(move || Ok(fetch(&crate::home()?.join("updates"), staged)?.1));
    }
    fn start(&mut self, f: impl FnOnce() -> Result<Option<Candidate>> + Send + 'static) {
        if self.rx.is_some() || self.queued || self.state == "restarting" {
            return;
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.rx = Some(rx);
        if self.ready.is_none() {
            self.state = "checking";
        }
        // On thread creation failure the disconnected receiver is handled
        // like a failed check without losing the last verified candidate.
        let _ = std::thread::Builder::new()
            .name("release-check".into())
            .spawn(move || {
                let _ = tx.send(f());
            });
    }
    pub fn poll(&mut self) -> bool {
        let Some(rx) = &self.rx else { return false };
        self.state = match rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Ok(Ok(Some(c)))
                if self
                    .ready
                    .as_ref()
                    .is_none_or(|old| version(&c.version) > version(&old.version)) =>
            {
                // Restore only an already installed build, re-verified against
                // the current official manifest. A new release still needs a click.
                self.queued = c
                    .path
                    .parent()
                    .is_some_and(|dir| previously_installed(dir, &c));
                self.ready = Some(c);
                if self.queued {
                    "queued"
                } else {
                    "ready_to_update"
                }
            }
            _ if self.ready.is_some() => "ready_to_update",
            Ok(Ok(None)) => "checked",
            _ => "retry_later",
        };
        self.rx = None;
        true
    }
    // Only a deliberate install request may queue a switch. Checking,
    // including the hourly timer, never stops or restarts the collector.
    pub fn request(&mut self, busy: bool) -> Option<Candidate> {
        if self.ready.is_none() {
            self.check();
            return None;
        }
        if self.queued {
            self.queued = false;
            self.state = "ready_to_update";
            return None;
        }
        // A click applies to the version the user saw. A concurrent check
        // must not replace the queued candidate, even if the UI is busy.
        self.rx = None;
        self.queued = true;
        self.state = "queued";
        self.take_idle(busy)
    }
    pub fn take_idle(&mut self, busy: bool) -> Option<Candidate> {
        if !self.queued || busy {
            return None;
        }
        self.queued = false;
        self.state = "restarting";
        self.ready.take()
    }
    pub fn failed(&mut self) {
        self.state = "retry_later";
    }
}
pub fn upgrade(
    dir: &Path,
    candidate: Candidate,
    mut progress: impl FnMut(String) -> bool,
) -> Result<String> {
    let tag = &candidate.version;
    if !progress(format!("正在验证 {tag} 启动状态，旧版保留")) {
        return Err("取消更新".into());
    }
    let mut cancelled = false;
    let mut started = false;
    let mut child = match candidate.handoff(
        false,
        || started = true,
        || {
            cancelled = !progress("正在确认新版窗口".into());
            !cancelled
        },
    ) {
        Ok(Some(c)) => c,
        Ok(None) => return Err("更新进程不存在".into()),
        Err(e) => {
            // A lock or a local permission failure before process creation
            // says nothing about the release. Only a failed trial can block it.
            if started && !cancelled {
                quarantine(dir, &candidate)?;
            }
            return Err(e);
        }
    };
    // Keep the old UI alive but inactive until the new process closes.
    // Only the specific child handle is monitored; no PID-based restarts.
    progress(SUPERVISING.into());
    supervise(dir, &candidate, &mut child)?;
    remember(dir, &candidate)?;
    Ok(SWITCHED.into())
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;
    #[test]
    fn checking_during_capture_never_interrupts_or_duplicates_work() {
        let mut check = Checker::default();
        let (tx, rx) = std::sync::mpsc::channel();
        check.start(move || {
            rx.recv()?;
            Ok(Some(Candidate {
                path: PathBuf::new(),
                hash: String::new(),
                archive: String::new(),
                version: "v0.8.45".into(),
            }))
        });
        assert!(check.request(true).is_none());
        assert_eq!(check.status().0, "checking");
        tx.send(()).unwrap();
        for _ in 0..200 {
            if check.poll() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(check.status(), ("ready_to_update", Some("v0.8.45")));
        assert!(check.take_idle(false).is_none());
        assert!(check.request(true).is_none());
        assert_eq!(check.status().0, "queued");
        assert!(check.take_idle(true).is_none());
        assert!(check.request(true).is_none());
        assert!(check.take_idle(false).is_none());
        assert!(check.request(true).is_none());
        assert_eq!(check.take_idle(false).unwrap().version, "v0.8.45");
        assert!(check.take_idle(false).is_none());
    }
    #[test]
    fn locked_before_handoff_does_not_quarantine_a_verified_build() -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("locked-{}", crate::account::random()?));
        fs::create_dir(&dir)?;
        let exe = dir.join("OneBanana.exe");
        let data = b"test fixture only";
        fs::write(&exe, data)?;
        let candidate = Candidate {
            path: dir.clone(),
            hash: digest(data),
            archive: digest(b"test archive"),
            version: "v1.2.3".into(),
        };
        let lock = File::options().read(true).share_mode(0).open(&exe)?;
        assert!(upgrade(&dir, candidate, |_| true).is_err());
        drop(lock);
        assert_eq!(fs::read_dir(&dir)?.count(), 1);
        assert_eq!(fs::read(&exe)?, data);
        fs::remove_file(exe)?;
        fs::remove_dir(dir)?;
        Ok(())
    }
    #[test]
    fn staged_build_survives_refresh_and_a_click_pins_the_shown_version() -> Result<()> {
        fn build(version: &str) -> Candidate {
            Candidate {
                path: PathBuf::new(),
                hash: String::new(),
                archive: String::new(),
                version: version.into(),
            }
        }
        let mut check = Checker {
            state: "ready_to_update",
            ready: Some(build("v1.1.9")),
            ..Checker::default()
        };
        for (response, expected) in [
            (Err("network unavailable".into()), "v1.1.9"),
            (Ok(None), "v1.1.9"),
            (Ok(Some(build("v1.1.8"))), "v1.1.9"),
            (Ok(Some(build("v1.1.10"))), "v1.1.10"),
        ] {
            check.start(move || response);
            assert_eq!(check.status().0, "ready_to_update");
            for _ in 0..200 {
                if check.poll() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(check.rx.is_none());
            assert_eq!(check.status(), ("ready_to_update", Some(expected)));
        }
        check.start(|| Ok(Some(build("v1.2.0"))));
        assert!(check.request(true).is_none());
        assert!(!check.poll());
        assert_eq!(check.status(), ("queued", Some("v1.1.10")));
        assert_eq!(check.take_idle(false).unwrap().version, "v1.1.10");
        Ok(())
    }
    #[test]
    fn reject_cross_channel_and_corruption() -> Result<()> {
        let mut info = json!({"schema":1,"channel":"stable","version":"v9.9.99","windows_x64":{}});
        assert!(stage(Path::new("."), &info, |_| panic!())?.is_none());
        info["rust_windows_x64"] = json!({"url":"https://invalid.test/","size":2});
        assert!(stage(Path::new("."), &info, |_| panic!()).is_err());
        assert!(verify(b"MZ", &json!({"size":2,"sha256":"0".repeat(64)})).is_err());
        Ok(())
    }
    #[test]
    fn previous_layout_normalizes_names() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "old-layout-{}-{}",
            std::process::id(),
            crate::now()
        ));
        let mut z = zip::ZipWriter::new(Cursor::new(vec![]));
        for (name, b) in [
            ("ClassicWorldRust.exe", "MZtest"),
            ("ClassicWorldProbe.exe", "MZprobe"),
            ("version.txt", "v9.9.99"),
        ] {
            z.start_file(
                format!("ClassicWorldRust-v9.9.99/{name}"),
                zip::write::FileOptions::default(),
            )?;
            z.write_all(b.as_bytes())?;
        }
        let data = z.finish()?.into_inner();
        let info = json!({"schema":1,"channel":"stable","version":"v9.9.99","rust_windows_x64":{"url":"https://download.ruit.me/collector/v9.9.99/ClassicWorldRust-windows-x64-v9.9.99.zip","size":data.len(),"sha256":digest(&data)}});
        let c = stage(&dir, &info, |_| Ok(data))?.unwrap();
        assert_eq!(fs::read(c.path.join("OneBananaProbe.exe"))?, b"MZprobe");
        for name in ["OneBananaProbe.exe", "OneBanana.exe", "version.txt"] {
            fs::remove_file(c.path.join(name))?
        }
        fs::remove_dir(c.path)?;
        fs::remove_dir(dir)?;
        Ok(())
    }
    #[test]
    fn isolated_staging() -> Result<()> {
        let mut z = zip::ZipWriter::new(Cursor::new(vec![]));
        for (name, b) in [("OneBanana.exe", "MZtest"), ("version.txt", "v9.9.99")] {
            z.start_file(
                format!("OneBanana-v9.9.99/{name}"),
                zip::write::FileOptions::default(),
            )?;
            z.write_all(b.as_bytes())?;
        }
        let data = z.finish()?.into_inner();
        let root =
            std::env::temp_dir().join(format!("cw-stage-{}-{}", std::process::id(), crate::now()));
        fs::create_dir(&root)?;
        let info = json!({"schema":1,"channel":"stable","version":"v9.9.99","rust_windows_x64":{"url":"https://download.ruit.me/collector/v9.9.99/OneBanana-windows-x64-v9.9.99.zip","size":data.len(),"sha256":digest(&data)}});
        let mut unsafe_package = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in ["version.txt", "../outside"] {
            unsafe_package.start_file(
                format!("OneBanana-v9.9.99/{name}"),
                zip::write::FileOptions::default(),
            )?;
            unsafe_package.write_all(b"v9.9.99")?;
        }
        assert!(extract(&unsafe_package.finish()?.into_inner(), "v9.9.99", &root).is_err());
        assert_eq!(fs::read_dir(&root)?.count(), 0);
        let candidate = stage(&root, &info, |_| Ok(data))?.unwrap();
        let path = candidate.path.clone();
        assert!(!previously_installed(&root, &candidate));
        remember(&root, &candidate)?;
        assert!(previously_installed(&root, &candidate));
        fs::write(receipt(&root, &candidate), b"v9.9.99")?;
        assert!(!previously_installed(&root, &candidate));
        remember(&root, &candidate)?;
        quarantine(&root, &candidate)?;
        assert!(!previously_installed(&root, &candidate));
        fs::remove_file(receipt(&root, &candidate))?;
        assert!(stage(&root, &info, |_| panic!("failed archive fetched again")).is_err());
        fs::remove_file(root.join(format!("blocked-{}", candidate.archive)))?;
        fs::remove_file(root.join(format!("failed-{}", candidate.hash)))?;

        assert_eq!(fs::read(path.join("OneBanana.exe"))?, b"MZtest");
        fs::write(path.join("OneBanana.exe"), b"MZtampered")?;
        assert!(candidate.lock().is_err());
        for file in ["OneBanana.exe", "version.txt"] {
            fs::remove_file(path.join(file))?
        }
        fs::remove_dir(path)?;
        fs::remove_dir(root)?;
        Ok(())
    }
}

// Exercise the actual parent wait path across extended idle periods.
// The fixture is this test binary only. It has no GUI, collector or network.
#[test]
#[ignore = "explicit long-running local supervisor test"]
fn late_failure_after_idle() -> Result<()> {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let seconds = std::env::var("ONEBANANA_UPDATE_SOAK_SECONDS")?.parse::<u64>()?;
    assert!((1..=86400).contains(&seconds));
    if std::env::var_os("ONEBANANA_UPDATE_SOAK_CHILD").is_some() {
        std::thread::sleep(Duration::from_secs(seconds));
        std::process::exit(27);
    }
    let dir = std::env::temp_dir().join(crate::account::random()?);
    fs::create_dir(&dir)?;
    let candidate = Candidate {
        hash: digest(b"fixture-program"),
        archive: digest(b"fixture-archive"),
        version: "v0.0.1".into(),
        path: dir.clone(),
    };
    remember(&dir, &candidate)?;
    assert!(previously_installed(&dir, &candidate));
    let start = Instant::now();
    let mut child = Command::new(std::env::current_exe()?)
        .args(["--ignored", "--exact", "update::late_failure_after_idle"])
        .env("ONEBANANA_UPDATE_SOAK_CHILD", "1")
        .stdout(Stdio::null())
        .stdin(Stdio::null())
        .spawn()?;
    eprintln!("watching fixture {} for {seconds}s", child.id());
    assert!(supervise(&dir, &candidate, &mut child).is_err());
    assert_eq!(child.wait()?.code(), Some(27));
    assert!(start.elapsed() >= Duration::from_secs(seconds));
    assert!(!previously_installed(&dir, &candidate));
    assert!(dir.join(format!("blocked-{}", candidate.archive)).is_file());
    assert!(dir.join(format!("failed-{}", candidate.hash)).is_file());
    fs::remove_dir_all(dir)?;
    Ok(())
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
    let mut candidate = Candidate {
        hash: digest(&fs::read(out.join("OneBanana.exe"))?),
        archive: digest(&zip),
        path: out.clone(),
        version: concat!("v", env!("CARGO_PKG_VERSION")).into(),
    };
    candidate.handoff(true, || {}, || true)?;
    // A delayed failure after READY must restore the old UI and prevent
    // another automatic attempt with identical program bytes.
    let launch = |mode: &str| {
        std::process::Command::new(out.join("OneBanana.exe"))
            .arg(mode)
            .stdout(std::process::Stdio::null())
            .spawn()
    };
    supervise(&root, &candidate, &mut launch("--self-test")?)?;
    let marker = root.join(format!("failed-{}", candidate.hash));
    assert!(!marker.exists());
    assert!(supervise(&root, &candidate, &mut launch("--trial-failure-test")?).is_err());
    assert!(marker.exists());
    fs::remove_file(marker)?;
    fs::remove_file(root.join(format!("blocked-{}", candidate.archive)))?;
    candidate.version = "v0.0.0".into();
    assert!(candidate.handoff(true, || {}, || true).is_err());
    let files = fs::read_dir(&out)?.collect::<std::io::Result<Vec<_>>>()?;
    assert_eq!(
        files.len(),
        if cfg!(feature = "internal-tools") {
            8
        } else {
            7
        }
    );
    for f in files {
        assert!(f.metadata()?.len() > 0);
        fs::remove_file(f.path())?;
    }
    fs::remove_dir(out)?;
    fs::remove_dir(root)?;
    Ok(())
}
