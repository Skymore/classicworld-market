//! Standalone local-only transport diagnostic. No Python, game, firewall changes or disk captures.
#[cfg(windows)]
mod native;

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

    fn exercise(src: &mut Source, host: IpAddr, relay: Option<IpAddr>) -> io::Result<[bool; 2]> {
        let (mut client, mut server) = link(host)?;
        let a = client.local_addr()?;
        let b = server.local_addr()?;
        let mut buf = [0; 20];
        client.write_all(UP)?;
        server.read_exact(&mut buf)?;
        check(&buf, UP)?;
        if let Some(second) = relay {
            // Only these two self-created connections. No user-specified destinations.
            let (mut proxy, mut endpoint) = link(second)?;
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
        let until = Instant::now() + Duration::from_millis(400);
        if src.counts().2 != 0 {
            while Instant::now() < until && !seen.iter().all(|x| *x) {
                if let Some(i) = src.poll()?.and_then(|d| identify(d, a, b)) {
                    seen[i] = true
                }
            }
        }
        Ok(seen)
    }
    pub fn run() -> io::Result<bool> {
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
            match exercise(&mut src, host, relay) {
                Ok(seen) => {
                    ok &= seen == [true, true];
                    rows.push(json!({"test":label,"socket_exchange":true,"captured_client":seen[0],"captured_server":seen[1]}));
                }
                Err(e) => {
                    ok = false;
                    rows.push(
                        json!({"test":label,"socket_exchange":false,"error":e.raw_os_error()}),
                    );
                }
            }
        }
        println!(
            "{}",
            json!({"ipv4":v4,"ipv6":v6,"loopback":loopback,"failed_binds":src.failed,"last_error":src.last_error,"cases":rows,"capture_pass":ok})
        );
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
