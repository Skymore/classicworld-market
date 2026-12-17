//! Import only from an idle, local client history. Load SQLite from System32,
//! use a constant query and immutable read-only URI. No write API is loaded.
use crate::Result;
use std::{
    ffi::{c_void, CString},
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{Foundation::FreeLibrary, System::LibraryLoader::*};
type Handle = *mut c_void;
type Close = unsafe extern "C" fn(Handle) -> i32;
struct Guard(Handle, Close);
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            (self.1)(self.0);
        }
    }
}
struct Lib(Handle);
impl Drop for Lib {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.0);
        }
    }
}
pub fn rows(path: &Path) -> Result<Vec<serde_json::Value>> {
    read(path, false)
}
pub fn shares(path: &Path) -> Result<Vec<serde_json::Value>> {
    read(path, true)
}
fn read(path: &Path, shares: bool) -> Result<Vec<serde_json::Value>> {
    let name = if shares {
        "sync.sqlite"
    } else {
        "history.sqlite"
    };
    let query = if shares {
        c"SELECT id,url FROM shares ORDER BY created_at"
    } else {
        c"SELECT summary FROM runs"
    };
    let path = path.canonicalize()?;
    let local = path
        .to_str()
        .and_then(|s| s.strip_prefix(r"\\?\"))
        .filter(|s| s.as_bytes().get(1) == Some(&b':'))
        .ok_or("请选择本地客户端历史库")?;
    if path.file_name().is_none_or(|p| p != name) {
        return Err(format!("请选择 {name}").into());
    }
    for suffix in ["-wal", "-journal", "-shm"] {
        if path
            .with_file_name(format!("{name}{suffix}"))
            .try_exists()?
        {
            return Err("存在活动日志，请在旧客户端正常关闭后重试".into());
        }
    }
    let stamp = path.metadata()?.modified()?;
    let encoded = local
        .replace('\\', "/")
        .replace('%', "%25")
        .replace('#', "%23")
        .replace('?', "%3F");
    let uri = CString::new(format!("file:///{encoded}?mode=ro&immutable=1"))?;
    let mut out = vec![];
    // SAFETY: all pointers and statements remain inside the DLL's lifetime,
    // copied column data is bounded before the next call to sqlite3_step.
    unsafe {
        let dll = LoadLibraryExW(
            crate::wide("winsqlite3.dll").as_ptr(),
            null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if dll.is_null() {
            return Err("Windows SQLite 不可用".into());
        }
        let _library = Lib(dll);
        macro_rules! api {
            ($name:literal,$t:ty) => {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, $t>(
                    GetProcAddress(dll, concat!("sqlite3_", $name, "\0").as_ptr())
                        .ok_or("缺少 SQLite 接口")?,
                )
            };
        }
        let open = api!(
            "open_v2",
            unsafe extern "C" fn(*const i8, *mut Handle, i32, *const i8) -> i32
        );
        let close = api!("close", Close);
        let prepare = api!(
            "prepare_v2",
            unsafe extern "C" fn(Handle, *const i8, i32, *mut Handle, *mut *const i8) -> i32
        );
        let finalize = api!("finalize", Close);
        let step = api!("step", Close);
        let text = api!(
            "column_text",
            unsafe extern "C" fn(Handle, i32) -> *const u8
        );
        let size = api!("column_bytes", unsafe extern "C" fn(Handle, i32) -> i32);
        let mut db = null_mut();
        let rc = open(uri.as_ptr(), &mut db, 1 | 0x40, null());
        if db.is_null() {
            return Err("无法打开历史库".into());
        }
        let _db = Guard(db, close);
        if rc != 0 {
            return Err("无法只读打开历史库".into());
        }
        let mut stmt = null_mut();
        if prepare(db, query.as_ptr(), -1, &mut stmt, null_mut()) != 0 || stmt.is_null() {
            return Err("旧库没有 runs.summary".into());
        }
        let _stmt = Guard(stmt, finalize);
        let mut total = 0usize;
        loop {
            match step(stmt) {
                101 => break,
                100 => {}
                _ => return Err("读取旧库失败".into()),
            }
            let ptr = text(stmt, 0);
            let n = size(stmt, 0);
            if ptr.is_null() || !(1..=4_194_304).contains(&n) || out.len() >= 20000 {
                return Err("摘要无效或超过上限".into());
            }
            total += n as usize;
            if total > 64 * 1024 * 1024 {
                return Err("历史数据超过上限".into());
            }
            if shares {
                if n > 128 {
                    continue;
                }
                let Ok(id) = std::str::from_utf8(std::slice::from_raw_parts(ptr, n as usize))
                else {
                    continue;
                };
                let id = id.to_string();
                let url = text(stmt, 1);
                let len = size(stmt, 1);
                if url.is_null() || !(1..=256).contains(&len) {
                    continue;
                }
                let Ok(url) = std::str::from_utf8(std::slice::from_raw_parts(url, len as usize))
                else {
                    continue;
                };
                out.push(serde_json::json!({"id":id,"url":url}));
                continue;
            }
            // A malformed summary does not hide unrelated saved sessions.
            if let Ok(value @ serde_json::Value::Object(_)) =
                serde_json::from_slice(std::slice::from_raw_parts(ptr, n as usize))
            {
                out.push(value)
            }
        }
    }
    if stamp != path.metadata()?.modified()? {
        return Err("旧历史正在变化，请重试".into());
    }
    Ok(out)
}
