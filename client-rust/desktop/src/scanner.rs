//! Read only the visible game client area, no screen recording or input.
use crate::{live::game_pids, Result};
use market_core::reader::{grind::GrindSession, Rgba, Session};
use std::{
    fs::File,
    io::{self, BufReader},
    path::Path,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::*,
    UI::WindowsAndMessaging::*,
};
pub fn self_test() -> Result<()> {
    let rgba = vec![0u8; 1280 * 720 * 4];
    let frame = Rgba::new(&rgba, 1280, 720)?;
    let output = render(
        &mut Session::default(),
        &mut GrindSession::default(),
        &frame,
        1.,
        None,
    )?;
    if !output.contains("商品 0") {
        return Err("空白画面识别异常".into());
    }
    Ok(())
}
pub(super) fn decode_png(path: &Path) -> Result<(Vec<u8>, usize, usize)> {
    let mut decoder = png::Decoder::new(BufReader::new(File::open(path)?));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    if reader.output_buffer_size() > 96 * 1024 * 1024 {
        return Err("图像过大".into());
    }
    let mut data = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut data)?;
    data.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => data,
        png::ColorType::Rgb => data
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        _ => return Err("需要 RGB 或 RGBA 图像".into()),
    };
    Ok((rgba, info.width as usize, info.height as usize))
}
pub fn png(path: &Path) -> Result<String> {
    let (rgba, w, h) = decode_png(path)?;
    let frame = Rgba::new(&rgba, w, h)?;
    render(
        &mut Session::new(Default::default()),
        &mut GrindSession::default(),
        &frame,
        crate::now(),
        None,
    )
}
pub fn vitals(x: Option<[u32; 2]>) -> String {
    x.map(|[a, b]| format!("{a}/{b}"))
        .unwrap_or_else(|| "—".into())
}
fn render(
    market: &mut Session,
    grind: &mut GrindSession,
    frame: &Rgba,
    t: f64,
    queue: Option<&Path>,
) -> Result<String> {
    let read = market.push(frame, t * 1000.);
    let g = grind.push(frame, t * 1000.);
    let mut text = format!(
        "画面 {} × {}    频道 {}    房间 {}\r\n",
        frame.width,
        frame.height,
        crate::business::show(read.status.channel),
        crate::business::show(read.status.room)
    );
    if let Some(status) = g.status {
        text += &format!(
            "等级 {}    经验 {:.2}%    HP {}    MP {}    Buff {}\r\n",
            crate::business::show(status.level),
            status.exp_percent,
            vitals(status.hp),
            vitals(status.mp),
            g.buffs.len()
        );
    } else {
        text += "没有识别到角色状态栏\r\n"
    }
    text += &format!(
        "店主 {}    商品 {}    未识别 {}\r\n",
        read.frame.seller.as_deref().unwrap_or("—"),
        read.status.list.len(),
        read.frame.rejected.len()
    );
    for row in read.status.list.iter().take(30) {
        text += &format!(
            "{}    × {}    {} 金币    {}\r\n",
            row.name,
            row.bundle,
            row.price,
            if row.sold { "已售" } else { "" }
        )
    }
    if let Some(dir) = queue {
        for snap in &read.snapshots {
            crate::sync::enqueue(dir, &snap.upload, t)?;
        }
        text += &format!(
            "\r\n店铺稳定 {:.1} 秒    本帧加入队列 {} 条",
            read.status.stable_ms / 1000.,
            read.snapshots.len()
        )
    }
    Ok(text)
}
pub fn foreground() -> Result<HWND> {
    let mut pid = 0;
    // SAFETY: inspect only a handle returned by the OS. Never change focus.
    let h = unsafe {
        let h = GetForegroundWindow();
        GetWindowThreadProcessId(h, &mut pid);
        h
    };
    if h.is_null() || !game_pids()?.contains(&pid) {
        return Err("请将游戏窗口切到前台".into());
    }
    Ok(h)
}
// The game's window DC can keep a stale frame after a menu opens.
// Read the visible client rectangle from the composited desktop, like
// the original region grabber. Never reuse an origin after a drag.
fn visible_client(h: HWND) -> Option<(i32, i32, i32, i32)> {
    let mut r = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let mut origin = POINT { x: 0, y: 0 };
    // SAFETY: both output structs are stack-owned. Reject stale handles.
    unsafe {
        if h.is_null()
            || GetForegroundWindow() != h
            || IsIconic(h) != 0
            || GetClientRect(h, &mut r) == 0
            || ClientToScreen(h, &mut origin) == 0
            || !(1..=8192).contains(&r.right)
            || !(1..=4320).contains(&r.bottom)
        {
            return None;
        }
    }
    Some((origin.x, origin.y, r.right, r.bottom))
}
// Like the legacy region grabber, retain one capture surface per worker.
// Reacquire the desktop DC and the client origin on every frame. Never
// share a selected bitmap across threads or return pixels after a failed copy.
struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    size: (i32, i32),
}
impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: both resources are exclusively owned by this worker.
        unsafe {
            DeleteDC(self.dc);
            DeleteObject(self.bitmap);
        }
    }
}
impl Surface {
    fn new(source: HDC, size: (i32, i32)) -> Option<Self> {
        // SAFETY: source is live throughout creation. The client size is bounded.
        unsafe {
            let dc = CreateCompatibleDC(source);
            if dc.is_null() {
                return None;
            }
            let bitmap = CreateCompatibleBitmap(source, size.0, size.1);
            if bitmap.is_null() {
                DeleteDC(dc);
                return None;
            }
            Some(Self { dc, bitmap, size })
        }
    }
    fn read(&mut self, source: HDC, x: i32, y: i32, buf: &mut [u8]) -> bool {
        let (w, h) = self.size;
        if buf.len() != w as usize * h as usize * 4 {
            return false;
        }
        // SAFETY: restore the DC before GetDIBits. The top-down BGRA stride
        // is exactly four bytes per pixel, including for odd client widths.
        unsafe {
            let prev = SelectObject(self.dc, self.bitmap);
            if prev.is_null() {
                return false;
            }
            let copied = BitBlt(self.dc, 0, 0, w, h, source, x, y, SRCCOPY | CAPTUREBLT);
            if SelectObject(self.dc, prev).is_null() || copied == 0 {
                return false;
            }
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w;
            info.bmiHeader.biHeight = -h;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            GetDIBits(
                self.dc,
                self.bitmap,
                0,
                h as u32,
                buf.as_mut_ptr().cast(),
                &mut info,
                DIB_RGB_COLORS,
            ) == h
        }
    }
}
thread_local! {
    static CAPTURE: std::cell::RefCell<Option<Surface>> = const {std::cell::RefCell::new(None)};
}
fn read_region(dc: HDC, (x, y, w, h): (i32, i32, i32, i32), buf: &mut [u8]) -> bool {
    CAPTURE.with_borrow_mut(|slot| {
        if let Some(surface) = slot.as_mut().filter(|s| s.size == (w, h)) {
            if surface.read(dc, x, y, buf) {
                return true;
            }
        }
        // Monitor/format changes can invalidate the cached bitmap. Retry with
        // the original fresh allocation path once, then let the caller recover.
        *slot = None;
        let Some(mut surface) = Surface::new(dc, (w, h)) else {
            return false;
        };
        if !surface.read(dc, x, y, buf) {
            return false;
        }
        *slot = Some(surface);
        true
    })
}
pub fn pixels(h: HWND) -> Result<(Vec<u8>, usize, usize)> {
    let bounds = visible_client(h).ok_or("请将游戏窗口切到前台")?;
    let (_, _, w, y) = bounds;
    let mut buf = vec![0u8; w as usize * y as usize * 4];
    // SAFETY: the screen DC is released on the same thread after this read.
    let ok = unsafe {
        let dc = GetDC(std::ptr::null_mut());
        if dc.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let copied = read_region(dc, bounds, &mut buf);
        ReleaseDC(std::ptr::null_mut(), dc);
        copied
    };
    if !ok || visible_client(h) != Some(bounds) {
        return Err(io::Error::other("无法读取前台游戏画面").into());
    }
    for px in buf.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        px[3] = 255;
    }
    Ok((buf, w as usize, y as usize))
}
#[test]
fn cached_surface_tracks_new_pixels_origin_and_size() {
    // A private memory DC with synthetic stripes. Never read the desktop.
    unsafe {
        let dc = GetDC(std::ptr::null_mut());
        assert!(!dc.is_null());
        let source = Surface::new(dc, (96, 64));
        ReleaseDC(std::ptr::null_mut(), dc);
        let source = source.unwrap();
        let old = SelectObject(source.dc, source.bitmap);
        assert!(!old.is_null());
        let mut buf = vec![0; 31 * 32 * 4];
        let mut first = None;
        for i in 0..128 {
            let white = i % 2 == 0;
            assert_ne!(
                PatBlt(
                    source.dc,
                    0,
                    0,
                    96,
                    64,
                    if white { WHITENESS } else { BLACKNESS }
                ),
                0
            );
            assert_ne!(
                PatBlt(
                    source.dc,
                    48,
                    0,
                    48,
                    64,
                    if white { BLACKNESS } else { WHITENESS }
                ),
                0
            );
            let right = i % 4 >= 2;
            assert!(read_region(
                source.dc,
                (if right { 48 } else { 1 }, 3, 31, 32),
                &mut buf
            ));
            let value = if white != right { 255 } else { 0 };
            assert!(buf
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[..3] == [value; 3]));
            let bitmap = CAPTURE.with_borrow(|s| s.as_ref().unwrap().bitmap);
            assert_eq!(*first.get_or_insert(bitmap), bitmap);
        }
        buf.resize(64 * 40 * 4, 0);
        assert!(read_region(source.dc, (0, 3, 64, 40), &mut buf));
        assert_eq!(&buf[0..3], &[0; 3]);
        assert_eq!(&buf[48 * 4..48 * 4 + 3], &[255; 3]);
        CAPTURE.set(None);
        SelectObject(source.dc, old);
    }
}
pub fn watch(mut send: impl FnMut(String) -> bool) -> Result<String> {
    let dir = crate::sync::outbox()?;
    let mut market = Session::new(Default::default());
    let mut grind = GrindSession::default();
    loop {
        let msg = match foreground() {
            Ok(h) => {
                let (data, w, y) = pixels(h)?;
                render(
                    &mut market,
                    &mut grind,
                    &Rgba::new(&data, w, y)?,
                    crate::now(),
                    Some(&dir),
                )?
            }
            Err(e) => {
                market = Session::default();
                grind = GrindSession::default();
                e.to_string()
            }
        };
        if !send(msg) {
            break;
        }
        std::thread::sleep(Duration::from_millis(500))
    }
    Ok("已停止读屏".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn browser_status_strips_via_png() -> Result<()> {
        for (id, w, h, xp) in [("a", 1500, 280, "59.89%"), ("b", 1080, 80, "60.64%")] {
            let data = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
                "../../server/crates/market-core/tests/data/status/n27-{id}.gray"
            )))?;
            let mut rgb = vec![32u8; 1600 * 900 * 3];
            assert_eq!(w * h, data.len());
            for (i, g) in data.iter().enumerate() {
                let k = ((900 - h + i / w) * 1600 + 50 + i % w) * 3;
                rgb[k..k + 3].fill(*g)
            }
            let path = std::env::temp_dir().join(format!(
                "cw-status-{}-{}.png",
                std::process::id(),
                crate::now()
            ));
            let mut writer = png::Encoder::new(File::create_new(&path)?, 1600, 900);
            writer.set_color(png::ColorType::Rgb);
            writer.write_header()?.write_image_data(&rgb)?;
            let result = png(&path);
            std::fs::remove_file(path)?;
            let s = result?;
            assert!(s.contains("等级 75") && s.contains(xp), "{s}");
            if id == "a" {
                assert!(s.contains("1468/2124"), "{s}")
            }
        }
        Ok(())
    }
}
