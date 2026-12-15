//! Win32 desktop. Only the UI thread accesses HWNDs. Work and backpressure
//! are bounded; stop/close use a cancellation flag and release pending work at shutdown.
use crate::{wide, Result};
use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    io,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{sync_channel, Receiver},
        Arc,
    },
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::Dialogs::*, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
struct Job {
    id: usize,
    control: std::sync::mpsc::SyncSender<&'static str>,
    rx: Receiver<(bool, String)>,
    stop: Arc<AtomicBool>,
}
thread_local! {static JOB:RefCell<Option<Job>>=const{RefCell::new(None)};}
thread_local! {
 static HUD:Cell<HWND>=const{Cell::new(null_mut())};
}
unsafe fn overlay(h: HWND, id: usize) {
    if id == 11 {
        HUD.with(|v| {
            let panel = v.get();
            if IsWindowVisible(panel) != 0 {
                ShowWindow(panel, SW_HIDE);
            } else {
                ShowWindow(panel, SW_SHOWNOACTIVATE);
            }
        });
    } else {
        let sent = JOB.with_borrow(|j| {
            j.as_ref().is_some_and(|j| {
                matches!(j.id, 1 | 18)
                    && j.control
                        .try_send(if id == 12 { "toggle" } else { "end" })
                        .is_ok()
            })
        });
        if !sent {
            set(h, STATUS, "请先启动实时采集。")
        }
    }
}
unsafe fn show_summary(text: &str) {
    let lines = text
        .lines()
        .filter(|s| {
            [
                "经验",
                "等级",
                "HP ",
                "伤害",
                "拾取 ",
                "待上传",
                "低血量",
                "宠物饱食度",
                "已请求",
                "画面 ",
                "店主 ",
                "可见店铺",
            ]
            .iter()
            .any(|p| s.starts_with(*p))
        })
        .take(7)
        .collect::<Vec<_>>();
    let visible = if lines.is_empty() {
        text.lines().next().unwrap_or_default().to_string()
    } else {
        lines.join("\r\n")
    };
    let value = wide(&format!(
        "一根蕉   ·   统计       Ctrl + Alt + F8 隐藏\r\n{visible}"
    ));
    HUD.with(|v| {
        SetWindowTextW(v.get(), value.as_ptr());
    });
}
const TITLE: i32 = 101;
const OUTPUT: i32 = 102;
const STATUS: i32 = 103;
const ACTIONS: [&str; 10] = [
    "实时采集",
    "录像与历史",
    "画面识别",
    "导入截图",
    "上传市场记录",
    "检查更新",
    "停止",
    "上传刷图与名单",
    "本房跑店",
    "跑店并换线",
];
unsafe fn choose(h: HWND, filter: &str) -> Option<PathBuf> {
    let mut path = vec![0u16; 32768];
    let mut dlg: OPENFILENAMEW = std::mem::zeroed();
    let spec = wide(filter);
    dlg.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    dlg.hwndOwner = h;
    dlg.lpstrFilter = spec.as_ptr();
    dlg.lpstrFile = path.as_mut_ptr();
    dlg.nMaxFile = path.len() as u32;
    dlg.Flags = OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY;
    if GetOpenFileNameW(&mut dlg) == 0 {
        return None;
    }
    Some(OsString::from_wide(&path[..path.iter().position(|x| *x == 0)?]).into())
}
unsafe fn set(h: HWND, id: i32, msg: &str) {
    SetWindowTextW(GetDlgItem(h, id), wide(msg).as_ptr());
}
fn work(
    id: usize,
    path: Option<PathBuf>,
    member: Option<PathBuf>,
    bridge: Option<crate::bridge::Config>,
    control: Receiver<&'static str>,
    send: impl FnMut(String) -> bool,
) -> Result<String> {
    match id {
        1 => crate::live::capture(
            24 * 3600,
            &crate::home()?.join("pending"),
            send,
            Some(control),
            None,
        ),
        2 | 16 => {
            let file = path.ok_or("缺少录像或摘要")?;
            let (stats, history) = if file.extension().is_some_and(|e| e == "json") {
                crate::history::load(&file)?
            } else {
                let mut stats = crate::business::Stats::default();
                crate::replay::run_with_progress(&file, &mut stats, send)?;
                (stats, String::new())
            };
            if id == 16 {
                return crate::prices::Book::refresh(&stats, &member.ok_or("缺少采集身份")?);
            }
            Ok(format!(
                "{history}{}\r\n{}\r\n\r\n分场统计\r\n{}\r\n\r\n物品明细    编号 × 数量\r\n{}\r\n\r\n消耗明细\r\n{}",
                stats.summary(),crate::prices::Book::load().summary(&stats),stats.runs.iter().map(|r|r.summary()).collect::<Vec<_>>().join("\r\n"),
                stats
                    .loot
                    .iter()
                    .map(|(a, b)| format!("{a} × {b}"))
                    .collect::<Vec<_>>()
                    .join("     "),
                stats
                    .consumption
                    .iter()
                    .map(|(a, b)| format!("{a} × {b}"))
                    .collect::<Vec<_>>()
                    .join("     ")
            ))
        }
        3 => crate::scanner::watch(send),
        4 => crate::scanner::png(&path.ok_or("缺少截图")?),
        5 => crate::sync::upload(
            &crate::home()?.join("pending"),
            &path.ok_or("缺少身份文件")?,
            send,
        ),
        8 => crate::sync::upload(
            &crate::home()?.join("statistics"),
            &path.ok_or("缺少身份文件")?,
            send,
        ),
        17 => crate::identity::register(),
        19 => crate::repair::process(&path.ok_or("未选择历史数据")?, true, send),
        18 => crate::live::relay(bridge.ok_or("缺少配置")?, control, send),
        14 => crate::sweep::tour(send),
        9 | 10 => crate::sweep::run(id == 10, send),
        6 => crate::update::upgrade(&crate::home()?.join("updates"), send),
        _ => Err("未知操作".into()),
    }
}
unsafe fn action(h: HWND, id: usize) {
    if (11..=13).contains(&id) {
        overlay(h, id);
        return;
    }
    if !matches!(id, 14 | 16 | 17 | 18 | 19) && !(1..=ACTIONS.len()).contains(&id) {
        return;
    }
    if id == 7 {
        if JOB.with_borrow(|j| j.as_ref().is_some_and(|v| v.id == 18)) {
            set(h, STATUS, "停止接入，等待已建立的游戏连接自然关闭…")
        }
        JOB.with_borrow(|active| {
            if let Some(j) = active {
                j.stop.store(true, Ordering::Relaxed)
            }
        });
        return;
    }
    if JOB.with_borrow(|v| v.is_some()) {
        set(h, STATUS, "当前任务还在运行，请先停止或等待完成。");
        return;
    }
    if id == 14 && MessageBoxW(h,wide("实验性跨房扫描会自动移动、穿过传送点并打开可见店铺，依次尝试 1 至 20 房，不购买。需管理员权限和新建游戏连接。请在 5 秒内切至游戏，在市场入口移动以提供位置。按 Ctrl+Alt+F11、按住 F12 或切出窗口停止。仅做过离线验证。现在启动吗？").as_ptr(),wide("确认自动移动与跑店").as_ptr(),MB_YESNO|MB_DEFBUTTON2|MB_ICONWARNING)!=IDYES{return}
    if matches!(id, 9 | 10) {
        let change = if id == 10 {
            "扫描完毕后尝试切换到下一频道并再扫一轮。"
        } else {
            "只扫描本房间当前可见区域。"
        };
        let text=format!("将自动双击可见店铺、滚动列表并关闭商店。{change}\r\n只支持 1920 × 1080 游戏客户区，不购买商品。请在确认后 5 秒内切到自由市场房间。按 Ctrl+Alt+F11、按住 F12 或切出游戏停止。\r\n\r\n此功能仅通过离线测试。现在启动吗？");
        if MessageBoxW(
            h,
            wide(&text).as_ptr(),
            wide("确认启动自动跑店").as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) != IDYES
        {
            return;
        }
    }
    let confirm = |msg: &str| {
        MessageBoxW(
            h,
            wide(msg).as_ptr(),
            wide("确认连接").as_ptr(),
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        ) == IDYES
    };
    if id==17 && !confirm("将向 mxd.ruit.me 注册匿名采集身份，使用当前 Windows 用户加密保存。已有身份不会被覆盖。如果已有旧版 member.json，可直接用它上传，无需注册。是否继续？"){return}
    let bridge = if id == 18 {
        let Some(cfg) = choose(h, "本机回环配置\0*.json\0") else {
            return;
        };
        let read = || -> Result<crate::bridge::Config> {
            serde_json::from_value::<crate::bridge::Config>(crate::sync::read(&cfg)?)?.checked()
        };
        let conf = match read() {
            Ok(c) => c,
            Err(_) => {
                set(h, STATUS, "请选择本机回环配置 JSON，格式见包内说明。");
                return;
            }
        };
        if !confirm(&format!("将监听 {} 并把游戏连接原样转发到本机代理 {}。仅选择信任的本机代理，须已有软件将游戏指向监听端口。不会改变系统设置。停止后等待已有连接自然关闭。启动吗？",conf.listen,conf.upstream)){return}
        Some(conf)
    } else {
        None
    };
    let member = if id == 16 {
        if !confirm("请先选择 member.json，再选择录像或摘要。将向 mxd.ruit.me 查询物品编号对应的价格，更新本机缓存。不会上传录像、数量或战斗明细。是否继续？"){return}
        let Some(p) = choose(h, "采集器身份文件\0member.json\0") else {
            return;
        };
        Some(p)
    } else {
        None
    };
    let path = match id {
        19 => {
            if MessageBoxW(h,wide("只读导入旧客户端 history.sqlite，核对同目录 frames 录像和 prices.json。将新建独立的本机历史文件，含本地角色信息，不上传或修改原库。继续吗？").as_ptr(),wide("修复本地历史").as_ptr(),MB_YESNO|MB_DEFBUTTON2|MB_ICONQUESTION)!=IDYES{return}
            choose(h, "客户端历史\0history.sqlite\0")
        }
        8 => {
            if MessageBoxW(h,wide("将发送本机统计队列的匿名刷图汇总，以及包含频道、房间和角色编号的完整房间名单。缺价的物品将按零计入估值。不会发送录像或战斗明细。").as_ptr(),wide("确认上传到官网").as_ptr(),MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2)!=IDYES{return}
            choose(h, "采集器身份文件\0member.json\0")
        }
        2 | 16 => choose(h, "录像与摘要\0*.jsonl;*.jsonl.gz;*.gz;*.json\0"),
        4 => choose(h, "PNG 截图\0*.png\0"),
        5 => {
            if MessageBoxW(h,wide("选择本机 member.json 后，将把本测试版队列中的市场记录发送至 mxd.ruit.me。不会上传录像或截图。").as_ptr(),wide("确认上传").as_ptr(),MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2)!=IDYES{return}
            choose(h, "采集器身份文件\0member.json\0")
        }
        _ => None,
    };
    if matches!(id, 2 | 4 | 5 | 8 | 16 | 19) && path.is_none() {
        return;
    }
    if matches!(id, 9 | 10 | 14)
        && RegisterHotKey(h, 15, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_F11.into()) == 0
    {
        set(h, STATUS, "停止热键 Ctrl+Alt+F11 被占用，未启动跑店。");
        return;
    }
    set(
        h,
        TITLE,
        match id {
            14 => "跨房扫描",
            16 => "查询物价",
            17 => "采集身份",
            18 => "回环兼容",
            19 => "修复历史",
            _ => ACTIONS[id - 1],
        },
    );
    set(h, OUTPUT, "正在读取…");
    set(h, STATUS, "运行中");
    let (tx, rx) = sync_channel(4);
    let (sender, control) = sync_channel(8);
    let stop = Arc::new(AtomicBool::new(false));
    JOB.with_borrow_mut(|j| {
        *j = Some(Job {
            id,
            control: sender,
            rx,
            stop: stop.clone(),
        })
    });
    std::thread::spawn(move || {
        let result = work(id, path, member, bridge, control, |text| {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            let _ = tx.try_send((false, text));
            true
        });
        let _ = tx.send((
            true,
            match result {
                Ok(s) => s,
                Err(e) => format!("未完成    {e}"),
            },
        ));
    });
}
unsafe fn refresh(h: HWND) {
    let msg = JOB.with_borrow_mut(|v| {
        let j = v.as_ref()?;
        let row = match j.rx.try_recv() {
            Ok(row) => row,
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(_) => (true, "工作线程已退出".into()),
        };
        if row.0 {
            if matches!(j.id, 9 | 10 | 14) {
                UnregisterHotKey(h, 15);
            }
            *v = None
        }
        Some(row)
    });
    if let Some((done, msg)) = msg {
        set(h, STATUS, if done { "已结束" } else { "运行中" });
        if done && msg == crate::update::SWITCHED {
            DestroyWindow(h);
            return;
        }
        set(h, OUTPUT, &msg);
        show_summary(&msg);
    }
}
unsafe extern "system" fn handler(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY if w == 15 => {
            action(h, 7);
            0
        }
        WM_HOTKEY if (11..=13).contains(&w) => {
            overlay(h, w);
            0
        }
        WM_COMMAND if w >> 16 == 0 => {
            action(h, w & 65535);
            0
        }
        WM_TIMER if w == 4 => {
            KillTimer(h, 4);
            for (id, key) in [(11, VK_F8), (12, VK_F9), (13, VK_F10)] {
                if RegisterHotKey(h, id, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, key.into()) == 0 {
                    set(h, STATUS, "部分热键被占用，请用下方按钮操作。")
                }
            }
            0
        }
        WM_TIMER if w == 5 => {
            KillTimer(h, 5);
            println!("READY v{}", env!("CARGO_PKG_VERSION"));
            0
        }
        WM_TIMER if w == 3 => {
            if JOB.with_borrow(|v| v.is_none()) {
                DestroyWindow(h);
            }
            0
        }
        WM_TIMER if w == 2 => {
            if IsWindowEnabled(h) != 0 && JOB.with_borrow(|x| x.is_none()) {
                action(h, 6)
            }
            0
        }
        WM_TIMER => {
            refresh(h);
            0
        }
        WM_CLOSE if JOB.with_borrow(|v| v.is_some()) => {
            action(h, 7);
            set(h, STATUS, "正在停止并保存，请稍候…");
            SetTimer(h, 3, 200, None);
            0
        }
        WM_DESTROY => {
            UnregisterHotKey(h, 15);
            for id in 11..=13 {
                UnregisterHotKey(h, id);
            }
            HUD.with(|v| {
                let hwnd = v.replace(null_mut());
                if !hwnd.is_null() {
                    DestroyWindow(hwnd);
                }
            });
            JOB.with_borrow_mut(|j| {
                if let Some(job) = j.take() {
                    job.stop.store(true, Ordering::Relaxed)
                }
            });
            PostQuitMessage(0);
            0
        }
        WM_CTLCOLORSTATIC => {
            let dc = w as HDC;
            SetTextColor(
                dc,
                if GetDlgCtrlID(l as HWND) == TITLE {
                    0x655400
                } else {
                    0x493d30
                },
            );
            SetBkColor(dc, 0xffffff);
            GetStockObject(WHITE_BRUSH) as isize
        }
        _ => DefWindowProcW(h, msg, w, l),
    }
}
pub fn run(test: bool) -> Result<()> {
    // SAFETY: class/window, controls and fonts are created on this thread.
    // Windows owns child lifetimes. Fonts are kept alive until WM_DESTROY.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let scale = |px: i32| MulDivLocal::scale(px);
        let instance = GetModuleHandleW(null());
        let cls = wide("ClassicWorldRustPreview");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(handler),
            hInstance: instance,
            lpszClassName: cls.as_ptr(),
            hbrBackground: GetStockObject(WHITE_BRUSH) as _,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let win = CreateWindowExW(
            0,
            cls.as_ptr(),
            wide("一根蕉 · ClassicWorld Market    /    Rust 测试版 0.8.36").as_ptr(),
            WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            scale(900),
            scale(605),
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if win.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let font = |px, weight| {
            CreateFontW(
                -scale(px),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                wide("Microsoft YaHei UI").as_ptr(),
            )
        };
        let (body, title, logo) = (font(16, 400), font(23, 600), font(29, 700));
        let add =
            |kind: &str, id: i32, text: &str, style: u32, rect: [i32; 4], f: HFONT| -> Result<()> {
                let [x, y, width, height] = rect.map(scale);
                let child = CreateWindowExW(
                    0,
                    wide(kind).as_ptr(),
                    wide(text).as_ptr(),
                    WS_CHILD | WS_VISIBLE | style,
                    x,
                    y,
                    width,
                    height,
                    win,
                    id as usize as HMENU,
                    instance,
                    null(),
                );
                if child.is_null() {
                    return Err(io::Error::last_os_error().into());
                }
                SendMessageW(child, WM_SETFONT, f as usize, 1);
                Ok(())
            };
        add("STATIC", 100, "一根蕉", 0, [26, 22, 165, 44], logo)?;
        add(
            "STATIC",
            104,
            "RUST   /   0.8.36",
            0,
            [28, 67, 165, 32],
            body,
        )?;
        for (i, label) in ACTIONS.iter().enumerate() {
            add(
                "BUTTON",
                i as i32 + 1,
                label,
                WS_TABSTOP,
                [24, 106 + i as i32 * 44, 155, 37],
                body,
            )?;
        }
        add(
            "BUTTON",
            14,
            "跨房扫描",
            WS_TABSTOP,
            [712, 28, 140, 38],
            body,
        )?;
        add(
            "BUTTON",
            16,
            "查询物价",
            WS_TABSTOP,
            [444, 28, 124, 38],
            body,
        )?;
        add(
            "BUTTON",
            17,
            "采集身份",
            WS_TABSTOP,
            [578, 28, 124, 38],
            body,
        )?;
        add(
            "BUTTON",
            18,
            "回环兼容",
            WS_TABSTOP,
            [734, 72, 118, 35],
            body,
        )?;
        add(
            "BUTTON",
            19,
            "修复历史",
            WS_TABSTOP,
            [608, 72, 118, 35],
            body,
        )?;
        add("STATIC", TITLE, "采集工作台", 0, [214, 29, 225, 46], title)?;
        add(
            "STATIC",
            STATUS,
            "本地测试版    ·    独立目录    ·    自动上传关闭",
            0,
            [215, 79, 385, 30],
            body,
        )?;
        add("EDIT",OUTPUT,"实时采集需要管理员权限。打开采集后，等待下一次游戏连接。\r\n\r\n支持 JSONL、gzip 录像和本版 JSON 摘要。采集结束后保存摘要。\r\n\r\n画面识别只读前台游戏，稳定店铺加入本地队列。导入 PNG 仅预览。\r\n\r\n两类上传均需确认。跑店功能默认关闭，单独启动。Ctrl + Alt + F11 停止跑店。下方热键需同时按 Ctrl + Alt。",WS_TABSTOP|WS_VSCROLL|ES_MULTILINE as u32|ES_READONLY as u32|ES_AUTOVSCROLL as u32,[214,125,638,360],body)?;
        for (id, label) in [
            (11, "悬浮窗   F8"),
            (12, "暂停 / 继续   F9"),
            (13, "结束本场   F10"),
        ] {
            add(
                "BUTTON",
                id,
                label,
                WS_TABSTOP,
                [214 + (id - 11) * 213, 500, 200, 38],
                body,
            )?;
        }
        SendMessageW(
            GetDlgItem(win, OUTPUT),
            windows_sys::Win32::UI::Controls::EM_SETLIMITTEXT,
            2 * 1024 * 1024,
            0,
        );
        let panel = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            wide("STATIC").as_ptr(),
            wide("一根蕉   ·   等待统计").as_ptr(),
            WS_POPUP | WS_BORDER | 0x80,
            scale(18),
            scale(36),
            scale(590),
            scale(195),
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if panel.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        SetLayeredWindowAttributes(panel, 0, 222, LWA_ALPHA);
        SendMessageW(panel, WM_SETFONT, body as usize, 1);
        HUD.with(|v| v.set(panel));
        if std::env::args_os().nth(1).is_some_and(|a| a == "--trial") {
            SetTimer(win, 5, 300, None);
            SetTimer(win, 4, 3500, None);
        } else if !test {
            for (id, key) in [(11, VK_F8), (12, VK_F9), (13, VK_F10)] {
                if RegisterHotKey(win, id, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, key.into()) == 0 {
                    set(win, STATUS, "部分热键被占用，请用下方按钮操作。")
                }
            }
        }
        SetTimer(win, 1, 150, None);
        SetTimer(win, 2, 3600000, None);
        if test {
            show_summary("经验 42");
            if GetWindowTextLengthW(panel) < 10
                || GetWindowTextLengthW(GetDlgItem(win, OUTPUT)) < 40
            {
                return Err("missing UI text".into());
            }
            DestroyWindow(win);
        } else {
            ShowWindow(win, SW_SHOW);
        }
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(win, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        for f in [body, title, logo] {
            DeleteObject(f);
        }
        Ok(())
    }
}
struct MulDivLocal;
impl MulDivLocal {
    fn scale(px: i32) -> i32 {
        (px * unsafe { GetDpiForSystem() } as i32 + 48) / 96
    }
}
