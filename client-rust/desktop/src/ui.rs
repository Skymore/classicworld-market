//! Win32 desktop. Only the UI thread accesses HWNDs. Work and backpressure
//! are bounded; stop/close use a cancellation flag and never drive the game.
use crate::{wide, Result};
use std::{
    cell::RefCell,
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
    UI::{Controls::Dialogs::*, HiDpi::*, WindowsAndMessaging::*},
};
struct Job {
    rx: Receiver<(bool, String)>,
    stop: Arc<AtomicBool>,
}
thread_local! {static JOB:RefCell<Option<Job>>=const{RefCell::new(None)};}
const TITLE: i32 = 101;
const OUTPUT: i32 = 102;
const STATUS: i32 = 103;
const ACTIONS: [&str; 7] = [
    "实时采集",
    "录像与历史",
    "画面识别",
    "导入截图",
    "上传市场记录",
    "检查更新",
    "停止",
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
fn work(id: usize, path: Option<PathBuf>, send: impl FnMut(String) -> bool) -> Result<String> {
    match id {
        1 => crate::live::capture(24 * 3600, &crate::home()?.join("pending"), send),
        2 => {
            let file = path.ok_or("缺少录像或摘要")?;
            let stats = if file.extension().is_some_and(|e| e == "json") {
                crate::history::load(&file)?
            } else {
                let mut stats = crate::business::Stats::default();
                crate::replay::run_with_progress(&file, &mut stats, send)?;
                stats
            };
            Ok(format!(
                "{}\r\n\r\n分场统计\r\n{}\r\n\r\n物品明细    编号 × 数量\r\n{}\r\n\r\n消耗明细\r\n{}",
                stats.summary(),stats.runs.iter().map(|r|r.summary()).collect::<Vec<_>>().join("\r\n"),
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
        6 => crate::update::check(&crate::home()?.join("updates")),
        _ => Err("未知操作".into()),
    }
}
unsafe fn action(h: HWND, id: usize) {
    if !(1..=7).contains(&id) {
        return;
    }
    if id == 7 {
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
    let path = match id {
        2 => choose(h, "录像与摘要\0*.jsonl;*.jsonl.gz;*.gz;*.json\0"),
        4 => choose(h, "PNG 截图\0*.png\0"),
        5 => {
            if MessageBoxW(h,wide("选择本机 member.json 后，将把本测试版队列中的市场记录发送至 mxd.ruit.me。不会上传录像或截图。").as_ptr(),wide("确认上传").as_ptr(),MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2)!=IDYES{return}
            choose(h, "采集器身份文件\0member.json\0")
        }
        _ => None,
    };
    if matches!(id, 2 | 4 | 5) && path.is_none() {
        return;
    }
    set(h, TITLE, ACTIONS[id - 1]);
    set(h, OUTPUT, "正在读取…");
    set(h, STATUS, "运行中");
    let (tx, rx) = sync_channel(4);
    let stop = Arc::new(AtomicBool::new(false));
    JOB.with_borrow_mut(|j| {
        *j = Some(Job {
            rx,
            stop: stop.clone(),
        })
    });
    std::thread::spawn(move || {
        let result = work(id, path, |text| {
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
            *v = None
        }
        Some(row)
    });
    if let Some((done, msg)) = msg {
        set(h, STATUS, if done { "已结束" } else { "运行中" });
        set(h, OUTPUT, &msg);
    }
}
unsafe extern "system" fn handler(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND if w >> 16 == 0 => {
            action(h, w & 65535);
            0
        }
        WM_TIMER if w == 3 => {
            if JOB.with_borrow(|v| v.is_none()) {
                DestroyWindow(h);
            }
            0
        }
        WM_TIMER if w == 2 => {
            if JOB.with_borrow(|x| x.is_none()) {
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
            wide("一根蕉 · ClassicWorld Market    /    Rust 测试版 0.8.34").as_ptr(),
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
            "RUST   /   0.8.34",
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
                [24, 118 + i as i32 * 55, 155, 43],
                body,
            )?;
        }
        add("STATIC", TITLE, "采集工作台", 0, [214, 29, 630, 46], title)?;
        add(
            "STATIC",
            STATUS,
            "本地测试版    ·    独立目录    ·    自动上传关闭",
            0,
            [215, 79, 628, 30],
            body,
        )?;
        add("EDIT",OUTPUT,"实时采集需要管理员权限。打开采集后，等待下一次游戏连接。\r\n\r\n支持 JSONL、gzip 录像和本版 JSON 摘要。采集结束后保存摘要。\r\n\r\n画面识别只读前台游戏，稳定店铺加入本地队列。导入 PNG 仅预览。\r\n\r\n选择上传市场记录才会发送队列。不会自动登录或操作游戏。",WS_TABSTOP|WS_VSCROLL|ES_MULTILINE as u32|ES_READONLY as u32|ES_AUTOVSCROLL as u32,[214,125,638,384],body)?;
        SetTimer(win, 1, 150, None);
        SetTimer(win, 2, 3600000, None);
        if test {
            if GetWindowTextLengthW(GetDlgItem(win, OUTPUT)) < 40 {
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
