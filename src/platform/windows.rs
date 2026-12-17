use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;

use anyhow::{Context, Result};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW, SW_SHOWNORMAL,
};

pub fn log_dir() -> Result<PathBuf> {
    let local_data = dirs::data_local_dir().context("failed to determine local data directory")?;
    Ok(local_data.join("takeit").join("logs"))
}

pub fn open_dir(path: &Path) -> Result<()> {
    let verb = to_wide(OsStr::new("open"));
    let file = to_wide(path.as_os_str());
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.addr() > 32 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
            .with_context(|| format!("ShellExecuteW failed to open {}", path.display()))
    }
}

pub fn ensure_screen_capture_permission(_notify: bool) -> bool {
    true
}

pub fn show_error(title: &str, message: &str) {
    let caption = to_wide(OsStr::new(title));
    let text = to_wide(OsStr::new(message));
    unsafe {
        MessageBoxW(
            ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}
