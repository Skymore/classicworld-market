//! Explicitly armed foreground-only scanner. No purchase controls. Detection
//! and decisions have no input side effects; the Win32 adapter is separate.
use crate::{
    scanner::{foreground, pixels},
    Result,
};
use market_core::reader::{channel::find_channel_menu, Rgba, Session};
use std::{
    io::Cursor,
    thread::sleep,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::ClientToScreen,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
type Point = (i32, i32);
macro_rules! asset {
    ($name:literal) => {
        include_bytes!(concat!(
            "../../../scanner/tools/market_bot_templates/",
            $name,
            ".png"
        ))
    };
}
struct Patch {
    w: usize,
    h: usize,
    rgb: Vec<[u8; 3]>,
    anchors: [usize; 4],
}
impl Patch {
    fn new(bytes: &[u8]) -> Result<Self> {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info()?;
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf)?;
        let (w, h) = (info.width as usize, info.height as usize);
        let channels = info.color_type.samples();
        if channels < 3 || w < 4 || h < 4 {
            return Err("模板格式错误".into());
        }
        let rgb: Vec<_> = buf[..info.buffer_size()]
            .chunks_exact(channels)
            .map(|b| [b[0], b[1], b[2]])
            .collect();
        let brightness = |i: usize| rgb[i].iter().map(|x| *x as i32).sum::<i32>();
        let anchors = [
            (0..w * h).min_by_key(|i| brightness(*i)).unwrap(),
            (0..w * h).max_by_key(|i| brightness(*i)).unwrap(),
            w * h / 2 + w / 2,
            w * h / 3,
        ];
        Ok(Self { w, h, rgb, anchors })
    }
    fn locate(&self, f: &Rgba) -> Vec<Point> {
        let mut out = vec![];
        if f.width < self.w || f.height < self.h {
            return out;
        }
        let offsets = self
            .anchors
            .map(|i| 4 * (i / self.w * f.width + i % self.w));
        for y in 0..=f.height - self.h {
            'candidate: for x in 0..=f.width - self.w {
                let start = (y * f.width + x) * 4;
                for (j, off) in offsets.iter().enumerate() {
                    let c = self.rgb[self.anchors[j]];
                    if (0..3).any(|k| f.data[start + off + k].abs_diff(c[k]) > 21) {
                        continue 'candidate;
                    }
                }
                let mut error = 0;
                for (i, c) in self.rgb.iter().enumerate() {
                    let p = start + (i / self.w * f.width + i % self.w) * 4;
                    error += (0..3)
                        .map(|k| usize::from(f.data[p + k].abs_diff(c[k])))
                        .sum::<usize>();
                    if error > self.rgb.len() * 3 * 9 {
                        continue 'candidate;
                    }
                }
                out.push(((x + self.w / 2) as i32, (y + self.h / 2) as i32));
                if out.len() >= 80 {
                    return out;
                }
            }
        }
        out
    }
}
struct Vision {
    coins: Vec<Patch>,
    leave: Patch,
}
fn close(a: Point, b: Point) -> bool {
    (a.0 - b.0).abs() < 25 && (a.1 - b.1).abs() < 26
}
impl Vision {
    fn new() -> Result<Self> {
        let images: [&[u8]; 7] = [
            asset!("coin_dialogue_1920"),
            asset!("coin_house_pink_1920"),
            asset!("coin_house_yellow_1920"),
            asset!("coin_house_beige_1920"),
            asset!("coin_house_beige_lower_1920"),
            asset!("coin_house_yellow_variant_1920"),
            asset!("coin_house_beige_visible_1920"),
        ];
        Ok(Self {
            coins: images.into_iter().map(Patch::new).collect::<Result<_>>()?,
            leave: Patch::new(asset!("leave_store_1920"))?,
        })
    }
    fn stalls(&self, f: &Rgba) -> Vec<Point> {
        let mut targets = vec![];
        for (i, pat) in self.coins.iter().enumerate() {
            for (ax, ay) in pat.locate(f) {
                let x = ax - pat.w as i32 / 2;
                let y = ay - pat.h as i32 / 2;
                if x + 160 >= f.width as i32 || y < 60 || ay > f.height as i32 - 95 {
                    continue;
                }
                let mut red = 0;
                for dy in 2..pat.h - 1 {
                    for dx in 105..160 {
                        let (r, g, b) = f.rgb((x + dx) as usize, y as usize + dy);
                        if r > 175
                            && g < 220
                            && r.saturating_sub(g) > 35
                            && r.saturating_sub(b) > 15
                        {
                            red += 1
                        }
                    }
                }
                if red >= 15 {
                    continue;
                }
                let p = if i == 0 {
                    (x + 75, y - 26)
                } else {
                    (ax + 65, ay - 28)
                };
                if !targets.iter().any(|t| close(*t, p)) {
                    targets.push(p)
                }
            }
        }
        targets.sort_unstable();
        targets
    }
}
fn menu(f: &Rgba) -> bool {
    // Same 8-connected colour test and crop as market_channel_vision.py
    // for the only supported client area (1920 x 1080).
    const X: usize = 1266;
    const Y: usize = 776;
    const W: usize = 1634 - X;
    const H: usize = 871 - Y;
    let mut mask = vec![false; W * H];
    for (i, v) in mask.iter_mut().enumerate() {
        let (r, g, b) = f.rgb(X + i % W, Y + i / W);
        *v = r < 100 && g > 115 && b > 155 && b - r > 75;
    }
    let mut found = false;
    let mut stack = Vec::new();
    for i in 0..mask.len() {
        if !std::mem::take(&mut mask[i]) {
            continue;
        }
        stack.push(i);
        let (mut left, mut top, mut right, mut bottom, mut area) = (W, H, 0, 0, 0);
        while let Some(j) = stack.pop() {
            let (x, y) = (j % W, j / W);
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
            area += 1;
            for ny in y.saturating_sub(1)..=(y + 1).min(H - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(W - 1) {
                    let k = ny * W + nx;
                    if std::mem::take(&mut mask[k]) {
                        stack.push(k)
                    }
                }
            }
        }
        let (w, h) = (right - left + 1, bottom - top + 1);
        if right + 1 < W
            && bottom + 1 < H
            && (1268..=1459).contains(&(X + left))
            && (778..=820).contains(&(Y + top))
            && (87..=172).contains(&w)
            && (18..=48).contains(&h)
            && area * 100 >= w * h * 35
        {
            if found {
                return false;
            }
            found = true;
        }
    }
    found
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Search,
    Opening(Point),
    Reading(Point),
    Closing(Point),
    Menu,
    Select,
    Confirm(u8, u8),
    Changing(u8),
    Verify(u8),
    Done,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Wait,
    Open(Point),
    Leave(Point),
    Scroll(Point),
    Key(u16),
    Done,
}
#[derive(Default)]
struct View {
    stalls: Vec<Point>,
    shop: bool,
    leave: Option<Point>,
    saved: bool,
    scroll: Option<Point>,
    menu: bool,
    channel: Option<(u8, Option<u8>, usize)>,
    room: Option<u8>,
}
struct Plan {
    phase: Phase,
    seen: Vec<Point>,
    candidate: Option<Point>,
    quiet: u8,
    cycle: bool,
    scrolls: u8,
    room: Option<u8>,
}
impl Plan {
    fn new(cycle: bool) -> Self {
        Self {
            phase: Phase::Search,
            seen: vec![],
            candidate: None,
            quiet: 0,
            cycle,
            scrolls: 0,
            room: None,
        }
    }
    fn decide(&mut self, v: View) -> Result<Action> {
        use Phase::*;
        match self.phase {
            Search => {
                if v.shop || v.menu || v.channel.is_some() || v.leave.is_some() {
                    return Err("请先关闭商店或菜单".into());
                }
                let Some(room) = v.room.filter(|x| (1..=22).contains(x)) else {
                    return Ok(Action::Wait);
                };
                if self.room.is_some_and(|r| r != room) {
                    return Err("房间已改变".into());
                }
                self.room = Some(room);
                if let Some(t) = v
                    .stalls
                    .into_iter()
                    .find(|t| !self.seen.iter().any(|s| close(*s, *t)))
                {
                    self.quiet = 0;
                    if self.candidate.replace(t).is_some_and(|p| close(t, p)) {
                        self.phase = Opening(t);
                        self.candidate = None;
                        return Ok(Action::Open(t));
                    }
                } else {
                    self.candidate = None;
                    self.quiet += 1;
                    if self.quiet >= 3 {
                        if self.cycle && !self.seen.is_empty() {
                            self.phase = Menu;
                            return Ok(Action::Key(VK_ESCAPE));
                        }
                        self.phase = Done;
                        return Ok(Action::Done);
                    }
                }
            }
            Opening(p) if v.shop => {
                self.phase = Reading(p);
                self.scrolls = 0;
            }
            Reading(p) => {
                if !v.shop {
                    return Err("商店意外关闭".into());
                }
                if let (true, Some(button)) = (v.saved, v.leave) {
                    self.phase = Closing(p);
                    return Ok(Action::Leave(button));
                }
                if let Some(at) = v.scroll {
                    if self.scrolls >= 12 {
                        return Err("商品列表末端未确认".into());
                    }
                    self.scrolls += 1;
                    return Ok(Action::Scroll(at));
                }
            }
            Closing(p) if !v.shop && v.leave.is_none() => {
                self.seen.push(p);
                self.phase = Search;
            }
            Menu | Select | Confirm(_, _) | Changing(_) | Verify(_)
                if v.shop
                    || v.leave.is_some()
                    || v.room.is_some_and(|room| Some(room) != self.room) =>
            {
                return Err("切换频道时画面发生变化".into())
            }
            Menu if v.menu && v.channel.is_none() => {
                self.phase = Select;
                return Ok(Action::Key(VK_RETURN));
            }
            Select => {
                if let Some((ch, None, n)) = v.channel {
                    if usize::from(ch) >= n || ch == u8::MAX {
                        return Err("已经是最后一个频道".into());
                    }
                    self.phase = Confirm(ch, ch + 1);
                    return Ok(Action::Key(VK_RIGHT));
                }
            }
            Confirm(old, target)
                if v.channel
                    .is_some_and(|(ch, pick, _)| ch == old && pick == Some(target)) =>
            {
                self.phase = Changing(target);
                return Ok(Action::Key(VK_RETURN));
            }
            Changing(target) if v.channel.is_none() && v.room == self.room => {
                self.quiet += 1;
                if self.quiet >= 7 {
                    self.phase = Verify(target);
                    return Ok(Action::Key(VK_ESCAPE));
                }
            }
            Verify(target) if v.menu && v.channel.is_none() => {
                self.phase = Confirm(0, target);
                return Ok(Action::Key(VK_RETURN));
            }
            Confirm(0, target)
                if v.channel
                    .is_some_and(|(c, p, _)| c == target && p.is_none()) =>
            {
                self.cycle = false;
                self.seen.clear();
                self.quiet = 0;
                self.phase = Search;
                return Ok(Action::Key(VK_ESCAPE));
            }
            Done => return Ok(Action::Done),
            _ => {}
        }
        Ok(Action::Wait)
    }
}

