//! Standalone transport diagnostic (local only unless --check-site is requested). No Python, game, firewall changes or disk captures.
#[cfg(windows)]
use cw_transport::native;

#[cfg(windows)]
mod probe {
    use super::native::{restore_v6, Datagram, Source};
    use serde_json::json;
    use std::{
        io::{self, Read, Write},
        net::{IpAddr, SocketAddr, TcpListener, TcpStream},
        time::{Duration, Instant},
    };

    fn link(host: IpAddr) -> io::Result<(TcpStream, TcpStream)> {
        let listener = TcpListener::bind((host, 0))?;
        let a = TcpStream::connect_timeout(&listener.local_addr()?, Duration::from_secs(1))?;
        let (b, addr) = listener.accept()?;
        if addr != a.local_addr()? {
            return Err(io::Error::other("unexpected loopback peer"));
        }
        for s in [&a, &b] {
            s.set_read_timeout(Some(Duration::from_secs(1)))?;
            s.set_write_timeout(Some(Duration::from_secs(1)))?;
        }
        Ok((a, b))
    }
    const UP: &[u8; 20] = b"cw-local-client-test";
    const DOWN: &[u8; 20] = b"cw-local-server-test";

    fn check(payload: &[u8], want: &[u8]) -> io::Result<()> {
        if payload != want {
            return Err(io::Error::other("payload mismatch"));
        }
        Ok(())
    }

    fn identify(d: Datagram, a: SocketAddr, b: SocketAddr) -> Option<usize> {
        if d.local != a.ip() || d.sender != a.ip() {
            return None;
        }
        let data = d.data;
        let body;
        let tcp = match (d.local, d.sender) {
            (IpAddr::V4(host), _) => {
                if data.len() < 40
                    || data[0] >> 4 != 4
                    || data[9] != 6
                    || data[12..16] != host.octets()
                    || data[16..20] != host.octets()
                {
                    return None;
                }
                data.get(4 * usize::from(data[0] & 15)..)?
            }
            (IpAddr::V6(host), IpAddr::V6(from)) => {
                if data.len() >= 60
                    && data[0] >> 4 == 6
                    && data[6] == 6
                    && data[8..24] == host.octets()
                    && data[24..40] == host.octets()
                {
                    &data[40..]
                } else {
                    body = restore_v6(
                        &data,
                        host,
                        from,
                        &[(b.ip().to_string(), b.port(), a.ip().to_string(), a.port())],
                    )?;
                    &body[40..]
                }
            }
            _ => return None,
        };
        if tcp.len() < 20 || tcp[12] >> 4 < 5 {
            return None;
        }
        let payload = tcp.get(4 * usize::from(tcp[12] >> 4)..)?;
        let ports = (
            u16::from_be_bytes([tcp[0], tcp[1]]),
            u16::from_be_bytes([tcp[2], tcp[3]]),
        );
        if ports == (a.port(), b.port()) && payload == UP {
            Some(0)
        } else if ports == (b.port(), a.port()) && payload == DOWN {
            Some(1)
        } else {
            None
        }
    }

