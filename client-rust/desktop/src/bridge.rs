//! Explicit opt-in compatibility path for applications already routed to a
//! local accelerator. No proxy negotiation, destination parsing or interception.
//! Pass bytes unchanged to one fixed loopback peer.
use crate::{live, Result};
use std::{
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc,
    },
    thread,
    time::Duration,
};
#[derive(Clone, Copy, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddr,
    pub upstream: SocketAddr,
    #[serde(default)]
    pub fallback: Option<SocketAddr>,
    #[serde(default)]
    pub dual_stack: bool,
}
impl Config {
    fn sibling(self) -> Option<SocketAddr> {
        self.dual_stack.then(|| {
            if self.listen.is_ipv4() {
                SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, self.listen.port()))
            } else {
                SocketAddr::from(([127, 0, 0, 1], self.listen.port()))
            }
        })
    }
    pub fn targets(self) -> String {
        match self.fallback {
            Some(other) => format!("{}（仅连接失败时尝试 {}）", self.upstream, other),
            None => self.upstream.to_string(),
        }
    }
    pub fn endpoints(self) -> String {
        match self.sibling() {
            Some(addr) => format!("{} 和 {}", self.listen, addr),
            None => self.listen.to_string(),
        }
    }
    pub fn checked(self) -> Result<Self> {
        let local = |a: SocketAddr| {
            a.ip().is_loopback()
                && a.port() >= 1024
                && !matches!(a,SocketAddr::V6(b) if b.scope_id()!=0)
        };
        if !local(self.listen)
            || !local(self.upstream)
            || self.listen == self.upstream
            || self.sibling() == Some(self.upstream)
            || self.fallback.is_some_and(|v| {
                !local(v) || v == self.listen || Some(v) == self.sibling() || v == self.upstream
            })
            || (self.dual_stack
                && self.listen.is_ipv4()
                && self.listen.ip() != std::net::Ipv4Addr::LOCALHOST)
        {
            return Err("只接受两个不同的本机回环地址，端口需大于 1023".into());
        }
        Ok(self)
    }
}
pub struct Chunk {
    pub id: u64,
    pub client: bool,
    pub bytes: Vec<u8>,
    pub done: Arc<AtomicBool>,
}
struct Pipe {
    id: u64,
    tx: SyncSender<Chunk>,
    done: Arc<AtomicBool>,
    alive: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
    forwarding_only: Arc<AtomicBool>,
}
impl Drop for Pipe {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        self.alive.fetch_sub(1, Ordering::AcqRel);
    }
}
impl Pipe {
    fn pump(&self, mut src: &TcpStream, mut dst: &TcpStream, client: bool) -> io::Result<()> {
        let mut buf = [0; 32768];
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                let _ = dst.shutdown(Shutdown::Write);
                return Ok(());
            }
            // Queue before writing so that a peer's response cannot overtake
            // the triggering request. Slow analysis must not stall forwarding.
            if !self.forwarding_only.load(Ordering::Acquire)
                && !self.done.load(Ordering::Acquire)
                && self
                    .tx
                    .try_send(Chunk {
                        id: self.id,
                        client,
                        bytes: buf[..n].to_vec(),
                        done: self.done.clone(),
                    })
                    .is_err()
            {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                self.done.store(true, Ordering::Release);
            }
            dst.write_all(&buf[..n])?;
        }
    }
    fn connect(
        self,
        client: TcpStream,
        addr: SocketAddr,
        fallback: Option<SocketAddr>,
        failovers: &AtomicUsize,
    ) -> io::Result<()> {
        // Only dial the user-confirmed alternate before reading any client
        // bytes. A disconnect, proxy refusal, or partial write is terminal.
        let remote = match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
            Ok(socket) => socket,
            Err(e) => {
                let Some(other) = fallback else { return Err(e) };
                let socket = TcpStream::connect_timeout(&other, Duration::from_secs(3))?;
                failovers.fetch_add(1, Ordering::Relaxed);
                socket
            }
        };
        for s in [&client, &remote] {
            s.set_nodelay(true)?;
            s.set_write_timeout(Some(Duration::from_secs(30)))?;
        }
        let copy = |a: &TcpStream, b: &TcpStream, out| {
            if self.pump(a, b, out).is_err() {
                let _ = a.shutdown(Shutdown::Both);
                let _ = b.shutdown(Shutdown::Both);
            }
        };
        thread::scope(|scope| {
            thread::Builder::new().spawn_scoped(scope, || copy(&client, &remote, true))?;
            copy(&remote, &client, false);
            Ok(())
        })
    }
}
pub struct Bridge {
    listeners: std::collections::VecDeque<TcpListener>,
    upstream: SocketAddr,
    fallback: Option<SocketAddr>,
    failovers: Arc<AtomicUsize>,
    seq: u64,
    alive: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
    forwarding_only: Arc<AtomicBool>,
    failed: Arc<AtomicUsize>,
    tx: SyncSender<Chunk>,
    rx: Receiver<Chunk>,
}
impl Bridge {
    pub fn open(config: Config) -> Result<Self> {
        let config = config.checked()?;
        let listener = TcpListener::bind(config.listen)?;
        Self::bound(listener, config)
    }
    fn bound(listener: TcpListener, config: Config) -> Result<Self> {
        let mut bridge = Self::new(listener, config.upstream)?;
        bridge.fallback = config.fallback;
        if let Some(addr) = config.sibling() {
            // Both must bind or neither. Never fall back to a wildcard.
            let other = TcpListener::bind(addr)?;
            other.set_nonblocking(true)?;
            bridge.listeners.push_back(other);
        }
        Ok(bridge)
    }
    fn new(listener: TcpListener, upstream: SocketAddr) -> Result<Self> {
        listener.set_nonblocking(true)?;
        let (tx, rx) = mpsc::sync_channel(256);
        Ok(Self {
            listeners: [listener].into(),
            upstream,
            fallback: None,
            failovers: Default::default(),
            seq: 0,
            alive: Default::default(),
            dropped: Default::default(),
            forwarding_only: Default::default(),
            failed: Default::default(),
            tx,
            rx,
        })
    }
    fn accept(
        &mut self,
        allowed: impl FnOnce(SocketAddr, SocketAddr) -> io::Result<bool>,
    ) -> Result<()> {
        let mut next = None;
        for _ in 0..self.listeners.len() {
            self.listeners.rotate_left(1);
            let l = &self.listeners[0];
            match l.accept() {
                Ok((s, peer)) => {
                    next = Some((s, peer, l.local_addr()?));
                    break;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue
                }
                Err(e) => return Err(e.into()),
            }
        }
        let Some((s, peer, local)) = next else {
            return Ok(());
        };
        if !peer.ip().is_loopback() || self.active() >= 16 || !allowed(local, peer).unwrap_or(false)
        {
            self.failed.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        s.set_nonblocking(false)?;
        self.seq += 1;
        self.alive.fetch_add(1, Ordering::AcqRel);
        let pipe = Pipe {
            id: self.seq,
            tx: self.tx.clone(),
            alive: self.alive.clone(),
            done: Default::default(),
            dropped: self.dropped.clone(),
            forwarding_only: self.forwarding_only.clone(),
        };
        let target = self.upstream;
        let fallback = self.fallback;
        let failovers = self.failovers.clone();
        let failed = self.failed.clone();
        thread::Builder::new().spawn(move || {
            if pipe.connect(s, target, fallback, &failovers).is_err() {
                failed.fetch_add(1, Ordering::Relaxed);
            }
        })?;
        Ok(())
    }
    pub fn active(&self) -> usize {
        self.alive.load(Ordering::Acquire)
    }
    pub fn summary(&self) -> String {
        format!(
            "回环转接    连接 {}    拒绝或失败 {}    分析过载 {}    备用连接 {}",
            self.active(),
            self.failed.load(Ordering::Relaxed),
            self.dropped.load(Ordering::Relaxed),
            self.failovers.load(Ordering::Relaxed)
        )
    }
    pub fn poll(&mut self) -> Result<Option<Chunk>> {
        self.accept(|local, peer| {
            // Only an exact match to a current game PID is accepted. Give
            // the connection table time to catch up after a rapid reconnect.
            let pids = live::game_pids()?;
            if pids.is_empty() {
                return Ok(false);
            }
            for delay in [0, 2, 6] {
                if delay > 0 {
                    thread::sleep(Duration::from_millis(delay))
                }
                if live::verified(local, peer, &pids)? {
                    return Ok(true);
                }
            }
            Ok(false)
        })?;
        Ok(self.rx.recv_timeout(Duration::from_millis(20)).ok())
    }
    pub fn stop(&mut self) {
        self.forwarding_only.store(true, Ordering::Release);
        self.listeners.clear();
        while self.rx.try_recv().is_ok() {}
    }
}
// Uses isolated OS-assigned sockets owned by this process. Never contacts a
// user's proxy or game. Both relay hops and both decoded directions are tested.
pub fn check_loopback() -> Result<()> {
    for (first, last) in [
        ("[::1]:0", "[::1]:0"),
        ("[::1]:0", "127.0.0.1:0"),
        ("127.0.0.1:0", "[::1]:0"),
        ("127.0.0.1:0", "127.0.0.1:0"),
    ] {
        for mode in [
            "direct",
            "connect",
            "socks4",
            "socks5",
            "connect-info",
            "socks5-name",
            "connect-socks5",
            "socks5-connect",
        ] {
            exercise(first, last, mode, false)?;
            exercise(first, last, mode, true)?;
        }
    }
    concurrent()?;
    failover()
}
fn failover() -> Result<()> {
    // An existing outbound socket reserves a port without a listener.
    let held = TcpListener::bind("[::1]:0")?;
    let idle = TcpStream::connect(held.local_addr()?)?;
    let _peer = held.accept()?;
    let listener = TcpListener::bind("[::1]:0")?;
    let up = TcpListener::bind("127.0.0.1:0")?;
    up.set_nonblocking(true)?;
    let cfg = Config {
        listen: listener.local_addr()?,
        upstream: idle.local_addr()?,
        fallback: Some(up.local_addr()?),
        dual_stack: false,
    }
    .checked()?;
    let mut b = Bridge::bound(listener, cfg)?;
    let mut client = TcpStream::connect(cfg.listen)?;
    b.accept(|l, p| live::verified(l, p, &[std::process::id()].into()))?;
    client.write_all(b"ok")?;
    let mut server = accept_test(&up)?;
    server.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut buf = [0; 2];
    server.read_exact(&mut buf)?;
    if buf != *b"ok" || b.failovers.load(Ordering::Acquire) != 1 {
        return Err("转接备用入口校验失败".into());
    }
    drop(client);
    drop(server);
    wait_closed(&b)
}
fn concurrent() -> Result<()> {
    let listener = TcpListener::bind("[::1]:0")?;
    let up = TcpListener::bind("127.0.0.1:0")?;
    let cfg = Config {
        listen: listener.local_addr()?,
        upstream: up.local_addr()?,
        fallback: None,
        dual_stack: true,
    }
    .checked()?;
    let mut b = Bridge::bound(listener, cfg)?;
    up.set_nonblocking(true)?;
    let mut pairs = Vec::new();
    for addr in [cfg.listen, cfg.sibling().unwrap()] {
        let mut client = TcpStream::connect(addr)?;
        b.accept(|l, p| live::verified(l, p, &[std::process::id()].into()))?;
        let mut server = accept_test(&up)?;
        for s in [&client, &server] {
            s.set_read_timeout(Some(Duration::from_secs(2)))?;
        }
        let byte = [if addr.is_ipv6() { 6 } else { 4 }];
        let mut buf = [0];
        client.write_all(&byte)?;
        server.read_exact(&mut buf)?;
        let chunk = b.rx.recv_timeout(Duration::from_secs(2))?;
        if byte != buf || chunk.bytes != byte || !chunk.client || chunk.id != b.seq {
            return Err("双栈并发数据串流".into());
        }
        pairs.push((client, server));
    }
    if b.active() != 2 {
        return Err("双栈连接未同时保持".into());
    }
    b.stop();
    for (mut client, mut server) in pairs {
        server.write_all(b"s")?;
        let mut buf = [0];
        client.read_exact(&mut buf)?;
        if buf != *b"s" {
            return Err("停止后反向转接失败".into());
        }
        client.write_all(b"c")?;
        server.read_exact(&mut buf)?;
        if buf != *b"c" || b.rx.try_recv().is_ok() {
            return Err("停止后分析未关闭".into());
        }
    }
    wait_closed(&b)
}
fn accept_test(up: &TcpListener) -> Result<TcpStream> {
    let start = std::time::Instant::now();
    loop {
        match up.accept() {
            Ok((s, _)) => {
                s.set_nonblocking(false)?;
                return Ok(s);
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    && start.elapsed() < Duration::from_secs(4) =>
            {
                thread::sleep(Duration::from_millis(5))
            }
            _ => return Err("测试上游连接失败".into()),
        }
    }
}
pub fn check_codec() -> Result<()> {
    let mut decoder = crate::wire::Connection::default();
    let mut events = vec![];
    send_sample(|out, data| {
        events.extend(decoder.ordered(out, data, 0.)?);
        Ok(())
    })?;
    verify_sample(&events)
}
fn send_sample(mut transfer: impl FnMut(bool, &[u8]) -> Result<()>) -> Result<()> {
    let mut greet = vec![19, 0, 1, 0, 1, 0, 0, 0, 1, 0, 48];
    greet.extend(b"abcdabcd00");
    for part in greet.chunks(3) {
        transfer(false, part)?
    }
    for out in [true, false] {
        let h = u16::from_le_bytes(*b"cd") ^ if out { 223 } else { 65534 };
        let mut data = h.to_le_bytes().to_vec();
        data.extend((h ^ 4).to_le_bytes());
        let mut body = [97, 97, 98, 99];
        if out {
            cw_transport::protocol::decode(&mut body, b"test", b"abcd", Some(&crate::profile::KEY))
        }
        data.extend(body);
        transfer(out, &data)?;
    }
    Ok(())
}
fn verify_sample(events: &[crate::wire::Event]) -> Result<()> {
    if !matches!(events,[crate::wire::Event::Client(None,v),crate::wire::Event::Server(d)] if v==b"test"&&d==&[0,0,1,2])
    {
        return Err("测试帧解码不符".into());
    }
    Ok(())
}
fn exercise(first: &str, last: &str, mode: &str, dual: bool) -> Result<()> {
    let l = TcpListener::bind(first)?;
    let up = TcpListener::bind(last)?;
    let addr = l.local_addr()?;
    let config = Config {
        listen: addr,
        upstream: up.local_addr()?,
        fallback: None,
        dual_stack: dual,
    }
    .checked()?;
    let mut b = Bridge::bound(l, config)?;
    let mut client = TcpStream::connect(config.sibling().unwrap_or(addr))?;
    b.accept(|l, p| live::verified(l, p, &[std::process::id()].into()))?;
    if b.seq != 1 {
        return Err("测试连接归属未确认".into());
    }
    up.set_nonblocking(true)?;
    let mut server = accept_test(&up)?;
    let mut decoder = crate::wire::Connection::default();
    let mut events = vec![];
    let mut transfer = |out: bool, data: &[u8]| -> Result<()> {
        let (from, to) = if out {
            (&mut client, &mut server)
        } else {
            (&mut server, &mut client)
        };
        to.set_read_timeout(Some(Duration::from_secs(2)))?;
        from.write_all(data)?;
        let mut got = vec![0; data.len()];
        to.read_exact(&mut got)?;
        if data != got {
            return Err("双向测试内容不符".into());
        }
        let mut n = 0;
        while n < data.len() {
            let chunk = b.rx.recv_timeout(Duration::from_secs(2))?;
            if chunk.client != out {
                return Err("方向错误".into());
            }
            n += chunk.bytes.len();
            events.extend(decoder.ordered(out, &chunk.bytes, 0.)?);
        }
        Ok(())
    };
    match mode {
        "direct" => {}
        "connect" | "connect-info" => {
            transfer(
                true,
                b"CONNECT localhost:8500 HTTP/1.1\r\nHost: localhost:8500\r\n\r\n",
            )?;
            if mode == "connect-info" {
                transfer(false, b"HTTP/1.1 100 Continue\r\n")?;
                transfer(false, b"\r\n")?;
            }
            transfer(false, b"H")?;
            transfer(false, b"TTP/1.1 200 Connection established\r\n\r\n")?;
        }
        "socks4" => {
            transfer(true, &[4, 1, 33, 52, 127, 0, 0, 1, 0])?;
            transfer(false, &[0, 90, 0, 0, 0, 0, 0, 0])?;
        }
        "connect-socks5" | "socks5-connect" => {
            for http in [mode == "connect-socks5", mode != "connect-socks5"] {
                if http {
                    transfer(true, b"CONNECT localhost:8500 HTTP/1.1\r\n\r\n")?;
                    transfer(false, b"HTTP/1.1 200 OK\r\n\r\n")?;
                } else {
                    transfer(true, &[5, 1, 0])?;
                    transfer(false, &[5, 0])?;
                    transfer(true, &[5, 1, 0, 1, 127, 0, 0, 1, 33, 52])?;
                    transfer(false, &[5, 0, 0, 1, 127, 0, 0, 1, 33, 52])?;
                }
            }
        }
        "socks5-name" => {
            transfer(true, &[5, 1, 0])?;
            transfer(false, &[5, 0])?;
            let mut reply = vec![5, 1, 0, 3, 9];
            reply.extend(b"localhost");
            reply.extend(8500u16.to_be_bytes());
            transfer(true, &reply)?;
            reply[1] = 0;
            for part in reply.chunks(2) {
                transfer(false, part)?
            }
        }
        "socks5" => {
            transfer(true, &[5, 1, 0])?;
            transfer(false, &[5, 0])?;
            let mut req = vec![5, 1, 0, 4];
            req.extend([0; 18]);
            transfer(true, &req)?;
            req[1] = 0;
            transfer(false, &req)?;
        }
        _ => unreachable!(),
    }
    send_sample(transfer)?;
    verify_sample(&events)?;
    b.stop();
    client.shutdown(Shutdown::Write)?;
    server.shutdown(Shutdown::Write)?;
    wait_closed(&b)
}
fn wait_closed(b: &Bridge) -> Result<()> {
    for _ in 0..100 {
        if b.active() == 0 {
            break;
        }
        thread::sleep(Duration::from_millis(10))
    }
    if b.active() != 0 {
        return Err("测试转接未关闭".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn alternate_is_loopback_only_and_not_either_listener() -> Result<()> {
        let mut cfg: Config = serde_json::from_str(
            r#"{"listen":"[::1]:2000","dual_stack":true,"upstream":"127.0.0.1:3000"}"#,
        )?;
        for addr in [
            "127.0.0.1:2000",
            "[::1]:2000",
            "127.0.0.1:3000",
            "[::1]:80",
            "192.0.2.2:4444",
        ] {
            cfg.fallback = Some(addr.parse()?);
            assert!(cfg.checked().is_err())
        }
        Ok(())
    }
    #[test]
    fn simultaneous_forwarding() -> Result<()> {
        concurrent()
    }
    #[test]
    fn dual_bind_is_atomic_and_never_targets_itself() -> Result<()> {
        let hold = TcpListener::bind("[::1]:0")?;
        let listen = SocketAddr::from(([127, 0, 0, 1], hold.local_addr()?.port()));
        let mut c = Config {
            listen,
            upstream: hold.local_addr()?,
            fallback: None,
            dual_stack: true,
        };
        assert!(c.checked().is_err());
        c.upstream = "127.0.0.1:1080".parse()?;
        assert!(Bridge::open(c).is_err());
        let _free = TcpListener::bind(listen)?;
        let old: Config =
            serde_json::from_str(r#"{"listen":"[::1]:2000","upstream":"127.0.0.1:3000"}"#)?;
        assert!(old.checked()?.sibling().is_none());
        Ok(())
    }
    #[test]
    fn only_loopback_and_explicit_peer() -> Result<()> {
        for addr in [
            "0.0.0.0:2000",
            "[::]:1234",
            "[::1]:22",
            "127.0.0.1:7100",
            "192.0.2.1:4000",
        ] {
            assert!(Config {
                listen: addr.parse()?,
                fallback: None,
                dual_stack: false,
                upstream: "127.0.0.1:7100".parse()?
            }
            .checked()
            .is_err())
        }
        let l = TcpListener::bind("[::1]:0")?;
        let addr = l.local_addr()?;
        let mut b = Bridge::new(l, addr)?;
        let _client = TcpStream::connect(addr)?;
        b.accept(|_, _| Ok(false))?;
        assert_eq!(b.active(), 0);
        assert_eq!(b.failed.load(Ordering::Relaxed), 1);
        Ok(())
    }
    #[test]
    fn loopback_v4_v6_game_handshake_both_directions() -> Result<()> {
        check_loopback()
    }
}
