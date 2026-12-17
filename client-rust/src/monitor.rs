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
}
static FILTER: Mutex<Option<Filter>> = Mutex::new(None);
static SERIAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
fn view(d: &[u8]) -> Option<(&[u8], Endpoints, bool)> {
    for at in [0, 4, 14, 18, 22] {
        let Some(raw) = d.get(at..) else { break };
        // A null loopback link uses a four-byte address family rather
        // than an Ethernet header. Validate both it and the IP version.
        if at == 4
            && !matches!(
                (&d[..4], raw.first().map(|v| v >> 4)),
                ([2, 0, 0, 0], Some(4)) | ([23, 0, 0, 0], Some(6))
            )
        {
            continue;
        }
        if at > 4 && !matches!(d[at - 2..at], [8, 0] | [0x86, 0xdd]) {
            continue;
        }
        if let Some((a, p, b, q, _, flags, _, end)) = crate::ip::tcp_view(raw) {
            return Some((
                &raw[..end],
                (
                    SocketAddr::new(a.to_canonical(), p),
                    SocketAddr::new(b.to_canonical(), q),
                ),
                flags & 2 != 0,
            ));
        }
    }
    None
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
    let bytes = std::slice::from_raw_parts(d.data.add(d.offset as usize), d.len as usize);
    ingest(&FILTER, id, bytes);
}

fn ingest(slot: &Mutex<Option<Filter>>, id: usize, bytes: &[u8]) {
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
                    seen[i] = true
                }
            }
        }
    }
    let Some((raw, (a, b), syn)) = view(bytes) else {
        return;
    };
    let known = f.flows.contains(&(a, b)) || f.flows.contains(&(b, a));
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
                f.flows = flows
            }
        }
    }
    pub fn probe_local(
        &self,
        client: &std::net::TcpStream,
        server: &std::net::TcpStream,
    ) -> std::io::Result<()> {
        let a = client.local_addr()?;
        let b = server.local_addr()?;
        if !a.ip().is_loopback()
            || a.ip() != b.ip()
            || client.peer_addr()? != b
            || server.peer_addr()? != a
        {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        if let Ok(mut g) = FILTER.lock() {
            if let Some(f) = g.as_mut().filter(|f| f.id == self.id) {
                f.flows = [(a, b)].into();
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
                });
            }
            checked("initialize", init(0x10000, null_mut(), &mut m.handle))?;
            let name: Vec<_> = format!("ClassicWorldReadOnly-{}-{id}\0", std::process::id())
                .encode_utf16()
                .collect();
            checked("create", create(m.handle, name.as_ptr(), &mut m.session))?;
            let mut need = 0;
            let _ = sources(m.handle, 0, 0, 0, &mut need, null_mut());
            if !(8..=16_777_216).contains(&need) {
                return Err(format!("source buffer {need}"));
            }
            let mut list = vec![0usize; need.div_ceil(size_of::<usize>())];
            checked(
                "sources",
                sources(m.handle, 0, 0, need, &mut need, list.as_mut_ptr().cast()),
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
            Ok(m)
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
    assert_eq!(view(&v).unwrap().0.len(), 80);
    assert!(test_marker(&v, 50, 51, b"cw-local-server-test"));
    assert!(!test_marker(&v, 51, 50, b"cw-local-server-test"));
    v[0] = 2;
    assert!(view(&v).is_none());
    for end in 0..v.len() {
        assert!(view(&v[..end]).is_none())
    }
}
