//! Windows receive-only IP source. No packet transmit, system configuration or driver.
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    collections::BTreeSet,
    io,
    mem::MaybeUninit,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6},
    os::windows::io::AsRawSocket,
    ptr,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    NetworkManagement::IpHelper::{
        FreeMibTable, GetUnicastIpAddressTable, MIB_UNICASTIPADDRESS_ROW,
    },
    Networking::WinSock::*,
};

type Binding = (u32, SocketAddr);
fn addresses() -> io::Result<BTreeSet<Binding>> {
    let mut table = ptr::null_mut();
    // SAFETY: the OS owns the variable-size MIB table until FreeMibTable.
    // Only copy address values from the union member selected by si_family.
    unsafe {
        let status = GetUnicastIpAddressTable(AF_UNSPEC, &mut table);
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let rows = std::slice::from_raw_parts(
            ptr::addr_of!((*table).Table).cast::<MIB_UNICASTIPADDRESS_ROW>(),
            (*table).NumEntries as usize,
        );
        let mut active = BTreeSet::new();
        for row in rows {
            if row.DadState != IpDadStatePreferred && row.DadState != IpDadStateDeprecated {
                continue;
            }
            let addr = match row.Address.si_family {
                AF_INET => SocketAddr::from((
                    Ipv4Addr::from(row.Address.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes()),
                    0,
                )),
                AF_INET6 => {
                    let a = row.Address.Ipv6;
                    SocketAddr::V6(SocketAddrV6::new(
                        a.sin6_addr.u.Byte.into(),
                        0,
                        0,
                        a.Anonymous.sin6_scope_id,
                    ))
                }
                _ => continue,
            };
            if !addr.ip().is_unspecified() {
                active.insert((row.InterfaceIndex, addr));
            }
        }
        FreeMibTable(table.cast());
        Ok(active)
    }
}

/// Check additional receive-only bindings against fixed loopback test traffic.
/// No wildcard addresses, NIC promiscuous mode, or persistent changes.
pub fn loopback6(indexed: bool, only_v6: bool) -> io::Result<Socket> {
    let (index, addr) = addresses()?
        .into_iter()
        .find(|(_, a)| a.is_ipv6() && a.ip().is_loopback())
        .ok_or(io::ErrorKind::AddrNotAvailable)?;
    bind_socket(addr, indexed.then_some(index), only_v6)
}
fn socket(addr: SocketAddr) -> io::Result<Socket> {
    bind_socket(addr, None, false)
}
fn bind_socket(addr: SocketAddr, index: Option<u32>, only_v6: bool) -> io::Result<Socket> {
    let protocol = if addr.is_ipv4() {
        IPPROTO_IP
    } else {
        IPPROTO_IPV6
    };
    let sock = Socket::new(
        Domain::for_address(addr),
        Type::RAW,
        Some(Protocol::from(protocol)),
    )?;
    if only_v6 {
        sock.set_only_v6(true)?;
    }
    sock.bind(&addr.into())?;
    // A restricted provider may reject a larger buffer. Its default is
    // still preferable to losing this interface entirely.
    let _ = sock.set_recv_buffer_size(4 * 1024 * 1024);
    sock.set_nonblocking(true)?;
    let level = RCVALL_IPLEVEL;
    let params = RCVALL_IF {
        Mode: level,
        Interface: index.unwrap_or_default(),
    };
    let (code, input, size) = if index.is_some() {
        (
            SIO_RCVALL_IF,
            ptr::from_ref(&params).cast(),
            size_of::<RCVALL_IF>(),
        )
    } else {
        (
            SIO_RCVALL,
            ptr::from_ref(&level).cast(),
            size_of::<RCVALL_VALUE>(),
        )
    };
    let mut returned = 0;
    // SAFETY: synchronous input-only ioctl, no retained pointers. Closing the
    // socket also releases its RCVALL request. Do not enable promiscuous mode.
    let rc = unsafe {
        WSAIoctl(
            sock.as_raw_socket() as _,
            code,
            input,
            size as u32,
            ptr::null_mut(),
            0,
            &mut returned,
            ptr::null_mut(),
            None,
        )
    };
    if rc != 0 {
        return Err(ws_error());
    }
    Ok(sock)
}
fn ws_error() -> io::Error {
    // SAFETY: query the calling thread's Winsock error immediately after failure.
    io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
}

