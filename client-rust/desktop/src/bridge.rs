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
}
impl Config {
    pub fn checked(self) -> Result<Self> {
        let local = |a: SocketAddr| {
            a.ip().is_loopback()
                && a.port() >= 1024
                && !matches!(a,SocketAddr::V6(b) if b.scope_id()!=0)
        };
        if !local(self.listen) || !local(self.upstream) || self.listen == self.upstream {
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
            if !self.done.load(Ordering::Acquire)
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
    fn connect(self, client: TcpStream, addr: SocketAddr) -> io::Result<()> {
        let remote = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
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
            scope.spawn(|| copy(&client, &remote, true));
            copy(&remote, &client, false)
        });
        Ok(())
    }
}
pub struct Bridge {
    listener: Option<TcpListener>,
    upstream: SocketAddr,
    seq: u64,
    alive: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
    failed: Arc<AtomicUsize>,
    tx: SyncSender<Chunk>,
    rx: Receiver<Chunk>,
}
impl Bridge {
    pub fn open(config: Config) -> Result<Self> {
        let config = config.checked()?;
        let listener = TcpListener::bind(config.listen)?;
        Self::new(listener, config.upstream)
    }
    fn new(listener: TcpListener, upstream: SocketAddr) -> Result<Self> {
        listener.set_nonblocking(true)?;
        let (tx, rx) = mpsc::sync_channel(256);
        Ok(Self {
            listener: Some(listener),
            upstream,
            seq: 0,
            alive: Default::default(),
            dropped: Default::default(),
            failed: Default::default(),
            tx,
            rx,
        })
    }
    fn accept(
        &mut self,
        allowed: impl FnOnce(SocketAddr, SocketAddr) -> io::Result<bool>,
    ) -> Result<()> {
        let Some(l) = &self.listener else {
            return Ok(());
        };
        let (s, peer) = match l.accept() {
            Ok(x) => x,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        if !peer.ip().is_loopback()
            || self.active() >= 16
            || !allowed(l.local_addr()?, peer).unwrap_or(false)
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
        };
        let target = self.upstream;
        let failed = self.failed.clone();
        thread::Builder::new().spawn(move || {
            if pipe.connect(s, target).is_err() {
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
            "回环转接    连接 {}    拒绝或失败 {}    分析过载 {}",
            self.active(),
            self.failed.load(Ordering::Relaxed),
            self.dropped.load(Ordering::Relaxed)
        )
    }
    pub fn poll(&mut self) -> Result<Option<Chunk>> {
        self.accept(|local, peer| live::verified(local, peer, &live::game_pids()?))?;
        Ok(self.rx.recv_timeout(Duration::from_millis(20)).ok())
    }
    pub fn stop(&mut self) {
        self.listener.take();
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
        for mode in ["direct", "connect", "socks4", "socks5"] {
            exercise(first, last, mode)?;
        }
    }
    Ok(())
}
fn exercise(first: &str, last: &str, mode: &str) -> Result<()> {
    let l = TcpListener::bind(first)?;
    let up = TcpListener::bind(last)?;
    let addr = l.local_addr()?;
    let mut b = Bridge::new(l, up.local_addr()?)?;
    let mut client = TcpStream::connect(addr)?;
    b.accept(|l, p| live::verified(l, p, &[std::process::id()].into()))?;
    if b.seq != 1 {
        return Err("测试连接归属未确认".into());
    }
    up.set_nonblocking(true)?;
    let start = std::time::Instant::now();
    let mut server = loop {
        match up.accept() {
            Ok((s, _)) => break s,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    && start.elapsed() < Duration::from_secs(4) =>
            {
                thread::sleep(Duration::from_millis(5))
            }
            _ => return Err("测试上游连接失败".into()),
        }
    };
    server.set_nonblocking(false)?;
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
        "connect" => {
            transfer(
                true,
                b"CONNECT localhost:8500 HTTP/1.1\r\nHost: localhost:8500\r\n\r\n",
            )?;
            transfer(false, b"H")?;
            transfer(false, b"TTP/1.1 200 Connection established\r\n\r\n")?;
        }
        "socks4" => {
            transfer(true, &[4, 1, 33, 52, 127, 0, 0, 1, 0])?;
            transfer(false, &[0, 90, 0, 0, 0, 0, 0, 0])?;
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
    if !matches!(&events[..],[crate::wire::Event::Client(None,v),crate::wire::Event::Server(d)] if v==b"test"&&d==&[0,0,1,2])
    {
        return Err("测试帧解码不符".into());
    }
    b.stop();
    client.shutdown(Shutdown::Write)?;
    server.shutdown(Shutdown::Write)?;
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