    use cw_transport::monitor::Monitor;
    // A second, receive-only TCP socket bound to ::1 distinguishes a raw
    // protocol limitation from a malformed IP header. Only our test markers
    // may contribute. No payload or unrelated address leaves this function.
    fn tcp6_test_socket() -> io::Result<socket2::Socket> {
        use socket2::{Domain, Protocol, Socket, Type};
        let socket = Socket::new(Domain::IPV6, Type::RAW, Some(Protocol::TCP))?;
        socket.bind(&SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 0)).into())?;
        socket.set_nonblocking(true)?;
        Ok(socket)
    }
    fn exercise(
        mon: Option<&Monitor>,
        src: &mut Source,
        host: IpAddr,
        relay: Option<IpAddr>,
        detail: &mut serde_json::Value,
    ) -> io::Result<[bool; 2]> {
        let tcp6 = host.is_ipv6().then(tcp6_test_socket);
        let (mut client, mut server) = link(host)?;
        let a = client.local_addr()?;
        let b = server.local_addr()?;
        if let Some(m) = mon {
            m.probe_local(&client, &server)?;
        }
        // Fixed SOCKS5 no-auth conversation for a self-owned loopback pair.
        // No incoming request can select a destination.
        let mut second_pair = None;
        if let Some(second) = relay {
            let pair = link(second)?;
            let dst = pair.1.local_addr()?;
            let mut request = vec![5, 1, 0];
            match dst.ip() {
                IpAddr::V4(addr) => {
                    request.push(1);
                    request.extend(addr.octets());
                }
                IpAddr::V6(addr) => {
                    request.push(4);
                    request.extend(addr.octets());
                }
            }
            request.extend(dst.port().to_be_bytes());
            let mut reply = request.clone();
            reply[1] = 0;
            let mut exchange = |out: &[u8], back: &[u8]| -> io::Result<()> {
                let mut bytes = vec![0; out.len()];
                client.write_all(out)?;
                server.read_exact(&mut bytes)?;
                check(&bytes, out)?;
                bytes.resize(back.len(), 0);
                server.write_all(back)?;
                client.read_exact(&mut bytes)?;
                check(&bytes, back)
            };
            exchange(&[5, 1, 0], &[5, 0])?;
            exchange(&request, &reply)?;
            second_pair = Some(pair);
        }
        let mut buf = [0; 20];
        client.write_all(UP)?;
        server.read_exact(&mut buf)?;
        check(&buf, UP)?;
        if let Some((mut proxy, mut endpoint)) = second_pair {
            proxy.write_all(&buf)?;
            endpoint.read_exact(&mut buf)?;
            check(&buf, UP)?;
            endpoint.write_all(DOWN)?;
            proxy.read_exact(&mut buf)?;
            check(&buf, DOWN)?;
        } else {
            buf = *DOWN
        }
        server.write_all(&buf)?;
        client.read_exact(&mut buf)?;
        check(&buf, DOWN)?;
        let mut seen = [false; 2];
        let mut markers = [false; 2];
        let until = Instant::now() + Duration::from_millis(400);
        if src.counts().2 != 0 {
            while Instant::now() < until && !seen.iter().all(|x| *x) {
                if let Some(d) = src.poll()? {
                    if d.local == host {
                        markers[0] |= d.data.ends_with(UP);
                        markers[1] |= d.data.ends_with(DOWN);
                    }
                    if let Some(i) = identify(d, a, b) {
                        seen[i] = true
                    }
                }
            }
        }
        let mut other = [false; 2];
        if let Some(m) = mon {
            std::thread::sleep(Duration::from_millis(100));
            while let Some(data) = m.recv() {
                if let Some(i) = identify(
                    Datagram {
                        local: host,
                        sender: host,
                        data,
                    },
                    a,
                    b,
                ) {
                    other[i] = true
                }
            }
        }
        *detail = json!({"winsock":seen,"pktmon":other,"pktmon_before_parse":mon.and_then(Monitor::probe_seen),"marker_delivered":markers});
        if let Some(test) = tcp6 {
            match test {
                Ok(socket) => {
                    let mut got = [false; 2];
                    let mut buf = [std::mem::MaybeUninit::uninit(); 2048];
                    for _ in 0..128 {
                        let Ok((n, from)) = socket.recv_from(&mut buf) else {
                            break;
                        };
                        if from.as_socket().map(|v| v.ip()) != Some(host) {
                            continue;
                        }
                        // SAFETY: recv_from initialized the first n bytes.
                        let data =
                            unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n) };
                        if let Some(i) = identify(
                            Datagram {
                                local: host,
                                sender: host,
                                data: data.to_vec(),
                            },
                            a,
                            b,
                        ) {
                            got[i] = true
                        }
                    }
                    detail["tcp6_loopback"] = json!(got);
                }
                Err(e) => detail["tcp6_error"] = json!(e.raw_os_error()),
            }
        }
        seen[0] |= other[0];
        seen[1] |= other[1];
        Ok(seen)
    }
    fn record_syn(raw: &[u8], a: SocketAddr, b: SocketAddr, seen: &mut [bool; 2]) {
        if let Some((src, sp, dst, dp, _, flags, _, _)) = cw_transport::ip::tcp_header(raw) {
            if flags & 2 == 0 {
                return;
            }
            let Ok(from) = src.parse::<IpAddr>() else {
                return;
            };
            let Ok(to) = dst.parse::<IpAddr>() else {
                return;
            };
            let pair = (SocketAddr::new(from, sp), SocketAddr::new(to, dp));
            if pair == (a, b) {
                seen[0] = true
            }
            if pair == (b, a) {
                seen[1] = true
            }
        }
    }
    // Observe only our own TCP handshake to the project's public HTTPS port.
    // No credentials, application payloads, network settings or remote targets as input.
    fn official(
        src: &mut Source,
        mon: Option<&Monitor>,
        v6: bool,
    ) -> io::Result<serde_json::Value> {
        use std::net::ToSocketAddrs;
        let b = ("mxd.ruit.me", 443)
            .to_socket_addrs()?
            .find(|v| v.is_ipv6() == v6)
            .ok_or_else(|| io::Error::other("family unavailable"))?;
        let route = std::net::UdpSocket::bind(if v6 { "[::]:0" } else { "0.0.0.0:0" })?;
        route.connect(b)?;
        let connection = socket2::Socket::new(
            socket2::Domain::for_address(b),
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )?;
        connection.bind(&SocketAddr::new(route.local_addr()?.ip(), 0).into())?;
        let a = connection
            .local_addr()?
            .as_socket()
            .ok_or(io::Error::other("no socket"))?;
        if let Some(m) = mon {
            m.set([(a, b)].into());
        }
        connection.connect_timeout(&b.into(), Duration::from_secs(3))?;
        let mut seen = [false; 2];
        let until = Instant::now() + Duration::from_millis(800);
        while Instant::now() < until && seen != [true, true] {
            let Some(d) = src.poll()? else { continue };
            let raw = if let (IpAddr::V6(l), IpAddr::V6(r)) = (d.local, d.sender) {
                if d.data.len() >= 60
                    && d.data[0] >> 4 == 6
                    && usize::from(u16::from_be_bytes([d.data[4], d.data[5]])) + 40 == d.data.len()
                {
                    d.data
                } else if let Some(p) = restore_v6(
                    &d.data,
                    l,
                    r,
                    &[(b.ip().to_string(), b.port(), a.ip().to_string(), a.port())],
                ) {
                    p
                } else {
                    continue;
                }
            } else {
                d.data
            };
            record_syn(&raw, a, b, &mut seen);
        }
        let mut packets = [false; 2];
        if let Some(m) = mon {
            std::thread::sleep(Duration::from_millis(120));
            while let Some(data) = m.recv() {
                record_syn(&data, a, b, &mut packets)
            }
        }
        Ok(json!({"connected":true,"winsock":seen,"pktmon":packets}))
    }
    fn local_binding(indexed: bool, v6_only: bool) -> io::Result<serde_json::Value> {
        let s = super::native::loopback6(indexed, v6_only)?;
        let host = IpAddr::from(std::net::Ipv6Addr::LOCALHOST);
        let (mut c, mut p) = link(host)?;
        let (a, b) = (c.local_addr()?, p.local_addr()?);
        let mut exact = [false; 2];
        let mut delivered = [false; 2];
        let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 65535];
        let mut data = [0; 20];
        c.write_all(UP)?;
        p.read_exact(&mut data)?;
        check(&data, UP)?;
        p.write_all(DOWN)?;
        c.read_exact(&mut data)?;
        check(&data, DOWN)?;
        let until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < until && exact != [true, true] {
            match s.recv_from(&mut buf) {
                Ok((n, from)) => {
                    let Some(peer) = from.as_socket().filter(|v| v.ip() == host) else {
                        continue;
                    };
                    // SAFETY: the first n bytes are initialized by recv_from.
                    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n) };
                    for (i, pattern) in [UP, DOWN].iter().enumerate() {
                        if bytes.windows(20).any(|w| w == *pattern) {
                            delivered[i] = true;
                            if identify(
                                Datagram {
                                    local: host,
                                    sender: peer.ip(),
                                    data: bytes.to_vec(),
                                },
                                a,
                                b,
                            ) == Some(i)
                            {
                                exact[i] = true;
                            }
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(3))
                }
                Err(e) => return Err(e),
            }
        }
        Ok(json!({"markers":delivered,"tcp":exact}))
    }
    pub fn run() -> io::Result<bool> {
        let mut alternatives = json!({});
        for (name, indexed, v6_only) in [
            ("address", false, false),
            ("ipv6_only", false, true),
            ("interface", true, false),
            ("interface_ipv6_only", true, true),
        ] {
            alternatives[name] = local_binding(indexed, v6_only)
                .unwrap_or_else(|e| json!({"error":e.raw_os_error()}));
        }
        let monitor = Monitor::open();
        let mon = monitor.as_ref().ok();
        let mut src = Source::new()?;
        let (v4, v6, loopback) = src.counts();
        let mut ok = true;
        let mut rows = vec![];
        let ip4 = IpAddr::from([127, 0, 0, 1]);
        let ip6 = IpAddr::from(std::net::Ipv6Addr::LOCALHOST);
        for (label, host, relay) in [
            ("v4", ip4, None),
            ("v6", ip6, None),
            ("proxy4to6", ip4, Some(ip6)),
            ("proxy6to4", ip6, Some(ip4)),
        ] {
            let mut detail = json!(null);
            match exercise(mon, &mut src, host, relay, &mut detail) {
                Ok(seen) => {
                    ok &= seen == [true, true];
                    rows.push(json!({"test":label,"details":detail,"socket_exchange":true,"captured_client":seen[0],"captured_server":seen[1]}));
                }
                Err(e) => {
                    ok = false;
                    rows.push(
                        json!({"test":label,"socket_exchange":false,"error":e.raw_os_error()}),
                    );
                }
            }
        }
        let mut report = json!({"ipv4":v4,"ipv6":v6,"loopback":loopback,"failed_binds":src.failed,"last_error":src.last_error,"cases":rows,"capture_pass":ok});
        report["loopback6_bindings"] = alternatives;
        report["monitor_error"] = json!(monitor.as_ref().err());
        let mode = std::env::args().nth(1);
        if mode.as_deref() == Some("--check-site") {
            for (key, v6) in [("site_tcp", false), ("site_tcp6", true)] {
                report[key] = match official(&mut src, mon, v6) {
                    Ok(row) => row,
                    Err(e) => json!({"connected":false,"error":e.raw_os_error()}),
                };
            }
        }
        // Elevated loopback-only checks can return aggregate results to the
        // unelevated launcher without connecting to the public website.
        if matches!(mode.as_deref(), Some("--check-site" | "--check-local")) {
            let path = std::env::current_exe()?.with_extension("result.json");
            std::fs::File::create_new(path)?.write_all(report.to_string().as_bytes())?;
        }
        println!("{report}");
        Ok(ok)
    }
}

fn main() {
    #[cfg(windows)]
    match probe::run() {
        Ok(true) => {}
        Ok(false) => std::process::exit(2),
        Err(e) => {
            eprintln!("Probe failed: {e}");
            std::process::exit(1)
        }
    }
    #[cfg(not(windows))]
    eprintln!("Windows required");
}
