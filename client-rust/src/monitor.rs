//! Optional Windows Packet Monitor v1 live session. Only our own session is
//! started/stopped. No ETL trace, global filters, persistent settings or files.
//! ABI from Microsoft Learn /windows/win32/pktmon/packetmonitor/.
use std::{
    collections::HashSet,
    ffi::c_void,
    net::SocketAddr,
    ptr::null_mut,
    sync::{
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{Foundation::FreeLibrary, System::LibraryLoader::*};
type H = *mut c_void;
type Hr = i32;
type Close = unsafe extern "system" fn(H) -> Hr;
type Active = unsafe extern "system" fn(H, u8) -> Hr;
type Pair = unsafe extern "system" fn(H, H) -> Hr;
type Init = unsafe extern "system" fn(u32, H, *mut H) -> Hr;
type Create = unsafe extern "system" fn(H, *const u16, *mut H) -> Hr;
type Stream = unsafe extern "system" fn(H, *const Config, *mut H) -> Hr;
type Sources = unsafe extern "system" fn(H, u32, u8, usize, *mut usize, H) -> Hr;
#[repr(C)]
struct Config {
    context: usize,
    event: usize,
    callback: unsafe extern "system" fn(usize, *const Descriptor),
    buffers: u16,
    truncate: u16,
}
#[repr(C)]
struct Descriptor {
    data: *const u8,
    size: u32,
    meta: u32,
    offset: u32,
    len: u32,
    missed_write: u32,
    missed_read: u32,
}
type Endpoints = (SocketAddr, SocketAddr);
type Lookup = fn(&HashSet<u32>, SocketAddr, SocketAddr) -> bool;
struct Loopback {
    pids: Arc<HashSet<u32>>,
    lookup: Lookup,
    since: Instant,
    attempts: u8,
}
impl Loopback {
    fn permit(&mut self, now: Instant) -> bool {
        // Bound the number of synchronous table queries on busy hosts.
        if now.duration_since(self.since) >= Duration::from_millis(100) {
            self.since = now;
            self.attempts = 0;
        }
        if self.attempts >= 8 {
            return false;
        }
        self.attempts += 1;
        true
    }
}
struct Filter {
    id: usize,
    flows: HashSet<Endpoints>,
    sender: SyncSender<Vec<u8>>,
    discover: bool,
    loopback: Option<Loopback>,
    changed: bool,
    dropped: u64,
    probe: Option<[bool; 2]>,
    marker_types: [Option<u16>; 2],
}
static FILTER: Mutex<Option<Filter>> = Mutex::new(None);
static SERIAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
// PacketMonitor's PACKETMONITOR_STREAM_METADATA begins with a u64
// packet group, three u16 fields and the u16 PKTMON_PACKET_TYPE.
const ETHERNET: u16 = 1;
const WIFI: u16 = 2;
const IP: u16 = 3;
fn packet_type(data: &[u8], offset: usize, packet: std::ops::Range<usize>) -> Option<u16> {
    let end = offset.checked_add(16)?;
    if packet.start < end && offset < packet.end {
        return None;
    }
    Some(u16::from_le_bytes(data.get(end - 2..end)?.try_into().ok()?))
}

fn canonical(a: SocketAddr) -> SocketAddr {
    // A transport header never carries an IPv6 flow label or scope id.
    SocketAddr::new(a.ip().to_canonical(), a.port())
}

fn tcp(raw: &[u8]) -> Option<(&[u8], Endpoints, bool)> {
    let (a, p, b, q, _, flags, _, end) = crate::ip::tcp_view(raw)?;
    Some((
        &raw[..end],
        (
            SocketAddr::new(a.to_canonical(), p),
            SocketAddr::new(b.to_canonical(), q),
        ),
        flags & 2 != 0,
    ))
}

// Ethernet and SNAP share an EtherType followed by optional 802.1Q/QinQ
// tags. Never scan arbitrary offsets or treat an inner tunnel as our flow.
fn link_ip(mut header: &[u8]) -> Option<&[u8]> {
    for _ in 0..=2 {
        match header.get(..2)? {
            [0x81, 0] | [0x88, 0xa8] => header = header.get(4..)?,
            [8, 0] if header.get(2)? >> 4 == 4 => return Some(&header[2..]),
            [0x86, 0xdd] if header.get(2)? >> 4 == 6 => return Some(&header[2..]),
            _ => return None,
        }
    }
    None
}

fn wifi_ip(frame: &[u8]) -> Option<&[u8]> {
    // 802.11 Data or QoS Data, LLC/SNAP, no encryption, fragments or A-MSDU.
    // Other subtypes and protected payloads must never be interpreted as IP.
    let [subtype @ (0x08 | 0x88), flags, ..] = frame else {
        return None;
    };
    if flags & 0x44 != 0 || frame.get(22)? & 15 != 0 {
        return None;
    }
    let mut at = if flags & 3 == 3 { 30 } else { 24 };
    if *subtype == 0x88 {
        if frame.get(at)? & 0x80 != 0 {
            return None;
        }
        at += if flags & 0x80 != 0 { 6 } else { 2 };
    }
    link_ip(frame.get(at..)?.strip_prefix(&[0xaa, 0xaa, 3, 0, 0, 0])?)
}

fn view_as(d: &[u8], kind: Option<u16>) -> Option<(&[u8], Endpoints, bool)> {
    match kind {
        Some(WIFI) => return tcp(wifi_ip(d)?),
        Some(ETHERNET) => return tcp(link_ip(d.get(12..)?)?),
        Some(IP | 0) | None => (),
        // Transport-only captures do not contain both endpoint addresses.
        // A TCP port coincidence alone cannot prove ownership.
        _ => return None,
    }
    tcp(d).or_else(|| {
        let raw = d.get(4..)?;
        match (&d[..4], raw.first()? >> 4) {
            ([2, 0, 0, 0], 4) | ([23, 0, 0, 0], 6) => tcp(raw),
            _ if kind != Some(IP) => tcp(link_ip(d.get(12..)?)?),
            _ => None,
        }
    })
}
unsafe extern "system" fn callback(id: usize, p: *const Descriptor) {
    // SAFETY: the OS provides a descriptor and its backing data for the
    // duration of this callback only. Retain only owned, authorized TCP flows.
    let Some(d) = p.as_ref() else { return };
    if d.data.is_null()
        || d.len > 9000
        || d.len < 40
        || d.offset.checked_add(d.len).is_none_or(|end| end > d.size)
    {
        return;
    }
    let data = std::slice::from_raw_parts(d.data, d.size as usize);
    let packet = d.offset as usize..(d.offset + d.len) as usize;
    let kind = packet_type(data, d.meta as usize, packet.clone());
    ingest_as(&FILTER, id, &data[packet], kind);
}

#[cfg(test)]
fn ingest(slot: &Mutex<Option<Filter>>, id: usize, bytes: &[u8]) {
    ingest_as(slot, id, bytes, None);
}

fn ingest_as(slot: &Mutex<Option<Filter>>, id: usize, bytes: &[u8], kind: Option<u16>) {
    let Ok(mut lock) = slot.try_lock() else {
        return;
    };
    let Some(f) = lock
        .as_mut()
        .filter(|f| f.id == id && (f.discover || !f.flows.is_empty()))
    else {
        return;
    };
    if let Some(seen) = &mut f.probe {
        // Self-test only: detect the two constant loopback markers before
        // parsing link/IP headers. Never export or cache any bytes here.
        if let Some(&(a, b)) = f.flows.iter().next() {
            for (i, (src, dst, marker)) in [
                (a, b, b"cw-local-client-test"),
                (b, a, b"cw-local-server-test"),
            ]
            .iter()
            .enumerate()
            {
                if !seen[i] && test_marker(bytes, src.port(), dst.port(), *marker) {
                    seen[i] = true;
                    f.marker_types[i] = kind
                }
            }
        }
    }
    let Some((raw, (a, b), syn)) = view_as(bytes, kind) else {
        return;
    };
    // One to three confirmed flows are common for a game client. Scanning
    // the first small table is cheaper than hashing both directions. Bound by
    // capacity rather than length: iteration also visits empty buckets.
    let known = if f.flows.capacity() <= 3 {
        f.flows
            .iter()
            .any(|&(src, dst)| (a == src && b == dst) || (b == src && a == dst))
    } else {
        f.flows.contains(&(a, b)) || f.flows.contains(&(b, a))
    };
    if !known && syn && f.discover {
        // A local proxy can finish its handshake before the polling thread
        // wakes. Only a SYN on loopback may prompt a synchronous PID lookup.
        // Do not save any unowned addresses, bytes or lookup results.
        f.changed = true;
        if !a.ip().is_loopback() || !b.ip().is_loopback() {
            return;
        }
        let Some(check) = &mut f.loopback else {
            return;
        };
        if !check.permit(Instant::now()) {
            return;
        }
        let pids = Arc::clone(&check.pids);
        let lookup = check.lookup;
        drop(lock);
        // No lock held across a system call or application callback.
        if !std::panic::catch_unwind(|| lookup(&pids, a, b)).unwrap_or(false) {
            return;
        }
        let Ok(mut guard) = slot.try_lock() else {
            return;
        };
        let Some(current) = guard.as_mut().filter(|g| {
            g.id == id
                && g.loopback
                    .as_ref()
                    .is_some_and(|v| Arc::ptr_eq(&v.pids, &pids))
        }) else {
            return;
        };
        if current.flows.len() >= 64 {
            return;
        }
        current.flows.insert((a, b));
        current.changed = true;
        current.send(raw);
    } else if known {
        f.send(raw);
    }
}

impl Filter {
    fn send(&mut self, raw: &[u8]) {
        if self.sender.try_send(raw.to_vec()).is_err() {
            self.dropped = self.dropped.saturating_add(1);
        }
    }
    fn watch(&mut self, pids: &HashSet<u32>, lookup: Lookup) {
        self.discover = !pids.is_empty();
        if !self.discover {
            self.changed = false;
            self.loopback = None;
            self.flows.clear();
        } else if !self
            .loopback
            .as_ref()
            .is_some_and(|w| w.pids.as_ref() == pids)
        {
            self.flows.clear();
            self.loopback = Some(Loopback {
                pids: Arc::new(pids.clone()),
                lookup,
                since: Instant::now(),
                attempts: 0,
            });
        }
    }
}
fn test_marker(bytes: &[u8], src: u16, dst: u16, marker: &[u8]) -> bool {
    if !bytes.ends_with(marker) {
        return false;
    }
    let end = bytes.len() - marker.len();
    (20..=60).step_by(4).any(|size| {
        if size > end {
            return false;
        }
        let t = &bytes[end - size..end];
        t[..2] == src.to_be_bytes()
            && t[2..4] == dst.to_be_bytes()
            && usize::from(t[12] >> 4) * 4 == size
    })
}
pub struct Monitor {
    lib: H,
    handle: H,
    session: H,
    stream: H,
    id: usize,
    active: Active,
    stop: Close,
    close: Close,
    uninit: Close,
    rx: Receiver<Vec<u8>>,
}
fn checked(name: &str, rc: Hr) -> Result<(), String> {
    if rc >= 0 {
        Ok(())
    } else {
        Err(format!("{name} 0x{rc:08x}"))
    }
}
impl Monitor {
    pub fn set(&self, flows: HashSet<Endpoints>) {
        if let Ok(mut g) = FILTER.lock() {
            if let Some(f) = g.as_mut().filter(|f| f.id == self.id) {
                f.probe = None;
                f.flows = if flows
                    .iter()
                    .all(|&(a, b)| (canonical(a), canonical(b)) == (a, b))
                {
                    flows
                } else {
                    flows
                        .into_iter()
                        .map(|(a, b)| (canonical(a), canonical(b)))
                        .collect()
                }
            }
        }
    }
    pub fn probe_local(
        &self,
        client: &std::net::TcpStream,
        server: &std::net::TcpStream,
    ) -> std::io::Result<()> {
        let a = canonical(client.local_addr()?);
        let b = canonical(server.local_addr()?);
        if !a.ip().is_loopback()
            || a.ip() != b.ip()
            || canonical(client.peer_addr()?) != b
            || canonical(server.peer_addr()?) != a
        {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        if let Ok(mut g) = FILTER.lock() {
            if let Some(f) = g.as_mut().filter(|f| f.id == self.id) {
                f.flows = [(a, b)].into();
                f.marker_types = [None; 2];
                f.probe = Some([false; 2])
            }
        }
        Ok(())
    }
    pub fn probe_seen(&self) -> Option<[bool; 2]> {
        FILTER
            .lock()
            .ok()
            .and_then(|g| g.as_ref().filter(|f| f.id == self.id).and_then(|f| f.probe))
    }
    /// Only data-source type tags of the fixed, local TCP probe markers.
    pub fn probe_types(&self) -> Option<[Option<u16>; 2]> {
        FILTER.lock().ok().and_then(|g| {
            g.as_ref()
                .filter(|f| f.id == self.id && f.probe.is_some())
                .map(|f| f.marker_types)
        })
    }
    pub fn watch_connections(&self, pids: &HashSet<u32>, lookup: Lookup) {
        if let Ok(mut g) = FILTER.lock() {
            if let Some(f) = g.as_mut().filter(|f| f.id == self.id) {
                f.watch(pids, lookup);
            }
        }
    }
    pub fn dropped(&self) -> u64 {
        FILTER
            .lock()
            .ok()
            .and_then(|g| g.as_ref().filter(|f| f.id == self.id).map(|f| f.dropped))
            .unwrap_or_default()
    }
    pub fn take_change(&self) -> bool {
        FILTER
            .lock()
            .ok()
            .and_then(|mut g| {
                g.as_mut()
                    .filter(|f| f.id == self.id)
                    .map(|f| std::mem::take(&mut f.changed))
            })
            .unwrap_or(false)
    }
    pub fn recv(&self) -> Option<Vec<u8>> {
        self.rx.try_recv().ok()
    }
    pub fn open() -> Result<Self, String> {
        Self::open_with_sources(false).map(|(monitor, _, _)| monitor)
    }
    /// Only the local transport diagnostic requests duplicate component IDs.
    /// Keep production enumeration deduplicated to avoid extra traffic.
    pub fn probe_sources() -> Result<(Self, usize, usize), String> {
        Self::open_with_sources(true)
    }
    fn open_with_sources(hidden: bool) -> Result<(Self, usize, usize), String> {
        let id = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // SAFETY: resolve only documented API functions from System32. All
        // calls are synchronous except the callback which uses an integer
        // generation and a static filter, never a pointer to Rust stack state.
        unsafe {
            let name: Vec<u16> = "PktMonApi.dll\0".encode_utf16().collect();
            let lib = LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if lib.is_null() {
                return Err("PktMonApi unavailable".into());
            }
            macro_rules! api {
                ($n:literal,$t:ty) => {{
                    let Some(p) = GetProcAddress(lib, concat!("PacketMonitor", $n, "\0").as_ptr())
                    else {
                        FreeLibrary(lib);
                        return Err($n.into());
                    };
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, $t>(p)
                }};
            }
            let init = api!("Initialize", Init);
            let create = api!("CreateLiveSession", Create);
            let sources = api!("EnumDataSources", Sources);
            let add = api!("AddSingleDataSourceToSession", Pair);
            let stream = api!("CreateRealtimeStream", Stream);
            let attach = api!("AttachOutputToSession", Pair);
            let (tx, rx) = mpsc::sync_channel(2048);
            let mut m = Self {
                lib,
                handle: null_mut(),
                session: null_mut(),
                stream: null_mut(),
                id,
                active: api!("SetSessionActive", Active),
                stop: api!("CloseRealtimeStream", Close),
                close: api!("CloseSessionHandle", Close),
                uninit: api!("Uninitialize", Close),
                rx,
            };
            {
                let mut slot = FILTER.lock().map_err(|_| "filter unavailable")?;
                if slot.is_some() {
                    return Err("local session already open".into());
                }
                *slot = Some(Filter {
                    id,
                    flows: HashSet::new(),
                    sender: tx,
                    discover: false,
                    loopback: None,
                    changed: false,
                    dropped: 0,
                    probe: None,
                    marker_types: [None; 2],
                });
            }
            checked("initialize", init(0x10000, null_mut(), &mut m.handle))?;
            let name: Vec<_> = format!("ClassicWorldReadOnly-{}-{id}\0", std::process::id())
                .encode_utf16()
                .collect();
            checked("create", create(m.handle, name.as_ptr(), &mut m.session))?;
            let mut need = 0;
            let _ = sources(m.handle, 0, hidden.into(), 0, &mut need, null_mut());
            if !(8..=16_777_216).contains(&need) {
                return Err(format!("source buffer {need}"));
            }
            let mut list = vec![0usize; need.div_ceil(size_of::<usize>())];
            checked(
                "sources",
                sources(
                    m.handle,
                    0,
                    hidden.into(),
                    need,
                    &mut need,
                    list.as_mut_ptr().cast(),
                ),
            )?;
            let n = list[0] as u32 as usize;
            if n == 0 || n >= list.len() {
                return Err("invalid source list".into());
            }
            let mut count = 0;
            for &addr in &list[1..=n] {
                // The list embeds pointers to opaque specifications within this buffer.
                if addr < list.as_ptr() as usize || addr >= list.as_ptr_range().end as usize {
                    continue;
                }
                if add(m.session, addr as H) >= 0 {
                    count += 1
                }
            }
            if count == 0 {
                return Err("no usable data source".into());
            }
            let config = Config {
                context: id,
                event: 0,
                callback,
                buffers: 4,
                truncate: 9000,
            };
            checked("stream", stream(m.handle, &config, &mut m.stream))?;
            checked("attach", attach(m.session, m.stream))?;
            checked("activate", (m.active)(m.session, 1))?;
            Ok((m, n, count))
        }
    }
}
impl Drop for Monitor {
    fn drop(&mut self) {
        if let Ok(mut g) = FILTER.lock() {
            if g.as_ref().is_some_and(|f| f.id == self.id) {
                *g = None
            }
        }
        // SAFETY: only handles acquired by this instance, in reverse order.
        unsafe {
            if !self.session.is_null() {
                (self.active)(self.session, 0);
            }
            if !self.stream.is_null() {
                (self.stop)(self.stream);
            }
            if !self.session.is_null() {
                (self.close)(self.session);
            }
            if !self.handle.is_null() {
                (self.uninit)(self.handle);
            }
            FreeLibrary(self.lib);
        }
    }
}

#[test]
fn fast_loopback_syn_requires_live_owner_before_forwarding_any_bytes() {
    fn check(pids: &HashSet<u32>, a: SocketAddr, b: SocketAddr) -> bool {
        pids.contains(&77) && a.port() == 50 && b.port() == 51
    }
    for ipv6 in [false, true] {
        let (tx, rx) = mpsc::sync_channel(2);
        let mut f = Filter {
            id: 42,
            flows: HashSet::new(),
            sender: tx,
            discover: false,
            loopback: None,
            changed: false,
            dropped: 0,
            probe: None,
            marker_types: [None; 2],
        };
        f.watch(&[78].into(), check);
        let slot = Mutex::new(Some(f));
        let mut syn = if ipv6 {
            let mut ip = vec![0u8; 60];
            ip[0] = 0x60;
            ip[5] = 20;
            ip[6] = 6;
            ip[23] = 1;
            ip[39] = 1;
            ip
        } else {
            let mut ip = vec![0u8; 40];
            ip[0] = 0x45;
            ip[3] = 40;
            ip[9] = 6;
            ip[12..20].copy_from_slice(&[127, 0, 0, 1, 127, 0, 0, 1]);
            ip
        };
        let offset = syn.len() - 20;
        syn[offset..offset + 4].copy_from_slice(&[0, 50, 0, 51]);
        syn[offset + 12] = 0x50;
        syn[offset + 13] = 2;
        let mut data = syn.clone();
        data[offset..offset + 4].copy_from_slice(&[0, 51, 0, 50]);
        data[offset + 13] = 16;
        data.extend(b"hello");
        data[if ipv6 { 5 } else { 3 }] += 5;
        ingest(&slot, 42, &syn);
        ingest(&slot, 42, &data);
        assert!(rx.try_recv().is_err());
        {
            let mut guard = slot.lock().unwrap();
            let filter = guard.as_mut().unwrap();
            assert!(filter.flows.is_empty());
            assert!(filter.changed);
            filter.watch(&[77].into(), check);
            assert!(filter.changed); // refresh must not erase a pending signal
        }
        let mut remote = syn.clone();
        remote[if ipv6 { 8 } else { 12 }] = 10;
        ingest(&slot, 42, &remote);
        ingest(&slot, 42, &data);
        ingest(&slot, 41, &syn);
        assert!(rx.try_recv().is_err());
        ingest(&slot, 42, &syn);
        ingest(&slot, 42, &data);
        ingest(&slot, 42, &data);
        assert_eq!(rx.try_recv().unwrap(), syn);
        assert_eq!(rx.try_recv().unwrap(), data);
        {
            let mut guard = slot.lock().unwrap();
            let filter = guard.as_mut().unwrap();
            assert_eq!(filter.dropped, 1);
            filter.watch(&HashSet::new(), check);
            assert!(!filter.changed && filter.flows.is_empty());
        }
        ingest(&slot, 42, &data);
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn loopback_envelope_and_fixed_probe() {
    let mut v = vec![0u8; 84];
    v[0] = 23;
    v[4] = 0x60;
    v[9] = 40;
    v[10] = 6;
    v[27] = 1;
    v[43] = 1;
    v[44..48].copy_from_slice(&[0, 50, 0, 51]);
    v[56] = 0x50;
    v[64..].copy_from_slice(b"cw-local-server-test");
    assert_eq!(view_as(&v, None).unwrap().0.len(), 80);
    assert!(test_marker(&v, 50, 51, b"cw-local-server-test"));
    assert!(!test_marker(&v, 51, 50, b"cw-local-server-test"));
    v[0] = 2;
    assert!(view_as(&v, None).is_none());
    for end in 0..v.len() {
        assert!(view_as(&v[..end], None).is_none())
    }
}

#[test]
fn metadata_controls_frame_type_and_never_interprets_port_only_data() {
    let mut raw = [0u8; 120];
    raw[14..16].copy_from_slice(&WIFI.to_le_bytes());
    assert_eq!(packet_type(&raw, 0, 48..120), Some(WIFI));
    assert_eq!(packet_type(&raw, 0, 0..80), None);
    assert_eq!(packet_type(&raw, 111, 0..80), None);
    assert_eq!(packet_type(&raw, usize::MAX, 0..80), None);
    assert_eq!(
        canonical("[::ffff:127.0.0.1]:18000".parse().unwrap()),
        "127.0.0.1:18000".parse().unwrap()
    );
}

#[test]
fn ipv6_on_wifi_qos_and_tagged_virtual_adapters() {
    let mut raw = vec![0u8; 60];
    raw[0] = 0x60;
    raw[5] = 20;
    raw[6] = 6;
    raw[23] = 1;
    raw[39] = 1;
    raw[40..44].copy_from_slice(&[0, 50, 0, 51]);
    raw[52] = 0x50;
    let expected = view_as(&raw, Some(IP)).unwrap();
    assert!(view_as(&raw, Some(5)).is_none());
    assert!(view_as(&raw, Some(6)).is_none());
    assert!(view_as(&raw, Some(WIFI)).is_none());
    for (sub, flags, at) in [(8, 0, 24), (0x88, 0, 26), (0x88, 0x83, 36)] {
        let mut frame = vec![0; at];
        frame[0] = sub;
        frame[1] = flags;
        frame.extend([0xaa, 0xaa, 3, 0, 0, 0, 0x86, 0xdd]);
        frame.extend(&raw);
        assert_eq!(view_as(&frame, Some(WIFI)), Some(expected));
        for n in 0..frame.len() {
            assert!(view_as(&frame[..n], Some(WIFI)).is_none());
        }
        for bad in [0x04, 0x40] {
            frame[1] = flags | bad;
            assert!(view_as(&frame, Some(WIFI)).is_none());
        }
        frame[1] = flags;
        frame[22] = 1;
        assert!(view_as(&frame, Some(WIFI)).is_none());
        frame[22] = 0;
        if sub == 0x88 {
            frame[if flags & 3 == 3 { 30 } else { 24 }] = 0x80;
            assert!(view_as(&frame, Some(WIFI)).is_none());
        }
    }
    for tags in [
        vec![],
        vec![0x81, 0, 0, 1],
        vec![0x88, 0xa8, 0, 1, 0x81, 0, 0, 3],
    ] {
        let mut frame = vec![0; 12];
        frame.extend(tags);
        let pos = frame.len();
        frame.extend([0x86, 0xdd]);
        frame.extend(&raw);
        assert_eq!(view_as(&frame, Some(ETHERNET)), Some(expected));
        assert_eq!(view_as(&frame, None), Some(expected));
        frame[pos..pos + 2].copy_from_slice(&[8, 0]);
        assert!(view_as(&frame, Some(ETHERNET)).is_none());
    }
}

#[test]
fn proxy_adapter_copies_only_the_preverified_flow_in_both_directions() {
    let client = canonical("[::ffff:127.0.0.1]:50011".parse().unwrap());
    let proxy = "127.0.0.1:17890".parse().unwrap();
    let (tx, rx) = mpsc::sync_channel(2);
    let slot = Mutex::new(Some(Filter {
        id: 13,
        flows: [(client, proxy)].into(),
        sender: tx,
        discover: false,
        loopback: None,
        changed: false,
        dropped: 0,
        probe: None,
        marker_types: [None; 2],
    }));
    for count in [1, 3, 4, 64] {
        {
            let mut state = slot.lock().unwrap();
            let filter = state.as_mut().unwrap();
            for n in 1..count {
                filter
                    .flows
                    .insert((SocketAddr::new(client.ip(), 30_000 + n), proxy));
            }
            assert_eq!(filter.flows.len(), usize::from(count));
        }
        for (src, dst) in [(client, proxy), (proxy, client)] {
            let mut raw = vec![0u8; 46];
            raw[0] = 0x45;
            raw[3] = 46;
            raw[9] = 6;
            raw[12..20].copy_from_slice(&[127, 0, 0, 1, 127, 0, 0, 1]);
            raw[20..22].copy_from_slice(&src.port().to_be_bytes());
            raw[22..24].copy_from_slice(&dst.port().to_be_bytes());
            raw[32] = 0x50;
            raw[33] = 0x18;
            raw[40..].copy_from_slice(b"marker");
            let mut vlan = vec![0; 12];
            vlan.extend([0x88, 0xa8, 0, 4, 0x81, 0, 0, 5, 8, 0]);
            let mut wifi = vec![0; 26];
            wifi[0] = 0x88;
            wifi.extend([0xaa, 0xaa, 3, 0, 0, 0, 8, 0]);
            for (kind, mut frame) in [(ETHERNET, vlan), (WIFI, wifi)] {
                let start = frame.len();
                frame.extend(&raw);
                frame[start + 19] = 2;
                ingest_as(&slot, 13, &frame, Some(kind));
                assert!(rx.try_recv().is_err());
                frame[start + 19] = 1;
                ingest_as(&slot, 13, &frame, Some(kind));
                assert_eq!(rx.try_recv().unwrap(), raw);
            }
        }
    }
}
