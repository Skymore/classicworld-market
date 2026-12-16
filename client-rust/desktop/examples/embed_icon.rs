//! Packaging only. Write the original multi-size icon before hashing the EXE.
//! This uses the Windows SDK API and does not require windres on the build host.
use std::{env, io, os::windows::ffi::OsStrExt, ptr::null_mut};
use windows_sys::Win32::{
    System::LibraryLoader::{BeginUpdateResourceW, EndUpdateResourceW, UpdateResourceW},
    UI::{
        Shell::ExtractIconExW,
        WindowsAndMessaging::{RT_GROUP_ICON, RT_ICON},
    },
};

fn main() -> io::Result<()> {
    let file: Vec<_> = env::args_os()
        .nth(1)
        .expect("missing package EXE")
        .encode_wide()
        .chain([0])
        .collect();
    let ico = include_bytes!("../../../assets/app-icon.ico");
    assert_eq!(&ico[..4], &[0, 0, 1, 0]);
    let count = u16::from_le_bytes([ico[4], ico[5]]);
    assert!(count > 0);
    let mut group = ico[..6].to_vec();
    let mut images = vec![];
    for (id, entry) in (1..=count).zip(ico[6..6 + 16 * usize::from(count)].as_chunks::<16>().0) {
        let len = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
        let start = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
        assert!(len > 0);
        images.push((RT_ICON, id, &ico[start..start + len]));
        // The PE group refers to resource IDs instead of file offsets.
        group.extend_from_slice(&entry[..12]);
        group.extend_from_slice(&id.to_le_bytes());
    }
    images.push((RT_GROUP_ICON, 1, &group));
    // SAFETY: the path is NUL-terminated. All slices live until the update
    // commits or is discarded. Resource IDs are MAKEINTRESOURCE values.
    unsafe {
        let handle = BeginUpdateResourceW(file.as_ptr(), 0);
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        for (kind, id, bytes) in images {
            if UpdateResourceW(
                handle,
                kind,
                id as *const u16,
                0,
                bytes.as_ptr().cast(),
                bytes.len() as u32,
            ) == 0
            {
                let error = io::Error::last_os_error();
                EndUpdateResourceW(handle, 1);
                return Err(error);
            }
        }
        if EndUpdateResourceW(handle, 0) == 0 {
            return Err(io::Error::last_os_error());
        }
        if ExtractIconExW(file.as_ptr(), -1, null_mut(), null_mut(), 0) != 1 {
            return Err(io::Error::other("missing or ambiguous application icon"));
        }
    }
    Ok(())
}
