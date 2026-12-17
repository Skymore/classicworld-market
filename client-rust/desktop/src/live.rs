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
// Invoked by Packet Monitor only on unknown loopback SYNs. Require the
// socket owner to be both in the previous snapshot and still a game process.
fn loopback_owner(pids: &HashSet<u32>, a: std::net::SocketAddr, b: std::net::SocketAddr) -> bool {
    if !a.ip().is_loopback() || !b.ip().is_loopback() {
        return false;
    }
    let mut owners = HashMap::new();
    if read_owners(pids, &mut Vec::new(), &mut owners).is_err() {
        return false;
    }
    let Some(pid) = owners
        .get(&(a.ip(), a.port(), b.ip(), b.port()))
        .or_else(|| owners.get(&(b.ip(), b.port(), a.ip(), a.port())))
    else {
        return false;
    };
    game_pids().is_ok_and(|current| current.contains(pid))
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
    read_owners(pids, &mut Vec::new(), &mut HashMap::new())
}
fn read_owners(
    pids: &HashSet<u32>,
    buf: &mut Vec<u32>,
    by_pid: &mut HashMap<Flow, u32>,
) -> io::Result<HashSet<Flow>> {
    by_pid.clear();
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
                    let flow = (
                        r.to_canonical(),
                        u16::from_be(rp as u16),
                        l.to_canonical(),
                        u16::from_be(lp as u16),
                    );
                    result.insert(flow);
                    by_pid.insert(flow, pid);
                }
            }
            break;
        }
    }
    Ok(result)
}
#[derive(Default)]
struct Session {
    pid: u32,
    feed: Option<std::sync::Arc<crate::route::Feed>>,
    wire: Connection,
    pending_role: Option<resume::Role>,
    state: State,
    name: String,
}
impl Session {
    fn disconnect(&self, stats: &mut Stats, recorder: &mut crate::recording::Recorder, time: f64) {
        if let Some(feed) = &self.feed {
            feed.lock().unwrap().invalidate(&self.name);
        }
        if stats.disconnect(&self.state, time) {
            recorder.disconnect(time, &self.name);
        }
    }
}
pub(crate) mod resume;
fn assist<'a>(
    memory: &mut crate::memory::Memory,
    stats: &Stats,
    sessions: impl Iterator<Item = &'a mut Session>,
    t: f64,
) {
    if !stats.rules.enabled {
        return;
    }
    // Read-only observations have no input target. Track every current
    // character independently, ignoring the old stream during a reconnect.
    for session in sessions {
        let st = &mut session.state;
        if st.actor.is_some()
            && !st.retired(stats)
            && (0.0..=2.).contains(&(t - st.assist.last_frame))
        {
            memory.observe(stats, st, t);
        }
    }
}
fn health<'a>(
    summary: &mut String,
    stats: &Stats,
    sessions: impl Iterator<Item = &'a Session>,
    t: f64,
) {
    let mut hungry = 0;
    let mut low = false;
    for session in sessions {
        let st = &session.state;
        if st.retired(stats) || !(0.0..=15.).contains(&(t - st.assist.last_frame)) {
            continue;
        }
        hungry += st.hungry(t);
        low |= st
            .hp
            .is_some_and(|[hp, max]| hp > 0 && hp < st.assist.danger(max));
    }
    if hungry > 0 {
        summary.push_str(&format!("\r\n宠物饱食度低于 20，请喂食    {hungry} 只"));
    }
    if low && stats.rules.hp_warn {
        summary.push_str("\r\n低血量提醒    HP 低于当前地图的危险线");
    }
}
struct Sink<'a> {
    stats: &'a mut Stats,
    recorder: &'a mut crate::recording::Recorder,
    queue: &'a std::path::Path,
    extra: &'a std::path::Path,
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
            saved,
            failed,
        } = self;
        let feed = session.feed.clone();
        let route = feed.as_deref();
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
            if session.pending_role.is_some() {
                if let Event::Server(frame) = &event {
                    if let Some(old) = session.bind_role(stats, time, frame) {
                        recorder.resume_gap(time, &session.name, old);
                    }
                }
            }
            recorder.event(time, &session.name, &event);
            session.state.assist.last_frame = time;
            if stats.rules.enabled {
                let help = &mut session.state.assist;
                help.live = true;
                match &event {
                    Event::Client(Some(212), data) => help.keys.edit(data),
                    Event::Server(data) => help.keys.server(data),
                    _ => (),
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
                            tracker.enter(
                                &session.name,
                                session.state.location,
                                crate::business::market::is_channel_entry(&d),
                            )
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
                            tracker.shop_signal(&d);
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
// The recorder is opened with the capture. Stop immediately when disabled.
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
    feeds: Option<&crate::collector::Feeds>,
) -> Result<String> {
    let extra = queue.with_file_name("statistics");
    let mut source = Source::recovering();
    let mut monitor = cw_transport::monitor::Monitor::open().ok();
    if !source.available() && monitor.is_none() {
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
    let resume_file = (control.is_some() || feeds.is_some())
        .then(|| crate::home().map(|p| p.join("native-resume.dpapi")))
        .transpose()?;
    let mut checkpoint = resume_file
        .as_deref()
        .and_then(|path| resume::take(path, crate::now()));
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
    let mut recovery = crate::history::Recovery::new(&history, &extra);
    if feeds.is_some() {
        recovery.attach(&mut stats, crate::now())?;
        if let Some(restart) = recovery.restarted_at() {
            recorder.command(restart, "restart");
        }
    }
    let mut paused = false;
    let mut pids = HashSet::new();
    let mut owners = HashSet::new();
    let mut by_pid = HashMap::new();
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
            let snapshot =
                game_pids().and_then(|p| read_owners(&p, &mut table, &mut by_pid).map(|o| (p, o)));
            let checked = snapshot.is_ok();
            (pids, owners) = match snapshot {
                Ok(pair) => pair,
                Err(_) => {
                    table_errors += 1;
                    (HashSet::new(), HashSet::new())
                }
            };
            if let Some(m) = &monitor {
                m.watch_connections(&pids, loopback_owner);
            }
            filter(monitor.as_ref(), &owners);
            let receiving = source.available() || monitor.is_some();
            if let Some(feeds) = feeds {
                if receiving {
                    feeds.refresh(
                        &pids,
                        &owners
                            .iter()
                            .filter_map(|k| by_pid.get(k).copied())
                            .collect(),
                    );
                }
                feeds.source(receiving);
            }
            v6flows = owners.iter().filter(|k| k.0.is_ipv6()).copied().collect();
            // A transient TCP-table error on startup should not consume a
            // checkpoint before a valid ownership snapshot exists.
            if let Some(points) = checkpoint.take_if(|_| checked && receiving) {
                for (flow, mut session) in resume::restore(points, &pids, &by_pid, time) {
                    session.feed = feeds.map(|f| f.get(session.pid));
                    sessions.insert(flow, session);
                }
            }
            sessions.retain(|k, s| {
                // Losing a single owner-table query is not a TCP close.
                let mut keep = !checked || owners.contains(k) && by_pid.get(k) == Some(&s.pid);
                if keep {
                    if !receiving {
                        s.feed = None;
                    } else if s.feed.is_none() {
                        s.feed = feeds.map(|f| f.get(s.pid));
                    }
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
                    s.disconnect(&mut stats, &mut recorder, time);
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
            if let Some(feeds) = feeds {
                feeds.health(
                    !owners.is_empty(),
                    counts[0] > 0,
                    start.elapsed(),
                    sessions.values().any(|s| s.wire.decoding()),
                    stats.shops > 0,
                );
            }
            policy.apply(&mut stats, &mut recorder, time);
            reminders.clear();
            for s in sessions.values_mut() {
                reminders.extend(
                    s.state
                        .reminders(&stats, time, stats.rules.buff_warn_seconds),
                )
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
            health(&mut summary, &stats, sessions.values(), time);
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
            if recovery.errors() > 0 {
                summary += "\r\n恢复文件写入失败，请检查存储空间"
            }
            if recorder.failed {
                summary += "\r\n本机录像已停止，写入失败或队列过载"
            }
            stats.tick(time);
            display.render(&mut stats, time, &reminders, &mut summary);
            if !emit(summary.clone()) {
                break;
            }
            if control.is_some() && pids.len() == 1 {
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
        // A local SYN may have just been authorized on the callback thread.
        // Recheck ownership before decoding even inside the raw-source throttle.
        let from_monitor = packet.is_some();
        let may_refresh = from_monitor || now >= retry_at;
        let mut rediscover = |owners: &mut HashSet<Flow>, v6flows: &mut Vec<Flow>| -> bool {
            retry_at = now + Duration::from_millis(25);
            match read_owners(&pids, &mut table, &mut by_pid) {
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
            && (from_monitor || flags & 2 != 0 || (at < end && crate::wire::initial(&raw[at..end])))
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
        let Some(&pid) = by_pid.get(&k) else { continue };
        // A four-tuple can be reused by a different game after a quick reconnect.
        if sessions
            .get(&k)
            .is_some_and(|s| s.pid != pid || s.wire.replaced(client, seq, flags))
        {
            if let Some(old) = sessions.remove(&k) {
                old.disconnect(&mut stats, &mut recorder, time);
            }
        }
        counts[usize::from(client)] += 1;
        if flags & 4 != 0 {
            if let Some(removed) = sessions.remove(&k) {
                removed.disconnect(&mut stats, &mut recorder, time);
            }
            continue;
        }
        if sessions.len() >= 64 && !sessions.contains_key(&k) {
            continue;
        }
        let session = sessions.entry(k).or_insert_with(|| {
            serial += 1;
            Session {
                pid,
                feed: feeds.map(|f| f.get(pid)),
                name: format!("{time:.6}-{serial}"),
                ..Default::default()
            }
        });
        match session.wire.feed(client, seq, flags, &raw[at..end], time) {
            Err(_) => {
                errors += 1;
                if let Some(removed) = sessions.remove(&k) {
                    removed.disconnect(&mut stats, &mut recorder, time);
                }
            }
            Ok(events) => {
                Sink {
                    stats: &mut stats,
                    recorder: &mut recorder,
                    queue,
                    extra: &extra,
                    saved: &mut saved,
                    failed: &mut failed,
                }
                .apply(session, time, events);
            }
        }
        if flags & 1 != 0 {
            if let Some(removed) = sessions.remove(&k) {
                removed.disconnect(&mut stats, &mut recorder, time);
            }
        }
    }
    if let Some(path) = resume_file {
        let active = sessions.iter().filter_map(|(flow, session)| {
            if session.state.retired(&stats)
                || by_pid.get(flow) != Some(&session.pid)
                || !pids.contains(&session.pid)
            {
                return None;
            }
            Some((
                session.pid,
                *flow,
                session.wire.checkpoint()?,
                resume::Role::checkpoint(session, &stats),
            ))
        });
        let _ = resume::save(&path, active, crate::now());
    }
    let handoff = feeds.is_some_and(|f| f.handoff.load(std::sync::atomic::Ordering::Acquire));
    if stats.frames > 0 && !handoff {
        recorder.command(crate::now(), "end");
    }
    let ok = recorder.close();
    if handoff
        && recovery
            .handoff(&stats, crate::now(), &recorder.completed)
            .unwrap_or(false)
    {
        return Ok("已交接当前场次".into());
    }
    let mut text = finish(
        stats,
        history,
        recovery,
        failed,
        summary,
        &recorder.completed,
    )?;
    if !ok {
        text += "\r\n本机录像未完整保存，空间不足、写入失败或队列过载"
    }
    Ok(text)
}
fn finish(
    mut stats: Stats,
    history: std::path::PathBuf,
    mut recovery: crate::history::Recovery,
    mut failed: u64,
    mut summary: String,
    recordings: &[String],
) -> Result<String> {
    stats.control("end", crate::now());
    if stats.frames > 0 {
        let prices = crate::prices::Book::load();
        let path = crate::history::save(&history, &stats, &recovery.volumes(recordings))?;
        if recovery.flush(&stats).is_err() {
            failed += 1;
        }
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
    let queue = crate::sync::outbox()?;
    let extra = queue.with_file_name("statistics");
    let history = root.join("history");
    let mut recovery = crate::history::Recovery::new(&history, &extra);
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
            for (session, _) in sessions.values_mut() {
                buff.extend(
                    session
                        .state
                        .reminders(&stats, time, stats.rules.buff_warn_seconds),
                );
            }
            if cfg!(feature = "internal-tools") && !buff.is_empty() {
                summary += &format!("\r\n即将到期 Buff {buff:?}")
            }
            health(&mut summary, &stats, sessions.values().map(|s| &s.0), time);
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
                |_, (session, done): &mut (Session, std::sync::Arc<std::sync::atomic::AtomicBool>)| {
                    let closed = done.load(std::sync::atomic::Ordering::Acquire);
                    if closed && !session.name.is_empty() {
                        session.disconnect(&mut stats, &mut recorder, time);
                    }
                    !closed
                },
            );
            continue;
        };
        if sessions.len() >= 64 && !sessions.contains_key(&chunk.id) {
            sessions.retain(|_, (session, done)| {
                let keep = std::sync::Arc::strong_count(done) > 1;
                if !keep && !session.name.is_empty() {
                    session.disconnect(&mut stats, &mut recorder, time);
                }
                keep
            });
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
                saved: &mut saved,
                failed: &mut failed,
            }
            .apply(session, time, events),
            Err(_) => {
                errors += 1;
                session.disconnect(&mut stats, &mut recorder, time);
                session.name.clear();
                done.store(true, std::sync::atomic::Ordering::Release);
            }
        }
    }
    recorder.command(crate::now(), "end");
    let ok = recorder.close();
    drop(sessions);
    let result = finish(
        stats,
        history,
        recovery,
        failed,
        summary,
        &recorder.completed,
    );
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
        let save = || {
            resume::save(
                &temp,
                std::iter::once((42, flow, old.checkpoint().unwrap(), None)),
                1.,
            )
        };
        save()?;
        let mut damaged = std::fs::read(&temp)?;
        damaged[0] ^= 1;
        std::fs::write(&temp, damaged)?;
        assert!(resume::take(&temp, 2.).is_none());
        save()?;
        assert!(resume::take(&temp, 302.).is_none());
        for (pids, pid, count) in [
            (HashSet::from([7]), 42, 0),
            (HashSet::from([42]), 7, 0),
            (HashSet::from([42, 7]), 7, 0),
            (HashSet::from([42, 7]), 42, 1),
            (HashSet::from([42]), 42, 1),
        ] {
            save()?;
            let points = resume::take(&temp, 2.).unwrap();
            assert!(!temp.exists());
            assert_eq!(
                resume::restore(points, &pids, &HashMap::from([(flow, pid)]), 2.).len(),
                count
            );
        }
        save()?;
        let point = resume::take(&temp, 2.).unwrap();
        assert!(resume::restore(point, &HashSet::from([42]), &HashMap::new(), 2.).is_empty());
        let pids = HashSet::from([42, 7]);
        let other = (flow.0, flow.1, flow.2, flow.3 + 1);
        let owners = HashMap::from([(flow, 42), (other, 7)]);
        let save_all = || {
            resume::save(
                &temp,
                owners
                    .iter()
                    .map(|(k, pid)| (*pid, *k, old.checkpoint().unwrap(), None)),
                1.,
            )
        };
        save_all()?;
        let sessions = resume::restore(resume::take(&temp, 2.).unwrap(), &pids, &owners, 2.);
        assert_eq!(sessions.len(), 2);
        assert_ne!(sessions[0].1.name, sessions[1].1.name);
        for (k, session) in sessions {
            assert_eq!(owners[&k], session.pid);
            assert!(session.state.actor.is_none());
            assert!(session.wire.checkpoint().is_none()); // unverified until fresh frame pair
        }
        save_all()?;
        let before = resume::take(&temp, 2.).unwrap();
        let swapped = HashMap::from([(flow, 7), (other, 42)]);
        assert!(resume::restore(before, &pids, &swapped, 2.).is_empty());
        save_all()?;
        let before = resume::take(&temp, 2.).unwrap();
        assert_eq!(
            resume::restore(before, &HashSet::from([7]), &owners, 2.).len(),
            1
        );
        save_all()?;
        let mut damaged = std::fs::read(&temp)?;
        damaged.pop();
        std::fs::write(&temp, damaged)?;
        assert!(resume::take(&temp, 2.).is_none());
        assert!(crate::identity::protect_bytes(&[0; 4097], true, b"test").is_err());
        assert!(crate::identity::protect_snapshot(&[0; 4097], true, b"").is_err());
        let sealed = crate::identity::protect_snapshot(&[42; 5000], true, b"snapshot-a")?;
        assert!(crate::identity::protect_snapshot(&sealed, false, b"snapshot-b").is_err());
        assert_eq!(
            crate::identity::protect_snapshot(&sealed, false, b"snapshot-a")?,
            vec![42; 5000]
        );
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
