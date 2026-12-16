//! A single, bounded game-owned receive path. No injection, input or forwarding.
use crate::{
    business::{State, Stats},
    wire::{Connection, Event},
    Result,
};
use cw_transport::{
    ip::tcp_view,
    native::{restore_owned, EndpointFlow as Flow, Source},
};
use std::{
    collections::{HashMap, HashSet},
    io,
    mem::size_of,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, INVALID_HANDLE_VALUE},
    NetworkManagement::IpHelper::*,
    Networking::WinSock::{AF_INET, AF_INET6},
    System::Diagnostics::ToolHelp::*,
};
pub fn game_pids() -> io::Result<HashSet<u32>> {
    // SAFETY: initialized TOOLHELP buffer and owned snapshot closed after iteration.
    unsafe {
        let h = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut pids = HashSet::new();
        let mut ok = Process32FirstW(h, &mut e);
        while ok != 0 {
            let end = e
                .szExeFile
                .iter()
                .position(|x| *x == 0)
                .unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..end]).eq_ignore_ascii_case("MapleStory.exe")
            {
                pids.insert(e.th32ProcessID);
            }
            ok = Process32NextW(h, &mut e);
        }
        CloseHandle(h);
        Ok(pids)
    }
}
pub fn verified(
    local: std::net::SocketAddr,
    peer: std::net::SocketAddr,
    pids: &HashSet<u32>,
) -> io::Result<bool> {
    Ok(owned(pids)?.contains(&(
        local.ip().to_canonical(),
        local.port(),
        peer.ip().to_canonical(),
        peer.port(),
    )))
}
fn topology(owners: &HashSet<Flow>) -> [usize; 4] {
    let mut counts = [0; 4];
    for &(remote, _, _, _) in owners {
        let ip = remote.to_canonical();
        counts[2 * usize::from(ip.is_loopback()) + usize::from(ip.is_ipv6())] += 1;
    }
    counts
}
pub fn accelerator_status() -> Result<String> {
    let pids = game_pids()?;
    let owners = owned(&pids)?;
    let [v4, v6, loop4, loop6] = topology(&owners);
    Ok(
        serde_json::json!({"game_processes":pids.len(),"external_v4":v4,"external_v6":v6,
        "loopback_v4":loop4,"loopback_v6":loop6,"payload_verified":false})
        .to_string(),
    )
}
fn owned(pids: &HashSet<u32>) -> io::Result<HashSet<Flow>> {
    read_owners(pids, &mut Vec::new())
}
fn read_owners(pids: &HashSet<u32>, buf: &mut Vec<u32>) -> io::Result<HashSet<Flow>> {
    let mut result = HashSet::new();
    if pids.is_empty() {
        return Ok(result);
    }
    for family in [AF_INET, AF_INET6] {
        let mut cap = 16384u32.max((buf.len() * 4) as u32);
        for attempt in 0..4 {
            if cap > 16 * 1024 * 1024 {
                return Err(io::Error::other("TCP table too large"));
            }
            buf.resize(cap.div_ceil(4) as usize, 0);
            // SAFETY: the table and both row variants are DWORD-aligned POD.
            // Read only when the entire row fits in the returned allocation.
            let rc = unsafe {
                GetExtendedTcpTable(
                    buf.as_mut_ptr().cast(),
                    &mut cap,
                    0,
                    family.into(),
                    TCP_TABLE_OWNER_PID_CONNECTIONS,
                    0,
                )
            };
            if rc == ERROR_INSUFFICIENT_BUFFER {
                if attempt == 3 {
                    return Err(io::Error::other("TCP table kept changing"));
                }
                cap = cap.saturating_add(4096);
                continue;
            }
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            let count = buf[0] as usize;
            let stride = if family == AF_INET {
                size_of::<MIB_TCPROW_OWNER_PID>()
            } else {
                size_of::<MIB_TCP6ROW_OWNER_PID>()
            } / 4;
            if count > (buf.len() - 1) / stride {
                return Err(io::Error::other("TCP table incomplete"));
            }
            for chunk in buf[1..].chunks_exact(stride).take(count) {
                // SAFETY: DWORD chunk has exactly the OS row width selected above.
                let (pid, state, r, rp, l, lp) = unsafe {
                    if family == AF_INET {
                        let v = &*chunk.as_ptr().cast::<MIB_TCPROW_OWNER_PID>();
                        (
                            v.dwOwningPid,
                            v.dwState,
                            IpAddr::V4(Ipv4Addr::from(v.dwRemoteAddr.to_ne_bytes())),
                            v.dwRemotePort,
                            IpAddr::V4(Ipv4Addr::from(v.dwLocalAddr.to_ne_bytes())),
                            v.dwLocalPort,
                        )
                    } else {
                        let v = &*chunk.as_ptr().cast::<MIB_TCP6ROW_OWNER_PID>();
                        (
                            v.dwOwningPid,
                            v.dwState,
                            IpAddr::V6(Ipv6Addr::from(v.ucRemoteAddr)),
                            v.dwRemotePort,
                            IpAddr::V6(Ipv6Addr::from(v.ucLocalAddr)),
                            v.dwLocalPort,
                        )
                    }
                };
                if pids.contains(&pid) && (3..=5).contains(&state) {
                    result.insert((
                        r.to_canonical(),
                        u16::from_be(rp as u16),
                        l.to_canonical(),
                        u16::from_be(lp as u16),
                    ));
                }
            }
            break;
        }
    }
    Ok(result)
}
#[derive(Default)]
struct Session {
    wire: Connection,
    state: State,
    name: String,
}
// A single short-lived resume point for an idle update or a clean restart.
// The file lives outside all upload directories. Only its creating Windows
// user can unseal it. A fresh game connection or changed PID never inherits it.
const RESUME_SALT: &[u8] = b"OneBanana/native-resume/1";
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ResumePoint {
    saved: f64,
    owner: String,
    cursor: crate::wire::Cursor,
}
fn owner_key(pid: u32, flow: &Flow) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(format!("{pid}/{flow:?}")))
}
impl ResumePoint {
    fn save(
        path: &std::path::Path,
        pid: u32,
        flow: &Flow,
        cursor: crate::wire::Cursor,
        time: f64,
    ) -> Result<()> {
        use std::io::Write;
        let point = Self {
            saved: time,
            owner: owner_key(pid, flow),
            cursor,
        };
        let mut zip = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        serde_json::to_writer(&mut zip, &point)?;
        let encrypted = crate::identity::protect_bytes(&zip.finish()?, true, RESUME_SALT)?;
        if encrypted.len() > 4096 {
            return Err("恢复信息超限".into());
        }
        let mut output = std::fs::File::create_new(path)?;
        output.write_all(&encrypted)?;
        Ok(())
    }
    fn take(path: &std::path::Path, time: f64) -> Option<Self> {
        use std::io::Read;
        use std::os::windows::fs::MetadataExt;
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.file_attributes() & 0x400 != 0 {
            return None;
        }
        let mut data = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(4097)
            .read_to_end(&mut data)
            .ok()?;
        std::fs::remove_file(path).ok()?;
        let sealed = crate::identity::protect_bytes(&data, false, RESUME_SALT).ok()?;
        let mut decoded = Vec::new();
        flate2::read::ZlibDecoder::new(&sealed[..])
            .take(32769)
            .read_to_end(&mut decoded)
            .ok()?;
        if decoded.len() > 32768 {
            return None;
        }
        let point: Self = serde_json::from_slice(&decoded).ok()?;
        (0.0..=300.)
            .contains(&(time - point.saved))
            .then_some(point)
    }
    fn restore(
        self,
        pids: &HashSet<u32>,
        owners: &HashSet<Flow>,
        time: f64,
    ) -> Option<(Flow, Session)> {
        if pids.len() != 1 || !(0.0..=300.).contains(&(time - self.saved)) {
            return None;
        }
        let pid = *pids.iter().next()?;
        let flow = *owners
            .iter()
            .find(|flow| owner_key(pid, flow) == self.owner)?;
        Some((
            flow,
            Session {
                wire: Connection::resume(self.cursor)?,
                name: format!("resume-{time:.6}"),
                // No previous actor, map, action, keys, inventory or automation.
                ..Default::default()
            },
        ))
    }
}
fn assist<'a>(
    memory: &mut crate::memory::Memory,
    stats: &Stats,
    sessions: impl Iterator<Item = &'a mut Session>,
    t: f64,
) {
    if !stats.rules.enabled {
        return;
    }
    let mut eligible =
        sessions.filter(|s| s.state.actor.is_some() && t - s.state.assist.last_frame <= 2.);
    let Some(one) = eligible.next() else { return };
    if eligible.next().is_some() {
        return;
    }
    memory.observe(stats, &mut one.state, t);
    if !stats.rules.auto_potion && !stats.rules.auto_buff {
        return;
    }
    if let Some((_, scan)) = one.state.help(t, stats) {
        let _ = crate::assist::press(scan);
    }
}
struct Sink<'a> {
    stats: &'a mut Stats,
    recorder: &'a mut crate::recording::Recorder,
    queue: &'a std::path::Path,
    extra: &'a std::path::Path,
    route: Option<&'a crate::route::Feed>,
    saved: &'a mut u64,
    failed: &'a mut u64,
}
impl Sink<'_> {
    fn apply(self, session: &mut Session, time: f64, events: Vec<Event>) {
        let Self {
            stats,
            recorder,
            queue,
            extra,
            route,
            saved,
            failed,
        } = self;
        let mut gaps = session.wire.take_discontinuity().into_iter().peekable();
        let mut events = events.into_iter();
        for index in 0..=events.len() {
            while let Some((_, client_gap)) = gaps.next_if(|(at, _)| *at == index) {
                let server_gap = !client_gap;
                if server_gap {
                    session.state.server_gap();
                }
                if let Some(track) = route {
                    let mut tracker = track.lock().unwrap();
                    if tracker.matches(&session.name) {
                        if server_gap {
                            tracker.bag = serde_json::Value::Null;
                            tracker.listing = serde_json::Value::Null;
                        }
                        tracker.pos = None;
                        tracker.grounded = false;
                        tracker.idle = false;
                    }
                }
            }
            let Some(event) = events.next() else { break };
            recorder.event(time, &session.name, &event);
            session.state.assist.last_frame = time;
            if route.is_none() && stats.rules.enabled {
                let help = &mut session.state.assist;
                help.live = true;
                if stats.rules.auto_potion || stats.rules.auto_buff {
                    match &event {
                        Event::Client(Some(212), data) => help.keys.edit(data),
                        Event::Server(data) => help.keys.server(data),
                        _ => (),
                    }
                }
            }
            match event {
                Event::Client(i, d) => {
                    if let (Some(212), Some(track)) = (i, route) {
                        let mut tracker = track.lock().unwrap();
                        if tracker.matches(&session.name) {
                            tracker.keys.edit(&d)
                        }
                    }
                    if let (Some(20), Some(track)) = (i, route) {
                        track.lock().unwrap().position(&session.name, &d)
                    }
                    session.state.client(stats, time, i, &d)
                }
                Event::Server(d) => {
                    if let Some(payload) = session.state.server(stats, &session.name, time, &d) {
                        match crate::sync::enqueue(queue, &payload, time) {
                            Ok(()) => {
                                *saved += 1;
                                if let Some(track) = route {
                                    let mut tracker = track.lock().unwrap();
                                    if tracker.matches(&session.name) {
                                        tracker.listing = payload;
                                        tracker.shops += 1
                                    }
                                }
                            }
                            Err(_) => *failed += 1,
                        }
                    }
                    if let Some(track) = route {
                        let mut tracker = track.lock().unwrap();
                        if d.len() >= 2 && matches!(crate::business::short(&d, 0), 0x1a6 | 0x1a9) {
                            tracker.enter(&session.name, session.state.location)
                        }
                        if tracker.matches(&session.name) {
                            tracker.last = Some(Instant::now());
                            if d.len() >= 2
                                && matches!(
                                    crate::business::short(&d, 0),
                                    0x72 | 0x7e | 0x1a6 | 0x1a9 | 0x578 | 0x57b
                                )
                            {
                                tracker.bag = crate::details::holdings(&session.state);
                            }
                            if d.len() >= 2
                                && matches!(crate::business::short(&d, 0), 0x577 | 0x57a)
                            {
                                tracker.listing = serde_json::Value::Null;
                            }
                            tracker.keys.server(&d)
                        }
                    }
                    if let Some(event) = session.state.evidence.take() {
                        if crate::sync::enqueue_extra(extra, &event, time).is_err() {
                            *failed += 1;
                        }
                    }
                }
            }
        }
    }
}
// Follow live preferences without silently arming an input or recording
// permission that was absent (or subsequently disabled) at confirmation.
struct RuntimeRules(std::sync::Arc<crate::settings::Settings>);
impl RuntimeRules {
    fn apply(&mut self, stats: &mut Stats, recorder: &mut crate::recording::Recorder, t: f64) {
        let next = crate::settings::current();
        if std::sync::Arc::ptr_eq(&self.0, &next) && stats.rules.record_frames == recorder.active()
        {
            return;
        }
        let mut cfg = (*next).clone();
        if !cfg.enabled && stats.rules.enabled {
            stats.control("end", t)
        }
        if !cfg.enabled || !cfg.record_frames {
            recorder.stop(t)
        }
        cfg.record_frames = recorder.active();
        cfg.auto_buff &= cfg.enabled && stats.rules.auto_buff;
        cfg.auto_potion &= cfg.enabled && stats.rules.auto_potion;
        stats.rules = std::sync::Arc::new(cfg);
        self.0 = next;
    }
}
// Headerless IPv6 may arrive before the next connection table snapshot.
// Only retry discovery. restore_v6 still requires a unique owned tuple.
fn tcp_start(data: &[u8]) -> bool {
    if data.len() < 20 {
        return false;
    }
    let off = (data[12] >> 4) as usize * 4;
    (20..=data.len()).contains(&off) && (data[13] & 2 != 0 || crate::wire::initial(&data[off..]))
}
pub fn capture(
    seconds: u64,
    queue: &std::path::Path,
    mut emit: impl FnMut(String) -> bool,
    control: Option<std::sync::mpsc::Receiver<&'static str>>,
    route: Option<&crate::route::Feed>,
) -> Result<String> {
    let extra = queue.with_file_name("statistics");
    let mut source = Source::new()?;
    let (v4, v6, _) = source.counts();
    let mut monitor = cw_transport::monitor::Monitor::open().ok();
    if v4 + v6 == 0 && monitor.is_none() {
        return Err(format!("需要管理员权限。Winsock {}", source.last_error).into());
    }
    let filter = |monitor: Option<&cw_transport::monitor::Monitor>, owners: &HashSet<Flow>| {
        if let Some(m) = monitor {
            m.set(
                owners
                    .iter()
                    .map(|&(r, rp, l, lp)| {
                        (
                            std::net::SocketAddr::new(r, rp),
                            std::net::SocketAddr::new(l, lp),
                        )
                    })
                    .collect(),
            );
        }
    };
    let mut burst = 0;
    let mut sessions = HashMap::<Flow, Session>::new();
    let resume_file = (control.is_some() || route.is_some())
        .then(|| crate::home().map(|p| p.join("native-resume.dpapi")))
        .transpose()?;
    let mut checkpoint = resume_file
        .as_deref()
        .and_then(|path| ResumePoint::take(path, crate::now()));
    let mut stats = Stats::configured();
    let mut policy = RuntimeRules(stats.rules.clone());
    let mut display = crate::alerts::Display::new();
    let mut memory = crate::memory::Memory::load();
    let mut recorder = crate::recording::Recorder::start(
        crate::home()?.join("frames"),
        stats.rules.record_frames && stats.rules.enabled,
    )?;
    let start = Instant::now();
    let mut refresh = start;
    let mut notify = start;
    let history = crate::home()?.join("history");
    let mut recovery = crate::history::Recovery::new(&history);
    let mut paused = false;
    let mut pids = HashSet::new();
    let mut owners = HashSet::new();
    let mut table = Vec::new();
    let mut v6flows = Vec::new();
    let mut counts = [0u64; 2];
    let mut errors = 0;
    let mut reminders = vec![];
    let mut saved = 0;
    let mut failed = 0u64;
    let mut retry_at = start;
    let mut bindings = source.changes;
    let mut reopen = start + Duration::from_secs(if monitor.is_none() { 30 } else { 3 });
    let mut monitor_drops = 0u64;
    let mut table_errors = 0u64;
    let mut summary = String::new();
    let mut serial = 0u64;
    while start.elapsed() < Duration::from_secs(seconds) {
        let now = Instant::now();
        let time = crate::now();
        // Packet Monitor enumerates adapters only at session creation.
        // Reopen just this private session after raw bindings change.
        if now >= reopen && (bindings != source.changes || monitor.is_none()) {
            bindings = source.changes;
            if let Some(m) = monitor.take() {
                monitor_drops = monitor_drops.saturating_add(m.dropped())
            }
            monitor = cw_transport::monitor::Monitor::open().ok();
            reopen = now + Duration::from_secs(if monitor.is_none() { 30 } else { 3 });
            refresh = now;
        }
        if now >= retry_at && !pids.is_empty() && monitor.as_ref().is_some_and(|m| m.take_change())
        {
            refresh = now;
            retry_at = now + Duration::from_millis(25);
        }
        if now >= refresh {
            let snapshot = game_pids().and_then(|p| read_owners(&p, &mut table).map(|o| (p, o)));
            (pids, owners) = match snapshot {
                Ok(pair) => pair,
                Err(_) => {
                    table_errors += 1;
                    (HashSet::new(), HashSet::new())
                }
            };
            if route.is_some() && pids.len() != 1 {
                return Err("跨房需要唯一游戏进程".into());
            }
            if let Some(m) = &monitor {
                m.watch_connections(!pids.is_empty());
            }
            filter(monitor.as_ref(), &owners);
            if let Some(feed) = route {
                let mut tracker = feed.lock().unwrap();
                tracker.listening = true;
                tracker.connected = !owners.is_empty();
            }
            v6flows = owners.iter().filter(|k| k.0.is_ipv6()).copied().collect();
            if let Some((flow, session)) = checkpoint
                .take()
                .and_then(|p| p.restore(&pids, &owners, time))
            {
                sessions.insert(flow, session);
            }
            sessions.retain(|k, s| {
                let mut keep = owners.contains(k);
                if keep {
                    // Tick both directions even on idle sockets. A failed client
                    // copy never tears down the server stream or its ledger.
                    for client in [false, true] {
                        if !s.wire.gap_due(client, time) {
                            continue;
                        }
                        match s.wire.recover(client, time) {
                            Ok(events) => Sink {
                                stats: &mut stats,
                                recorder: &mut recorder,
                                queue,
                                extra: &extra,
                                route,
                                saved: &mut saved,
                                failed: &mut failed,
                            }
                            .apply(s, time, events),
                            Err(_) => {
                                errors += 1;
                                keep = false;
                                break;
                            }
                        }
                    }
                }
                if !keep {
                    if let Some(feed) = route {
                        feed.lock().unwrap().invalidate(&s.name);
                    }
                }
                keep
            });
            refresh = now + Duration::from_millis(if pids.is_empty() { 750 } else { 150 });
        }
        if let Some(rx) = &control {
            for command in rx.try_iter() {
                if command == "toggle" {
                    paused = !paused;
                } else {
                    paused = false;
                }
                recorder.command(time, command);
                stats.control(command, time);
                notify = now;
            }
        }
        recovery.poll(now, &stats, time);
        if now >= notify {
            policy.apply(&mut stats, &mut recorder, time);
            reminders.clear();
            for s in sessions.values_mut() {
                reminders.extend(s.state.reminders(time, stats.rules.buff_warn_seconds))
            }
            if cfg!(feature = "internal-tools") {
                summary=format!("系统补充源 {}    游戏进程 {}    TCP 连接 {}    上行 {}    下行 {}    解码中断 {}\r\n待上传店铺 {}    即将到期 Buff {:?}\r\n{}",if monitor.is_some(){"已连接"}else{"不可用"},pids.len(),owners.len(),counts[1],counts[0],errors,saved,reminders,stats.summary());
            } else {
                summary.clear();
            }
            display.book.rules = stats.rules.clone();
            crate::desktop::publish(
                &stats,
                &display.book,
                time,
                sessions.values().map(|s| &s.state),
            );
            let hungry: usize = sessions.values().map(|s| s.state.hungry(time)).sum();
            if hungry > 0 {
                summary += &format!("\r\n宠物饱食度低于 20，请喂食    {hungry} 只")
            }
            if cfg!(feature = "internal-tools") {
                let (ipv4, ipv6, _) = source.counts();
                summary += &format!(
                "\r\n地址绑定    IPv4 {ipv4}    IPv6 {ipv6}    失败 {}    队列写入失败 {failed}",
                source.failed
            );
                let drops =
                    monitor_drops.saturating_add(monitor.as_ref().map_or(0, |m| m.dropped()));
                if table_errors > 0 || drops > 0 {
                    summary += &format!(
                        "\r\n连接表读取失败 {table_errors} 次    补充源队列丢包 {drops} 个"
                    );
                }
                let [_, _, v4, v6] = topology(&owners);
                if v4 + v6 > 0 {
                    summary += &format!("\r\n本机代理或回环连接    IPv4 {v4}    IPv6 {v6}");
                    if v6 > 0 && !sessions.keys().any(|x| x.0.is_loopback() && x.0.is_ipv6()) {
                        summary += "    IPv6 仅确认连接，未确认载荷";
                    }
                }
            }
            if !owners.is_empty() && stats.frames == 0 && start.elapsed().as_secs() > 10 {
                summary += "\r\n尚未解出游戏握手。请在采集后重连。若使用本机代理，可在刷图设置中选择代理转接或画面识别。";
            }
            if paused {
                summary += "\r\n已请求暂停当前场次"
            }
            if stats.rules.hp_warn && stats.hp.is_some_and(|[hp, max]| hp > 0 && hp * 4 <= max) {
                summary += "\r\n低血量提醒    HP 不足 25%"
            }
            if recovery.errors() > 0 {
                summary += "\r\n恢复文件写入失败，请检查存储空间"
            }
            if recorder.failed {
                summary += "\r\n本机录像已停止，写入失败或队列过载"
            }
            stats.tick(time);
            if route.is_none() {
                display.render(&mut stats, time, &reminders, &mut summary)
            }
            if !emit(summary.clone()) {
                break;
            }
            if control.is_some() && route.is_none() && pids.len() == 1 {
                assist(&mut memory, &stats, sessions.values_mut(), time);
            }
            notify = now + Duration::from_millis(500);
        }
        // Drain the supplementary stream without starving raw sockets.
        let packet = if burst < 32 {
            monitor.as_ref().and_then(|m| m.recv())
        } else {
            None
        };
        let may_refresh = now >= retry_at;
        let mut rediscover = |owners: &mut HashSet<Flow>, v6flows: &mut Vec<Flow>| -> bool {
            retry_at = now + Duration::from_millis(25);
            match read_owners(&pids, &mut table) {
                Ok(found) => *owners = found,
                Err(_) => {
                    table_errors += 1;
                    refresh = now;
                    owners.clear();
                }
            }
            filter(monitor.as_ref(), owners);
            *v6flows = owners.iter().filter(|k| k.0.is_ipv6()).copied().collect();
            !owners.is_empty()
        };
        let raw = if let Some(raw) = packet {
            burst += 1;
            raw
        } else {
            let d = if burst >= 32 {
                source.try_poll()?
            } else {
                source.poll()?
            };
            burst = 0;
            let Some(d) = d else { continue };
            if pids.is_empty() {
                continue;
            }
            match (d.local, d.sender) {
                (IpAddr::V6(l), IpAddr::V6(r))
                    if !(d.data.len() >= 60
                        && d.data[0] >> 4 == 6
                        && usize::from(u16::from_be_bytes([d.data[4], d.data[5]])) + 40
                            == d.data.len()) =>
                {
                    match restore_owned(&d.data, l, r, v6flows.iter().copied()) {
                        Some(raw) => raw,
                        None if may_refresh
                            && tcp_start(&d.data)
                            && rediscover(&mut owners, &mut v6flows) =>
                        {
                            let Some(raw) = restore_owned(&d.data, l, r, v6flows.iter().copied())
                            else {
                                continue;
                            };
                            raw
                        }
                        None => continue,
                    }
                }
                _ => d.data,
            }
        };
        let Some((src, sp, dst, dp, seq, flags, at, end)) = tcp_view(&raw) else {
            continue;
        };
        let (src, dst) = (src.to_canonical(), dst.to_canonical());
        let direct = (src, sp, dst, dp);
        let reverse = (dst, dp, src, sp);
        if !owners.contains(&direct)
            && !owners.contains(&reverse)
            && may_refresh
            && (flags & 2 != 0 || (at < end && crate::wire::initial(&raw[at..end])))
            && !rediscover(&mut owners, &mut v6flows)
        {
            continue;
        }
        let (k, client) = if owners.contains(&direct) {
            (direct, false)
        } else if owners.contains(&reverse) {
            (reverse, true)
        } else {
            continue;
        };
        counts[usize::from(client)] += 1;
        if flags & 4 != 0 {
            if let Some(removed) = sessions.remove(&k) {
                if let Some(feed) = route {
                    feed.lock().unwrap().invalidate(&removed.name);
                }
            }
            continue;
        }
        if sessions.len() >= 64 && !sessions.contains_key(&k) {
            continue;
        }
        let session = sessions.entry(k).or_insert_with(|| {
            serial += 1;
            Session {
                name: format!("{time:.6}-{serial}"),
                ..Default::default()
            }
        });
        match session.wire.feed(client, seq, flags, &raw[at..end], time) {
            Err(_) => {
                errors += 1;
                if let Some(removed) = sessions.remove(&k) {
                    if let Some(feed) = route {
                        feed.lock().unwrap().invalidate(&removed.name);
                    }
                }
            }
            Ok(events) => {
                Sink {
                    stats: &mut stats,
                    recorder: &mut recorder,
                    queue,
                    extra: &extra,
                    route,
                    saved: &mut saved,
                    failed: &mut failed,
                }
                .apply(session, time, events);
            }
        }
        if flags & 1 != 0 {
            if let Some(removed) = sessions.remove(&k) {
                if let Some(feed) = route {
                    feed.lock().unwrap().invalidate(&removed.name);
                }
            }
        }
    }
    if let Some(path) = resume_file.filter(|_| pids.len() == 1) {
        if let Some((flow, _, cursor)) = sessions
            .iter()
            .filter_map(|(flow, s)| Some((flow, s.state.assist.last_frame, s.wire.checkpoint()?)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
        {
            let _ = ResumePoint::save(
                &path,
                *pids.iter().next().unwrap(),
                flow,
                cursor,
                crate::now(),
            );
        }
    }
    recorder.command(crate::now(), "end");
    let ok = recorder.close();
    let mut text = finish(stats, history, recovery, failed, summary, &extra)?;
    if !ok {
        text += "\r\n本机录像未完整保存，空间不足、写入失败或队列过载"
    }
    Ok(text)
}
fn finish(
    mut stats: Stats,
    history: std::path::PathBuf,
    recovery: crate::history::Recovery,
    mut failed: u64,
    mut summary: String,
    extra: &std::path::Path,
) -> Result<String> {
    stats.control("end", crate::now());
    if stats.frames > 0 {
        let prices = crate::prices::Book::load();
        for e in crate::evidence::uploads(&stats, &prices) {
            if crate::sync::enqueue_extra(extra, &e, crate::now()).is_err() {
                failed += 1
            }
        }
        let path = crate::history::save(&history, &stats)?;
        let errors = recovery.complete();
        summary = format!(
            "{}\r\n{}\r\n已保存摘要    {}\r\n入队失败 {failed} 条    恢复文件错误 {errors} 次",
            stats.summary(),
            prices.summary(&stats),
            path.display()
        );
    }
    Ok(summary)
}

pub const FORWARD_ONLY: &str = "已停止采集，仍在转发";
pub fn relay(
    config: crate::bridge::Config,
    control: std::sync::mpsc::Receiver<&'static str>,
    mut emit: impl FnMut(String) -> bool,
) -> Result<String> {
    let mut bridge = crate::bridge::Bridge::open(config)?;
    let root = crate::home()?;
    let queue = root.join("pending");
    let extra = root.join("statistics");
    let history = root.join("history");
    let mut recovery = crate::history::Recovery::new(&history);
    let mut stats = Stats::configured();
    let mut policy = RuntimeRules(stats.rules.clone());
    let mut display = crate::alerts::Display::new();
    let mut memory = crate::memory::Memory::load();
    let mut recorder = crate::recording::Recorder::start(
        crate::home()?.join("frames"),
        stats.rules.record_frames && stats.rules.enabled,
    )?;
    let (mut saved, mut failed, mut errors) = (0, 0, 0u64);
    let mut sessions =
        HashMap::<u64, (Session, std::sync::Arc<std::sync::atomic::AtomicBool>)>::new();
    let mut notify = Instant::now();
    let mut summary = String::new();
    let mut seen = [0u64; 2];
    loop {
        let time = crate::now();
        for cmd in control.try_iter() {
            recorder.command(time, cmd);
            stats.control(cmd, time)
        }
        if Instant::now() >= notify {
            policy.apply(&mut stats, &mut recorder, time);
            if cfg!(feature = "internal-tools") {
                summary = format!(
                    "{}    上行 / 下行字节 {} / {}    中断 {}\r\n{}",
                    bridge.summary(),
                    seen[1],
                    seen[0],
                    errors,
                    stats.summary()
                );
            } else {
                summary.clear();
            }
            let mut buff = Vec::new();
            let mut hungry = 0;
            for (session, _) in sessions.values_mut() {
                buff.extend(session.state.reminders(time, stats.rules.buff_warn_seconds));
                hungry += session.state.hungry(time);
            }
            if !buff.is_empty() {
                summary += &format!("\r\n即将到期 Buff {buff:?}")
            }
            if hungry > 0 {
                summary += &format!("\r\n宠物饱食度低于 20，请喂食    {hungry} 只")
            }
            if stats.rules.hp_warn && stats.hp.is_some_and(|[hp, max]| hp > 0 && hp * 4 <= max) {
                summary += "\r\n低血量提醒    HP 不足 25%"
            }
            if recovery.errors() > 0 {
                summary += "\r\n恢复文件写入失败，请检查存储空间"
            }
            if recorder.failed {
                summary += "\r\n本机录像已停止，写入失败或队列过载"
            }
            stats.tick(time);
            display.book.rules = stats.rules.clone();
            crate::desktop::publish(
                &stats,
                &display.book,
                time,
                sessions.values().map(|s| &s.0.state),
            );
            display.render(&mut stats, time, &buff, &mut summary);
            if !emit(summary.clone()) {
                bridge.stop();
                break;
            }
            {
                assist(
                    &mut memory,
                    &stats,
                    sessions.values_mut().map(|v| &mut v.0),
                    time,
                )
            }
            notify = Instant::now() + Duration::from_millis(400);
        }
        recovery.poll(Instant::now(), &stats, time);
        let Some(chunk) = bridge.poll()? else {
            sessions.retain(
                |_, (_, done): &mut (Session, std::sync::Arc<std::sync::atomic::AtomicBool>)| {
                    !done.load(std::sync::atomic::Ordering::Acquire)
                },
            );
            continue;
        };
        if sessions.len() >= 64 && !sessions.contains_key(&chunk.id) {
            sessions.retain(|_, (_, done)| std::sync::Arc::strong_count(done) > 1);
            if sessions.len() >= 64 {
                chunk.done.store(true, std::sync::atomic::Ordering::Release);
                errors += 1;
                continue;
            }
        }
        seen[usize::from(chunk.client)] += chunk.bytes.len() as u64;
        let (session, done) = sessions.entry(chunk.id).or_insert_with(|| {
            (
                Session {
                    name: format!("relay-{time:.6}-{}", chunk.id),
                    ..Default::default()
                },
                chunk.done,
            )
        });
        if session.name.is_empty() {
            continue;
        }
        match session.wire.ordered(chunk.client, &chunk.bytes, time) {
            Ok(events) => Sink {
                stats: &mut stats,
                recorder: &mut recorder,
                queue: &queue,
                extra: &extra,
                route: None,
                saved: &mut saved,
                failed: &mut failed,
            }
            .apply(session, time, events),
            Err(_) => {
                errors += 1;
                session.name.clear();
                done.store(true, std::sync::atomic::Ordering::Release);
            }
        }
    }
    recorder.command(crate::now(), "end");
    let ok = recorder.close();
    drop(sessions);
    let result = finish(stats, history, recovery, failed, summary, &extra);
    // Finalize at stop time, not when an idle accelerator finally disconnects.
    while bridge.active() > 0 {
        emit(format!(
            "{FORWARD_ONLY} {} 条连接。断开后自动结束。",
            bridge.active()
        ));
        std::thread::sleep(Duration::from_millis(250));
    }
    let mut text = result?;
    if !ok {
        text += "\r\n本机录像未完整保存，空间不足、写入失败或队列过载"
    }
    Ok(text)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sealed_resume_is_one_shot_fresh_and_bound_to_single_owner() -> Result<()> {
        let temp = std::env::temp_dir().join(format!(
            "cw-test-resume-{}-{}",
            std::process::id(),
            crate::now()
        ));
        let mut old = Connection::default();
        let mut greeting = vec![19, 0, 1, 0, 1, 0, 0, 0, 1, 0, 48];
        greeting.extend(b"abcdabcd00");
        old.feed(false, 23, 16, &greeting, 0.)?;
        let flow = (
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            123,
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            234,
        );
        let flows = HashSet::from([flow]);
        let save = || ResumePoint::save(&temp, 42, &flow, old.checkpoint().unwrap(), 1.);
        save()?;
        let mut damaged = std::fs::read(&temp)?;
        damaged[0] ^= 1;
        std::fs::write(&temp, damaged)?;
        assert!(ResumePoint::take(&temp, 2.).is_none());
        save()?;
        assert!(ResumePoint::take(&temp, 302.).is_none());
        for pids in [
            HashSet::from([7]),
            HashSet::from([42, 7]),
            HashSet::from([42]),
        ] {
            save()?;
            let point = ResumePoint::take(&temp, 2.).unwrap();
            assert!(!temp.exists());
            assert_eq!(
                point.restore(&pids, &flows, 2.).is_some(),
                pids == HashSet::from([42])
            );
        }
        save()?;
        let point = ResumePoint::take(&temp, 2.).unwrap();
        assert!(point
            .restore(&HashSet::from([42]), &HashSet::new(), 2.)
            .is_none());
        Ok(())
    }
    #[test]
    fn count_native_and_mapped_local_paths_without_addresses() {
        let src = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let flows = [
            "127.0.0.1",
            "::ffff:127.0.0.1",
            "::1",
            "192.0.2.1",
            "2001:db8::1",
        ]
        .map(|ip| (ip.parse().unwrap(), 1234, src, 5000));
        assert_eq!(topology(&flows.into()), [1, 1, 2, 1]);
    }
    #[test]
    fn raw_v6_discovery_only_on_syn_or_handshake() {
        let mut data = [0u8; 24];
        for end in 0..20 {
            assert!(!tcp_start(&data[..end]));
        }
        data[12] = 0x50;
        assert!(!tcp_start(&data[..20]));
        data[13] = 2;
        assert!(tcp_start(&data[..20]));
        data[13] = 16;
        data[20..].copy_from_slice(b"HTTP");
        assert!(tcp_start(&data));
        data[12] = 0x70;
        assert!(!tcp_start(&data));
    }
    #[test]
    fn owns_only_selected_pid_on_real_windows_sockets() {
        for host in ["127.0.0.1:0", "[::1]:0"] {
            let l = std::net::TcpListener::bind(host).unwrap();
            let c = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
            let (_s, _) = l.accept().unwrap();
            let (r, b) = (c.peer_addr().unwrap(), c.local_addr().unwrap());
            let key = (r.ip(), r.port(), b.ip(), b.port());
            assert!(owned(&[std::process::id()].into()).unwrap().contains(&key));
            assert!(!owned(&[0].into()).unwrap().contains(&key));
        }
    }
}
