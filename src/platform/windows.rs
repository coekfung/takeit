use std::ffi::{OsStr, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::TRUE;
use windows_sys::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, HWND_TOPMOST, MB_ICONERROR, MB_OK, MB_SETFOREGROUND,
    MessageBoxW, SW_SHOWNORMAL, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SetWindowLongPtrW,
    SetWindowPos, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::platform::windows::{CornerPreference, WindowAttributesExtWindows};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowAttributes, WindowLevel};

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

pub fn configure_overlay_attributes(
    attrs: WindowAttributes,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> WindowAttributes {
    attrs
        .with_position(PhysicalPosition::new(x, y))
        .with_inner_size(PhysicalSize::new(width, height))
        .with_window_level(WindowLevel::AlwaysOnTop)
        .with_skip_taskbar(true)
        .with_drag_and_drop(false)
        .with_corner_preference(CornerPreference::DoNotRound)
}

pub fn configure_overlay_window(
    window: &Window,
    _x: i32,
    _y: i32,
    _width: u32,
    _height: u32,
) -> Result<()> {
    let handle = window
        .window_handle()
        .context("failed to acquire Win32 window handle")?;
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        bail!("unexpected non-Win32 window handle on Windows");
    };
    let hwnd = win32.hwnd.get() as *mut c_void;
    unsafe {
        let hr = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            ptr::from_ref(&TRUE).cast(),
            size_of_val(&TRUE) as u32,
        );
        if hr < 0 {
            tracing::warn!("failed to disable overlay transitions: {hr:#010x}");
        }

        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new_style = ex_style | (WS_EX_TOOLWINDOW | WS_EX_TOPMOST) as isize;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_style);
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED,
        );
    }
    Ok(())
}

pub fn present_overlay_windows(windows: &[Arc<Window>]) -> Result<()> {
    for window in windows {
        window.set_visible(true);
    }
    if let Some(first) = windows.first() {
        focus_overlay_window(first)?;
    }
    Ok(())
}

pub fn focus_overlay_window(window: &Window) -> Result<()> {
    window.focus_window();
    Ok(())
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