struct Window {
    hwnd: HWND,
    origin: POINT,
}
impl Window {
    fn current() -> Result<Self> {
        let hwnd = foreground()?;
        let mut origin = POINT { x: 0, y: 0 };
        unsafe {
            if ClientToScreen(hwnd, &mut origin) == 0 {
                return Err("窗口不可用".into());
            }
        }
        Ok(Self { hwnd, origin })
    }
    fn check(&self) -> Result<()> {
        let w = Self::current()?;
        let mut rect = unsafe { std::mem::zeroed() };
        if w.hwnd != self.hwnd
            || w.origin.x != self.origin.x
            || w.origin.y != self.origin.y
            || unsafe {
                GetClientRect(w.hwnd, &mut rect) == 0 || GetAsyncKeyState(VK_F12.into()) < 0
            }
            || rect.right != 1920
            || rect.bottom != 1080
        {
            return Err("已停止。窗口变化或按下 F12".into());
        }
        Ok(())
    }
    // Post only to the explicitly armed game window. Do not move the system
    // pointer or send input to whichever program happens to have focus later.
    fn act(&self, a: Action) -> Result<()> {
        self.check()?;
        let post = |msg, key, pos| -> Result<()> {
            if unsafe { PostMessageW(self.hwnd, msg, key, pos) } == 0 {
                Err("窗口未接受操作".into())
            } else {
                Ok(())
            }
        };
        match a {
            Action::Key(v) => {
                let scan = unsafe { MapVirtualKeyW(v.into(), MAPVK_VK_TO_VSC) } as isize;
                let param = 1
                    | (scan << 16)
                    | if matches!(v, VK_RIGHT | VK_LEFT | VK_UP) {
                        1 << 24
                    } else {
                        0
                    };
                post(WM_KEYDOWN, v.into(), param)?;
                sleep(Duration::from_millis(48));
                post(WM_KEYUP, v.into(), param | 0xc0000000)?;
            }
            Action::Open((x, y)) | Action::Leave((x, y)) | Action::Scroll((x, y)) => {
                if !(1..1919).contains(&x) || !(1..1079).contains(&y) {
                    return Err("坐标越界".into());
                }
                let pt = POINT {
                    x: x + self.origin.x,
                    y: y + self.origin.y,
                };
                let pos = x as isize | ((y as isize) << 16);
                if unsafe { WindowFromPoint(pt) } != self.hwnd {
                    return Err("目标被遮挡".into());
                }
                post(WM_MOUSEMOVE, 0, pos)?;
                if matches!(a, Action::Scroll(_)) {
                    post(
                        WM_MOUSEWHEEL,
                        ((-120i16) as u16 as usize) << 16,
                        (pt.x as u16 as isize) | ((pt.y as u16 as isize) << 16),
                    )?;
                } else {
                    for i in 0..if matches!(a, Action::Open(_)) { 2 } else { 1 } {
                        sleep(Duration::from_millis(if i == 0 { 50 } else { 80 }));
                        self.check()?;
                        if unsafe { WindowFromPoint(pt) } != self.hwnd {
                            return Err("目标被遮挡".into());
                        }
                        post(WM_LBUTTONDOWN, 1, pos)?;
                        sleep(Duration::from_millis(50));
                        post(WM_LBUTTONUP, 0, pos)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}
pub fn run(cycle: bool, mut send: impl FnMut(String) -> bool) -> Result<String> {
    scan(cycle, &mut send, None)
}
pub fn tour(mut send: impl FnMut(String) -> bool) -> Result<String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let tracking = crate::route::Feed::default();
    let finished = AtomicBool::new(false);
    let queue = crate::home()?.join("pending");
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let r = crate::live::capture(
                3600,
                &queue,
                |_| !finished.load(Ordering::Acquire),
                None,
                Some(&tracking),
            );
            tracking.lock().unwrap().fault = true;
            r
        });
        let result = scan(false, &mut send, Some(&tracking));
        finished.store(true, Ordering::Release);
        worker.join().map_err(|_| "采集线程异常")??;
        result
    })
}
fn scan(
    cycle: bool,
    send: &mut impl FnMut(String) -> bool,
    route: Option<&crate::route::Feed>,
) -> Result<String> {
    let vision = Vision::new()?;
    let mut plan = Plan::new(cycle);
    let dir = crate::home()?.join("pending");
    let mut reader = Session::default();
    for n in (1..=5).rev() {
        if !send(format!(
            "请切换到游戏的自由市场房间，{n} 秒后开始。Ctrl+Alt+F11 停止"
        )) {
            return Ok("已取消".into());
        }
        sleep(Duration::from_secs(1))
    }
    let window = Window::current()?;
    let mut target = 1u8;
    let mut channel_lock = None;
    let mut last_pulse = None;
    let mut last_shop = 0;
    let mut reached = false;
    let mut portal_wait = None;
    let mut reset_until = Instant::now();
    let mut since = Instant::now();
    let mut saved = None;
    let mut count = 0;
    for _ in 0..if route.is_some() { 10800 } else { 2400 } {
        window.check()?;
        let (data, w, h) = pixels(window.hwnd)?;
        if (w, h) != (1920, 1080) {
            return Err("跑店需要 1920 × 1080 客户区".into());
        }
        let f = Rgba::new(&data, w, h)?;
        let now = crate::now();
        let step = reader.push(&f, now * 1000.);
        if since.elapsed() > Duration::from_secs(if route.is_some() && !reached { 120 } else { 20 })
        {
            return Err(format!("未能确认下一步，已停止。已记录 {count} 家").into());
        }
        for snap in step.snapshots.iter().filter(|_| route.is_none()) {
            crate::sync::enqueue(&dir, &snap.upload, now)?;
            saved = Some(snap.shop_id);
            count += 1;
        }
        let channel = find_channel_menu(&f)
            .ok()
            .map(|(c, _)| (c.channel, c.picked, c.buttons));
        let leave = vision.leave.locate(&f);
        let mut view = View {
            channel,
            menu: menu(&f),
            shop: step.frame.window.is_some(),
            room: step.status.room,
            leave: if leave.len() == 1 {
                Some(leave[0])
            } else {
                None
            },
            ..Default::default()
        };
        if let Some(feed) = route {
            use crate::route::Step;
            let (place, pos, shops, fault) = {
                let track = feed.lock().unwrap();
                (track.place, track.pos, track.shops, track.fault)
            };
            if fault {
                return Err("采集已退出".into());
            }
            if !send(format!("跨房扫描    目标 {target} 房    已记录 {shops} 家\r\n等待新连接和移动报文。Ctrl+Alt+F11 停止")){return Ok("已停止".into())}
            let Some((ch, room)) = place else {
                if reached || channel_lock.is_some() {
                    return Err("地图或采集已失效".into());
                }
                sleep(Duration::from_millis(200));
                continue;
            };
            if channel_lock.replace(ch).is_some_and(|c| c != ch) {
                return Err("频道改变".into());
            }
            if room != target {
                if reached
                    || view.shop
                    || view.channel.is_some()
                    || view.menu
                    || view.leave.is_some()
                {
                    return Err("地图、商店或菜单状态改变".into());
                }
                let Some((coord, stamp)) = pos else {
                    sleep(Duration::from_millis(120));
                    continue;
                };
                if let Some((prior, at)) = portal_wait {
                    if room == prior && coord == at {
                        sleep(Duration::from_millis(120));
                        continue;
                    }
                    portal_wait = None;
                }
                if stamp.elapsed() > Duration::from_millis(1800)
                    || last_pulse.is_some_and(|t| stamp <= t)
                {
                    sleep(Duration::from_millis(100));
                    continue;
                }
                let Some(next) = crate::route::next(room, target, coord) else {
                    return Err("位置不在预期楼层，已停止移动".into());
                };
                let key = match next {
                    Step::Portal => {
                        portal_wait = Some((room, coord));
                        VK_UP
                    }
                    Step::Left => VK_LEFT,
                    Step::Right => VK_RIGHT,
                    Step::Scan => unreachable!(),
                };
                let guard = feed.lock().unwrap();
                if guard.place != place || guard.pos != pos || guard.fault {
                    continue;
                }
                drop(guard);
                window.act(Action::Key(key))?;
                last_pulse = Some(Instant::now());
                sleep(Duration::from_millis(if key == VK_UP { 900 } else { 100 }));
                continue;
            }
            if !reached {
                reached = true;
                plan = Plan::new(false);
                reader = Session::default();
                since = Instant::now();
                reset_until = since + Duration::from_secs(2);
            }
            if Instant::now() < reset_until {
                sleep(Duration::from_millis(180));
                continue;
            }
            if view.room.is_some_and(|r| r != room) {
                return Err("画面和地图房间不一致".into());
            }
            view.room = Some(room);
            if plan.phase == Phase::Search {
                last_shop = shops;
            } else if shops > last_shop && view.shop {
                saved = step.frame.title_hash;
                count = shops;
            }
        }
        if plan.phase == Phase::Search {
            view.stalls = vision.stalls(&f);
            saved = None;
        }
        if let Some(shop) = step.frame.window {
            view.saved = saved.is_some() && saved == step.frame.title_hash;
            if shop.full
                && !step.status.end_seen
                && step.frame.rejected.is_empty()
                && step.status.stable_ms > 650.
            {
                let [x, y, r, b] = shop.bbox;
                view.scroll = Some((((x + r) / 2.) as i32, ((y + b) / 2.) as i32))
            }
        }
        if !send(format!(
            "可见店铺    已记录 {count} 家    Ctrl+Alt+F11 停止\r\n频道 {}    房间 {}",
            crate::business::show(step.status.channel),
            crate::business::show(step.status.room)
        )) {
            return Ok("已停止跑店".into());
        }
        let phase = plan.phase;
        let a = plan.decide(view)?;
        if phase != plan.phase {
            since = Instant::now()
        }
        if a == Action::Done {
            if route.is_some() && target < 20 {
                target += 1;
                reached = false;
                since = Instant::now();
                continue;
            }
            return Ok(format!("扫描结束    已记录 {count} 家"));
        }
        if a != Action::Wait {
            window.act(a)?
        }
        sleep(Duration::from_millis(320))
    }
    Err("扫描已到时间上限".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn menu_rejects_ambiguous_and_clipped_components() {
        let mut img = market_core::reader::RgbaBuf::filled(1920, 1080, [0; 3]);
        let fill = |f: &mut market_core::reader::RgbaBuf, x: usize| {
            for y in 780..805 {
                for i in x..x + 94 {
                    if i > x + 2 || y > 782 {
                        f.set(i, y, [25, 165, 231])
                    }
                }
            }
        };
        fill(&mut img, 1250);
        assert!(!menu(&img.view()));
        fill(&mut img, 1350);
        assert!(menu(&img.view()));
        fill(&mut img, 1450);
        assert!(!menu(&img.view()));
    }
    #[test]
    fn template_and_red_guard() -> Result<()> {
        let v = Vision::new()?;
        let p = &v.coins[0];
        let mut f = market_core::reader::RgbaBuf::filled(400, 300, [0, 0, 0]);
        for (i, c) in p.rgb.iter().enumerate() {
            f.set(50 + i % p.w, 100 + i / p.w, *c)
        }
        assert_eq!(v.stalls(&f.view()), [(125, 74)]);
        for x in 160..172 {
            for y in 104..110 {
                f.set(x, y, [255, 0, 0])
            }
        }
        assert!(v.stalls(&f.view()).is_empty());
        Ok(())
    }
    #[test]
    fn unattended_plan_only_after_confirmation() -> Result<()> {
        let mut p = Plan::new(true);
        let s = || View {
            stalls: vec![(150, 200)],
            room: Some(2),
            ..Default::default()
        };
        assert_eq!(p.decide(s())?, Action::Wait);
        assert_eq!(p.decide(s())?, Action::Open((150, 200)));
        let shop = || View {
            shop: true,
            leave: Some((200, 240)),
            ..Default::default()
        };
        p.decide(shop())?;
        assert_eq!(p.decide(shop())?, Action::Wait);
        assert_eq!(
            p.decide(View {
                saved: true,
                ..shop()
            })?,
            Action::Leave((200, 240))
        );
        p.decide(s())?;
        p.decide(s())?;
        p.decide(s())?;
        assert_eq!(p.decide(s())?, Action::Key(VK_ESCAPE));
        assert_eq!(
            p.decide(View {
                menu: true,
                ..Default::default()
            })?,
            Action::Key(VK_RETURN)
        );
        let ch = |a, b| View {
            channel: Some((a, b, 40)),
            ..Default::default()
        };
        assert_eq!(p.decide(ch(7, None))?, Action::Key(VK_RIGHT));
        assert_eq!(p.decide(ch(7, Some(9)))?, Action::Wait);
        assert_eq!(p.decide(ch(7, Some(8)))?, Action::Key(VK_RETURN));
        for _ in 0..4 {
            p.decide(s())?;
        }
        p.decide(View {
            menu: true,
            ..Default::default()
        })?;
        assert_eq!(p.decide(ch(7, None))?, Action::Wait);
        assert_eq!(p.decide(ch(8, None))?, Action::Key(VK_ESCAPE));
        Ok(())
    }
}