pub struct Datagram {
    pub local: IpAddr,
    pub sender: IpAddr,
    pub data: Vec<u8>,
}

pub struct Source {
    open: Vec<(Binding, Socket)>,
    fds: Vec<WSAPOLLFD>,
    discovered: BTreeSet<Binding>,
    next: usize,
    buf: Box<[MaybeUninit<u8>]>,
    due: Instant,
    pub failed: usize,
    pub last_error: i32,
    pub changes: u64,
}
impl Source {
    pub fn new() -> io::Result<Self> {
        let mut s = Self::empty();
        s.refresh()?;
        Ok(s)
    }
    /// Keep retrying address enumeration when a supplementary receiver
    /// can already run, e.g. while a virtual adapter is initializing.
    pub fn recovering() -> Self {
        let mut s = Self::empty();
        if let Err(error) = s.refresh() {
            s.last_error = error.raw_os_error().unwrap_or(-1);
        }
        s
    }
    pub fn available(&self) -> bool {
        !self.open.is_empty()
    }
    fn empty() -> Self {
        Self {
            open: vec![],
            fds: vec![],
            discovered: BTreeSet::new(),
            next: 0,
            buf: Box::new_uninit_slice(65575),
            due: Instant::now(),
            failed: 0,
            last_error: 0,
            changes: 0,
        }
    }
    pub fn counts(&self) -> (usize, usize, usize) {
        let v4 = self.open.iter().filter(|((_, a), _)| a.is_ipv4()).count();
        let local = self
            .open
            .iter()
            .filter(|((_, a), _)| a.ip().is_loopback())
            .count();
        (v4, self.open.len() - v4, local)
    }
    fn refresh(&mut self) -> io::Result<()> {
        self.due = Instant::now() + Duration::from_secs(2);
        self.sync(addresses()?, socket);
        Ok(())
    }

