//! Browser PKCE. Credentials never cross the WebView boundary.
use crate::{identity, wide, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as URL, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    time::{Duration, Instant},
};
use windows_sys::Win32::{Security::Cryptography::*, UI::Shell::ShellExecuteW};
const SALT: &[u8] = b"ClassicWorldMarket device token v1";
const FILE: &str = "device-token.bin";
pub fn identifier(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
fn secret(s: &str) -> bool {
    s.len() == 43 && identifier(s)
}
pub fn device_name(s: &str) -> bool {
    (1..=40).contains(&s.trim().chars().count()) && !s.chars().any(char::is_control)
}
#[derive(Deserialize, Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
}
#[derive(Deserialize, Serialize)]
pub struct Account {
    pub id: String,
    pub nickname: String,
}
#[derive(Deserialize, Serialize)]
pub struct Record {
    pub token: String,
    pub device: Device,
    pub account: Account,
}
// The previous collector and the replacement process can briefly read the
// same encrypted file during upgrade. Retry only transient Windows locks.
fn replace_locked(
    mut replace: impl FnMut() -> std::io::Result<()>,
    mut pause: impl FnMut(Duration),
) -> std::io::Result<()> {
    for _ in 1..20 {
        match replace() {
            Err(e)
                if e.kind() == std::io::ErrorKind::PermissionDenied
                    || matches!(e.raw_os_error(), Some(32 | 33)) =>
            {
                pause(Duration::from_millis(25))
            }
            result => return result,
        }
    }
    replace()
}
impl Record {
    pub fn parse(v: Value) -> Result<Self> {
        let r: Self = serde_json::from_value(v).map_err(|_| "设备登录响应无效")?;
        if !r.token.strip_prefix("cwd_").is_some_and(secret)
            || !identifier(&r.device.id)
            || !identifier(&r.account.id)
            || !device_name(&r.device.name)
            || r.account.nickname.chars().count() > 40
        {
            return Err("设备信息无效".into());
        }
        Ok(r)
    }
    pub fn read(dir: &Path) -> Result<Option<Self>> {
        let p = dir.join(FILE);
        if !p.try_exists()? {
            return Ok(None);
        }
        let mut data = Vec::new();
        fs::File::open(p)?.take(4097).read_to_end(&mut data)?;
        Ok(Some(Self::parse(serde_json::from_slice(
            &identity::protect_bytes(&data, false, SALT)?,
        )?)?))
    }
    pub fn save(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        let bytes = identity::protect_bytes(&serde_json::to_vec(self)?, true, SALT)?;
        let temp = dir.join(format!("device-{}.part", random()?));
        let mut f = fs::File::create_new(&temp)?;
        let result = (|| -> Result<()> {
            f.write_all(&bytes)?;
            f.sync_all()?;
            drop(f);
            replace_locked(|| fs::rename(&temp, dir.join(FILE)), std::thread::sleep)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
    pub fn clear(&self, dir: &Path) -> Result<()> {
        if Self::read(dir)?.is_some_and(|r| r.token == self.token) {
            fs::remove_file(dir.join(FILE))?;
        }
        Ok(())
    }
}
pub fn random() -> Result<String> {
    let mut bytes = [0; 32];
    if unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    } != 0
    {
        return Err("无法生成登录随机数".into());
    }
    Ok(URL.encode(bytes))
}
pub struct Login {
    socket: TcpListener,
    host: String,
    state: String,
    verifier: String,
    expiry: Instant,
}
impl Login {
    pub fn new() -> Result<Self> {
        let socket = TcpListener::bind(("127.0.0.1", 0))?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            host: socket.local_addr()?.to_string(),
            socket,
            state: random()?,
            verifier: random()?,
            expiry: Instant::now() + Duration::from_secs(900),
        })
    }
    pub fn active(&self) -> bool {
        Instant::now() < self.expiry
    }
    fn uri(&self) -> String {
        format!("http://{}/callback", self.host)
    }
    fn url(&self) -> String {
        let challenge = URL.encode(Sha256::digest(self.verifier.as_bytes()));
        let port = self.host.split_once(':').unwrap().1;
        format!("https://mxd.ruit.me/device?redirect_uri=http%3A%2F%2F127.0.0.1%3A{port}%2Fcallback&state={}&challenge={challenge}&name=OneBanana",self.state)
    }
    pub fn open(&self) -> Result<()> {
        browser(&self.url())
    }
}
pub fn site(code: Option<&str>) -> Result<()> {
    match code {
        Some(code) if crate::services::valid_code(code) => {
            browser(&format!("https://mxd.ruit.me/g/{code}"))
        }
        None => browser("https://mxd.ruit.me/"),
        _ => Err("分享编号无效".into()),
    }
}
fn browser(url: &str) -> Result<()> {
    let ptr = std::ptr::null();
    let code = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            wide("open").as_ptr(),
            wide(url).as_ptr(),
            ptr,
            ptr,
            1,
        )
    };
    if code as isize <= 32 {
        return Err("无法打开默认浏览器".into());
    }
    Ok(())
}
impl Login {
    fn parse(&self, data: &str) -> Option<Option<String>> {
        let mut lines = data.split("\r\n");
        let query = lines
            .next()?
            .strip_prefix("GET /callback?")?
            .strip_suffix(" HTTP/1.1")?;
        let mut hosts = lines
            .filter_map(|v| v.split_once(':'))
            .filter(|(k, _)| k.eq_ignore_ascii_case("host"));
        if hosts.next()?.1.trim() != self.host || hosts.next().is_some() {
            return None;
        }
        let mut state = None;
        let mut result = None;
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=')?;
            match k {
                "state" if state.is_none() => state = Some(v),
                "code" if result.is_none() && secret(v) => result = Some(Some(v.to_owned())),
                "error" if result.is_none() && v == "access_denied" => result = Some(None),
                _ => return None,
            }
        }
        if state? != self.state {
            return None;
        }
        result
    }
    pub fn poll(&self, exchange: impl FnOnce(Value) -> Result<()>) -> Result<bool> {
        if !self.active() {
            return Err("登录已超时".into());
        }
        let mut socket = match self.socket.accept() {
            Ok((s, peer)) if peer.ip().is_loopback() => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            _ => return Err("登录回调不可用".into()),
        };
        let Some(value) = read_header(&mut socket).and_then(|s| self.parse(&s)) else {
            respond(socket, Callback::Failed);
            return Ok(false);
        };
        if !self.active() {
            respond(socket, Callback::Expired);
            return Err("登录已超时".into());
        }
        let Some(code) = value else {
            respond(socket, Callback::Cancelled);
            return Err("已取消登录".into());
        };
        let res = exchange(
            json!({"code":code,"verifier":self.verifier,"redirect_uri":self.uri(),"client_version":env!("CARGO_PKG_VERSION")}),
        );
        respond(
            socket,
            if res.is_ok() {
                Callback::SignedIn
            } else {
                Callback::Failed
            },
        );
        res.map(|_| true)
    }
}
fn read_header(s: &mut TcpStream) -> Option<String> {
    s.set_nonblocking(false).ok()?;
    let until = Instant::now() + Duration::from_millis(500);
    let mut data = [0; 8192];
    let mut used = 0;
    while used < data.len() {
        s.set_read_timeout(Some(until.checked_duration_since(Instant::now())?))
            .ok()?;
        let n = s.read(&mut data[used..]).ok()?;
        if n == 0 {
            break;
        }
        used += n;
        if let Some((head, _)) = std::str::from_utf8(&data[..used])
            .ok()?
            .split_once("\r\n\r\n")
        {
            return Some(head.to_owned());
        }
    }
    None
}
enum Callback {
    SignedIn,
    Cancelled,
    Expired,
    Failed,
}
fn respond(mut s: TcpStream, outcome: Callback) {
    let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
    let (status, text) = match outcome {
        Callback::SignedIn => ("200 OK", "已登录 OneBanana，可以关闭此页。"),
        Callback::Cancelled => ("400 Bad Request", "已取消登录，可以关闭此页。"),
        Callback::Expired => ("400 Bad Request", "登录已超时，请返回 OneBanana 重新登录。"),
        Callback::Failed => ("400 Bad Request", "登录未完成，请返回 OneBanana。"),
    };
    let _=write!(s,"HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; frame-ancestors 'none'; base-uri 'none'\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{text}",text.len());
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn browser_callback() -> Result<()> {
        let mut login = Login::new()?;
        assert!(!login.url().contains(&login.verifier));
        let code = random()?;
        for q in [
            format!("state=wrong&code={code}"),
            format!("state={0}&state={0}&code={code}", login.state),
            format!("state={}&code={code}", login.state),
        ] {
            let mut client = TcpStream::connect(&login.host)?;
            let req = format!("GET /callback?{q} HTTP/1.1\r\nHost: {}\r\n\r\n", login.host);
            assert!(login.parse(&req.replace(&login.host, "bad.test")).is_none());
            client.write_all(req.as_bytes())?;
            let valid = q == format!("state={}&code={code}", login.state);
            assert_eq!(
                login.poll(|b| {
                    assert!(valid);
                    assert_eq!(b["code"], code);
                    assert_eq!(b["verifier"], login.verifier);
                    assert_eq!(b["redirect_uri"], login.uri());
                    Ok(())
                })?,
                valid
            );
            let mut page = String::new();
            client.read_to_string(&mut page)?;
            assert_eq!(page.contains("200 OK"), valid);
            assert!(!page.contains(&code));
        }
        login.expiry = Instant::now();
        assert!(login.poll(|_| panic!()).is_err());
        Ok(())
    }
    #[test]
    fn cancel_requires_matching_state_and_never_exchanges() -> Result<()> {
        let login = Login::new()?;
        for state in ["wrong", login.state.as_str()] {
            let mut socket = TcpStream::connect(&login.host)?;
            write!(
                socket,
                "GET /callback?error=access_denied&state={state} HTTP/1.1\r\nHost: {}\r\n\r\n",
                login.host
            )?;
            let answer = login.poll(|_| panic!("cancel must not exchange"));
            let mut page = String::new();
            socket.read_to_string(&mut page)?;
            assert!(page.starts_with("HTTP/1.1 400"));
            assert!(!page.contains(&login.state));
            if state == login.state {
                assert_eq!(answer.unwrap_err().to_string(), "已取消登录");
                assert!(page.contains("已取消登录"));
            } else {
                assert!(!answer?);
                assert!(!page.contains("已取消登录"));
            }
        }
        Ok(())
    }
    #[test]
    fn sharing_violations_are_retried_for_a_bounded_time() {
        let mut attempts = 0;
        let mut waited = Duration::ZERO;
        replace_locked(
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(std::io::Error::from_raw_os_error(32))
                } else {
                    Ok(())
                }
            },
            |d| waited += d,
        )
        .unwrap();
        assert_eq!(waited, Duration::from_millis(50));
        let mut waited = Duration::ZERO;
        assert!(replace_locked(
            || Err(std::io::Error::from_raw_os_error(5)),
            |d| waited += d
        )
        .is_err());
        assert_eq!(waited, Duration::from_millis(475));
        assert!(
            replace_locked(|| Err(std::io::Error::from_raw_os_error(2)), |_| panic!()).is_err()
        );
    }
    #[test]
    fn credential_lifecycle() -> Result<()> {
        let dir = std::env::temp_dir().join(random()?);
        let token = format!("cwd_{}", random()?);
        let mut r = Record::parse(
            json!({"token":token,"device":{"id":"ab3","name":"测试"},"account":{"id":"abc","nickname":"test"}}),
        )?;
        r.save(&dir)?;
        assert!(!String::from_utf8_lossy(&fs::read(dir.join(FILE))?).contains(&token));
        assert_eq!(Record::read(&dir)?.unwrap().token, token);
        r.device.name = "changed".into();
        r.save(&dir)?;
        assert_eq!(Record::read(&dir)?.unwrap().device.name, "changed");
        r.clear(&dir)?;
        assert!(Record::read(&dir)?.is_none());
        fs::remove_dir(dir)?;
        Ok(())
    }
}
