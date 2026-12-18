use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::{OsStr, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    HWND_MESSAGE, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MSG, MessageBoxW, PostMessageW,
    PostQuitMessage, RegisterClassW, SW_SHOWNORMAL, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WNDCLASSW,
};
use windows::core::PCWSTR;

use crate::platform::{AppHandler, LoopControl};

const WM_APP_WAKE: u32 = WM_APP + 1;

thread_local! {
    static DRAIN: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}

struct EventQueue<E> {
    events: VecDeque<E>,
    scheduled: bool,
    hwnd: isize,
}

pub struct AppProxy<E: Send + 'static> {
    queue: Arc<Mutex<EventQueue<E>>>,
}

impl<E: Send + 'static> Clone for AppProxy<E> {
    fn clone(&self) -> Self {
        Self {
            queue: Arc::clone(&self.queue),
        }
    }
}

impl<E: Send + 'static> AppProxy<E> {
    pub fn send(&self, event: E) {
        let mut queue = self.queue.lock().expect("event queue poisoned");
        if queue.hwnd == 0 {
            return;
        }
        queue.events.push_back(event);
        if !queue.scheduled {
            let hwnd = HWND(queue.hwnd as *mut c_void);
            match unsafe { PostMessageW(Some(hwnd), WM_APP_WAKE, WPARAM(0), LPARAM(0)) } {
                Ok(()) => queue.scheduled = true,
                Err(err) => tracing::error!("failed to wake event loop: {err}"),
            }
        }
    }

    fn next_event(&self) -> Option<E> {
        let mut queue = self.queue.lock().expect("event queue poisoned");
        let event = queue.events.pop_front();
        // Keep the wake active while the handler can enter a nested message loop.
        if event.is_none() {
            queue.scheduled = false;
        }
        event
    }
}

struct DrainGuard;

impl Drop for DrainGuard {
    fn drop(&mut self) {
        DRAIN.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

pub fn run_app<E: Send + 'static, H: AppHandler<E> + 'static>(mut handler: H) -> Result<H> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let msg_hwnd = create_message_window()?;
    let queue = Arc::new(Mutex::new(EventQueue {
        events: VecDeque::new(),
        scheduled: true,
        hwnd: msg_hwnd.0 as isize,
    }));
    let proxy = AppProxy {
        queue: Arc::clone(&queue),
    };
    let mut control = LoopControl::default();

    handler.on_start(&proxy, &mut control);
    let handler = if control.is_exiting() {
        handler
    } else {
        let handler_slot = Rc::new(RefCell::new(Some(handler)));
        let drain_handler = Rc::clone(&handler_slot);
        let mut drain = move || {
            let mut guard = drain_handler.borrow_mut();
            let Some(handler) = guard.as_mut() else {
                return;
            };
            while let Some(event) = proxy.next_event() {
                handler.on_event(&proxy, &mut control, event);
                if control.is_exiting() {
                    unsafe { PostQuitMessage(0) };
                    break;
                }
            }
        };
        drain();
        DRAIN.with(|slot| *slot.borrow_mut() = Some(Box::new(drain)));
        let guard = DrainGuard;

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        drop(guard);
        handler_slot
            .borrow_mut()
            .take()
            .expect("app handler missing after event loop exit")
    };

    queue.lock().expect("event queue poisoned").hwnd = 0;
    unsafe {
        let _ = DestroyWindow(msg_hwnd);
    }
    Ok(handler)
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
        DRAIN.with(|slot| {
            if let Ok(mut guard) = slot.try_borrow_mut()
                && let Some(drain) = guard.as_mut()
            {
                drain();
            }
        });
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

pub fn cursor_position() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt) }.ok()?;
    Some((pt.x, pt.y))
}

pub fn log_dir() -> Result<PathBuf> {
    let local_data = dirs::data_local_dir().context("failed to determine local data directory")?;
    Ok(local_data.join("takeit").join("logs"))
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