    fn sync(
        &mut self,
        active: BTreeSet<Binding>,
        mut bind: impl FnMut(SocketAddr) -> io::Result<Socket>,
    ) {
        let previous = self.changes;
        let n = self.open.len();
        self.open.retain(|(k, _)| active.contains(k));
        self.changes += (n - self.open.len()) as u64;
        self.failed = 0;
        self.last_error = 0;
        for &k in &active {
            if self.open.iter().any(|(b, _)| *b == k) {
                continue;
            }
            match bind(k.1) {
                Ok(s) => {
                    self.open.push((k, s));
                    self.changes += 1;
                }
                Err(e) => {
                    self.failed += 1;
                    self.last_error = e.raw_os_error().unwrap_or(-1);
                }
            }
        }
        if self.changes != previous {
            self.fds.clear();
        } else if self.discovered != active {
            // Packet Monitor also has to rediscover adapters that Winsock
            // could not bind. Retrying the same failures is not a change.
            self.changes += 1;
        }
        self.discovered = active;
    }
    pub fn poll(&mut self) -> io::Result<Option<Datagram>> {
        self.poll_for(25)
    }
    /// Service raw sockets fairly without sleeping through a full stream queue.
    pub fn try_poll(&mut self) -> io::Result<Option<Datagram>> {
        self.poll_for(0)
    }
    fn poll_for(&mut self, timeout: i32) -> io::Result<Option<Datagram>> {
        if Instant::now() >= self.due {
            if let Err(e) = self.refresh() {
                self.last_error = e.raw_os_error().unwrap_or(-1);
            }
        }
        if self.open.is_empty() {
            if timeout > 0 {
                std::thread::sleep(Duration::from_millis(timeout as u64));
            }
            return Ok(None);
        }
        if self.fds.is_empty() {
            self.fds.extend(self.open.iter().map(|(_, s)| WSAPOLLFD {
                fd: s.as_raw_socket() as _,
                events: POLLIN,
                revents: 0,
            }));
        }
        // SAFETY: contiguous initialized array, no socket can close during this call.
        let rc = unsafe { WSAPoll(self.fds.as_mut_ptr(), self.fds.len() as u32, timeout) };
        if rc < 0 {
            let e = ws_error();
            if e.raw_os_error() == Some(WSAENOTSOCK) {
                self.changes += self.open.len() as u64;
                self.open.clear();
                self.fds.clear();
                return Ok(None);
            }
            return Err(e);
        }
        if rc == 0 {
            return Ok(None);
        }
        // Start after the last served socket without moving all sockets
        // or allocating a new descriptor array on every datagram.
        let Some(i) = ready_index(&self.fds, self.next) else {
            return Ok(None);
        };
        self.next = i + 1;
        let ((_, addr), sock) = &self.open[i];
        let result = match sock.recv_from(&mut self.buf) {
            Ok((n, from)) => {
                let Some(sender) = from.as_socket() else {
                    return Ok(None);
                };
                // SAFETY: recv_from initialized exactly n bytes of this reusable buffer.
                let data = unsafe { std::slice::from_raw_parts(self.buf.as_ptr().cast::<u8>(), n) };
                if addr.is_ipv4() && data.get(9) != Some(&6) {
                    None
                } else {
                    Some(Datagram {
                        local: addr.ip(),
                        sender: sender.ip(),
                        data: data.to_vec(),
                    })
                }
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock && self.fds[i].revents & POLLIN != 0 =>
            {
                None
            }
            Err(e) => {
                self.open.swap_remove(i);
                self.fds.clear();
                self.changes += 1;
                self.last_error = e.raw_os_error().unwrap_or(-1);
                return Ok(None);
            }
        };
        Ok(result)
    }
}

fn ready_index(fds: &[WSAPOLLFD], next: usize) -> Option<usize> {
    let start = next.min(fds.len());
    (start..fds.len())
        .chain(0..start)
        .find(|&i| fds[i].revents != 0)
}

pub type Flow = (String, u16, String, u16);
// Windows can omit the IPv6 header. Never infer a remote address from just
// a port number. Require a unique, already-owned socket and matching sender.
pub fn restore_v6(
    data: &[u8],
    bound: Ipv6Addr,
    sender: Ipv6Addr,
    flows: &[Flow],
) -> Option<Vec<u8>> {
    restore_owned(
        data,
        bound,
        sender,
        flows
            .iter()
            .filter_map(|(r, rp, l, lp)| Some((r.parse().ok()?, *rp, l.parse().ok()?, *lp))),
    )
}
pub type EndpointFlow = (IpAddr, u16, IpAddr, u16);
pub fn restore_owned(
    data: &[u8],
    bound: Ipv6Addr,
    sender: Ipv6Addr,
    flows: impl Iterator<Item = EndpointFlow>,
) -> Option<Vec<u8>> {
    if !(20..=65535).contains(&data.len())
        || !(20..=data.len()).contains(&((data[12] >> 4) as usize * 4))
    {
        return None;
    }
    let ports = (
        u16::from_be_bytes([data[0], data[1]]),
        u16::from_be_bytes([data[2], data[3]]),
    );
    let mut pair = None;
    for (remote, rp, local, lp) in flows {
        let (IpAddr::V6(r), IpAddr::V6(l)) = (remote, local) else {
            continue;
        };
        if l != bound {
            continue;
        }
        for (a, b, src, dst) in [(rp, lp, r, l), (lp, rp, l, r)] {
            if (a, b) != ports || sender != src {
                continue;
            }
            if pair.is_some() && pair != Some((src, dst)) {
                return None;
            }
            pair = Some((src, dst));
        }
    }
    let (src, dst) = pair?;
    let mut packet = Vec::with_capacity(40 + data.len());
    packet.resize(40, 0);
    packet[0] = 0x60;
    packet[4..6].copy_from_slice(&(data.len() as u16).to_be_bytes());
    packet[6] = 6;
    packet[8..24].copy_from_slice(&src.octets());
    packet[24..40].copy_from_slice(&dst.octets());
    packet.extend_from_slice(data);
    Some(packet)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hotplug_retries_failures_and_releases_removed_bindings() {
        // Real user-mode UDP handles stand in for privileged IP sockets.
        let mut src = Source::empty();
        let v4 = (7, "127.0.0.1:0".parse().unwrap());
        let v6 = (8, "[::1]:0".parse().unwrap());
        let bind = |addr| Socket::new(Domain::for_address(addr), Type::DGRAM, None);
        src.sync([v4].into(), bind);
        let handle = src.open[0].1.as_raw_socket();
        src.sync([v4, v6].into(), |addr| {
            assert_eq!(addr, v6.1);
            Err(io::Error::from_raw_os_error(10049))
        });
        assert_eq!(src.open[0].1.as_raw_socket(), handle);
        assert_eq!((src.failed, src.last_error), (1, 10049));
        src.sync([v4, v6].into(), bind);
        assert_eq!(src.counts(), (1, 1, 2));
        assert_eq!(src.failed, 0);
        src.sync([v6].into(), bind);
        assert_eq!(src.counts(), (0, 1, 1));
        src.sync([].into(), bind);
        assert_eq!(src.counts(), (0, 0, 0));
        src.sync([(9, v4.1)].into(), bind);
        assert_eq!(src.changes, 6);
    }
    #[test]
    fn refused_adapter_changes_topology_only_on_add_remove_or_replacement() {
        let mut src = Source::empty();
        let v6 = (8, "[::1]:0".parse().unwrap());
        let refused = |_| Err(io::Error::from_raw_os_error(10013));
        src.sync([v6].into(), refused);
        assert_eq!(src.changes, 1);
        for _ in 0..8 {
            src.sync([v6].into(), refused);
        }
        assert_eq!(src.changes, 1);
        src.sync([(9, v6.1)].into(), refused);
        assert_eq!(src.changes, 2);
        src.sync([].into(), refused);
        assert_eq!((src.changes, src.failed), (3, 0));
    }
    #[test]
    fn fair_poll_wraps_when_bindings_disappear() {
        let fds = [POLLIN, 0, POLLIN, 0].map(|revents| WSAPOLLFD {
            fd: 0,
            events: POLLIN,
            revents,
        });
        assert_eq!(ready_index(&fds, 0), Some(0));
        assert_eq!(ready_index(&fds, 1), Some(2));
        assert_eq!(ready_index(&fds, 3), Some(0));
        assert_eq!(ready_index(&fds[..2], 3), Some(0));
        assert_eq!(ready_index(&fds[1..2], 0), None);
        assert_eq!(ready_index(&[], 3), None);
    }
    #[test]
    fn ipv6_unique_owner_only() {
        let host = Ipv6Addr::LOCALHOST;
        let mut seg = [0; 20];
        seg[1] = 2;
        seg[3] = 1;
        seg[12] = 0x50;
        let flows = [
            ("2001:db8::1".into(), 1, "::1".into(), 2),
            ("2001:db8::2".into(), 1, "::1".into(), 2),
        ];
        assert!(restore_v6(&seg, host, host, &flows).is_none());
        assert_eq!(
            &restore_v6(&seg, host, host, &flows[..1]).unwrap()[40..],
            seg
        );
        seg.swap(1, 3);
        assert!(restore_v6(&seg, host, host, &flows).is_none());
        assert!(restore_v6(&seg, host, "2001:db8::1".parse().unwrap(), &flows).is_some());
        seg[12] = 0;
        assert!(restore_v6(&seg, host, host, &flows).is_none());
    }
}
