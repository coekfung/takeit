use std::cell::Cell;
use std::env;
use std::ffi::{OsStr, OsString, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE,
    MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MSG, MessageBoxW, PostMessageW, PostQuitMessage,
    RegisterClassW, SW_SHOWNORMAL, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WNDCLASSW,
};
use windows::core::PCWSTR;

const WM_APP_WAKE: u32 = WM_APP + 1;
const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "TakeIt";

thread_local! {
    static WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
}

pub(crate) struct NativeLoop {
    msg_hwnd: HWND,
}

impl NativeLoop {
    pub(crate) fn new(on_wake: fn()) -> Result<Self> {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let msg_hwnd = create_message_window()?;
        WAKE.set(Some(on_wake));
        Ok(Self { msg_hwnd })
    }

    pub(crate) fn waker(&self) -> impl Fn() -> bool + Send + 'static {
        let hwnd_raw = self.msg_hwnd.0 as isize;
        move || {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            match unsafe { PostMessageW(Some(hwnd), WM_APP_WAKE, WPARAM(0), LPARAM(0)) } {
                Ok(()) => true,
                Err(err) => {
                    tracing::error!("failed to wake event loop: {err}");
                    false
                }
            }
        }
    }

    pub(crate) fn run(&self) {
        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    pub(crate) fn stop(&self) {
        unsafe { PostQuitMessage(0) };
    }
}

impl Drop for NativeLoop {
    fn drop(&mut self) {
        WAKE.set(None);
        unsafe {
            let _ = DestroyWindow(self.msg_hwnd);
        }
    }
}

fn create_message_window() -> Result<HWND> {
    let class_name = to_wide(OsStr::new("TakeItMessageWindow"));
    let hinstance = unsafe { GetModuleHandleW(None) }
        .context("failed to get module handle for message window")?;
    let wc = WNDCLASSW {
        lpfnWndProc: Some(message_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassW(&wc);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .context("failed to create Win32 message-only window")
}

unsafe extern "system" fn message_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_APP_WAKE {
        if let Some(wake) = WAKE.get() {
            wake();
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

pub fn log_dir() -> Result<PathBuf> {
    let local_data = dirs::data_local_dir().context("failed to determine local data directory")?;
    Ok(local_data.join("takeit").join("logs"))
}

pub fn launch_at_login() -> bool {
    let subkey = to_wide(OsStr::new(RUN_SUBKEY));
    let name = to_wide(OsStr::new(RUN_VALUE));
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            None,
        )
    }
    .is_ok()
}

pub fn set_launch_at_login(enabled: bool) -> Result<()> {
    let subkey = to_wide(OsStr::new(RUN_SUBKEY));
    let name = to_wide(OsStr::new(RUN_VALUE));

    if enabled {
        let exe = env::current_exe().context("failed to determine current executable path")?;
        let mut cmd = OsString::from("\"");
        cmd.push(exe.as_os_str());
        cmd.push("\"");
        let wide = to_wide(&cmd);
        let bytes = unsafe {
            std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * size_of::<u16>())
        };

        let mut hkey = HKEY::default();
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            )
        }
        .ok()
        .context("failed to open Windows startup registry key")?;
        let res = unsafe { RegSetValueExW(hkey, PCWSTR(name.as_ptr()), None, REG_SZ, Some(bytes)) };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        res.ok()
            .context("failed to enable launch at login in Windows registry")
    } else {
        let mut hkey = HKEY::default();
        let open = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                None,
                KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if open == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        open.ok()
            .context("failed to open Windows startup registry key")?;
        let res = unsafe { RegDeleteValueW(hkey, PCWSTR(name.as_ptr())) };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if res == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        res.ok()
            .context("failed to disable launch at login in Windows registry")
    }
}

pub fn open_dir(path: &Path) -> Result<()> {
    let verb = to_wide(OsStr::new("open"));
    let file = to_wide(path.as_os_str());
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0.addr() > 32 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
            .with_context(|| format!("ShellExecuteW failed to open {}", path.display()))
    }
}

pub fn show_error(title: &str, message: &str) {
    let caption = to_wide(OsStr::new(title));
    let text = to_wide(OsStr::new(message));
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(caption.as_ptr()),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}
