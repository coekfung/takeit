use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use anyhow::{Context, Result};
use egui::{CursorIcon, Event, Key, Modifiers, PointerButton, Pos2, pos2};
use tracing::trace;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, TRUE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmFlush,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::IDXGIOutput;
use windows::Win32::Graphics::Gdi::ValidateRect;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
    VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HCURSOR,
    HWND_TOPMOST, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS,
    IDC_SIZENWSE, IDC_SIZEWE, LoadCursorW, RegisterClassW, SW_HIDE, SW_SHOW, SWP_FRAMECHANGED,
    SWP_NOMOVE, SWP_NOSIZE, SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, WM_CLOSE, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WNDCLASSW,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::PCWSTR;

use super::{OverlayBackend, key_down};
use crate::AppEvent::{self, OverlayInput};
use crate::capture::render::{D3d11Renderer, D3d11Target, DeviceCache, EguiFrame};
use crate::capture::{CapturedMonitor, MonitorGeometry};
use crate::platform::AppProxy;

struct WinSurface {
    pacer: VsyncPacer,
    target: D3d11Target,
    window: WinWindow,
}

pub struct WinOverlay {
    proxy: AppProxy<AppEvent>,
    surface: Option<WinSurface>,
    // Drop the surface target before the renderer commits its removal.
    renderer: D3d11Renderer,
}

impl Drop for WinOverlay {
    fn drop(&mut self) {
        if let Some(surface) = &self.surface {
            surface.window.set_visible(false);
        }
    }
}

impl OverlayBackend for WinOverlay {
    type Resources = DeviceCache;

    fn new(resources: &mut Self::Resources, proxy: AppProxy<AppEvent>) -> Result<Self> {
        Ok(Self {
            proxy,
            surface: None,
            renderer: D3d11Renderer::new(resources)?,
        })
    }

    fn attach(&mut self, monitor: &CapturedMonitor) -> Result<()> {
        let geom = monitor.geometry;
        let window = WinWindow::new(geom, self.proxy.clone())?;
        let target =
            self.renderer
                .create_target(window.hwnd, geom.pixel_width, geom.pixel_height)?;
        self.renderer.upload_screenshot(monitor)?;
        let output = self.renderer.find_output(geom);
        let pacer = VsyncPacer::new(output, self.proxy.clone());
        self.surface = Some(WinSurface {
            pacer,
            target,
            window,
        });
        trace!(id = geom.id, "Windows overlay surface attached");
        Ok(())
    }

    fn present(&self) {
        if let Some(surface) = &self.surface {
            surface.window.set_visible(true);
            surface.window.focus();
        }
    }

    fn request_redraw(&self) {
        if let Some(surface) = &self.surface {
            surface.pacer.request_redraw();
        }
    }

    fn set_cursor(&mut self, cursor: CursorIcon) {
        if let Some(surface) = &mut self.surface {
            surface.window.set_cursor(cursor);
        }
    }

    fn render(&mut self, mut frame: EguiFrame) -> Result<()> {
        let Some(surface) = &self.surface else {
            frame.textures_delta.clear();
            return Ok(());
        };
        self.renderer.render(&surface.target, frame)
    }
}

struct VsyncState {
    armed: bool,
    stopped: bool,
}

struct VsyncPacer {
    state: Arc<(Mutex<VsyncState>, Condvar)>,
}

impl VsyncPacer {
    fn new(output: Option<IDXGIOutput>, proxy: AppProxy<AppEvent>) -> Self {
        let state = Arc::new((
            Mutex::new(VsyncState {
                armed: false,
                stopped: false,
            }),
            Condvar::new(),
        ));
        let worker_state = Arc::clone(&state);
        thread::spawn(move || {
            let (lock, cvar) = &*worker_state;
            loop {
                {
                    let mut st = lock.lock().expect("vsync mutex poisoned");
                    while !st.armed && !st.stopped {
                        st = cvar.wait(st).expect("vsync mutex poisoned");
                    }
                    if st.stopped {
                        return;
                    }
                }
                let waited = match &output {
                    Some(out) => unsafe { out.WaitForVBlank() }.is_ok(),
                    None => false,
                };
                if !waited {
                    let _ = unsafe { DwmFlush() };
                }
                {
                    let mut st = lock.lock().expect("vsync mutex poisoned");
                    if st.stopped {
                        return;
                    }
                    st.armed = false;
                }
                proxy.send(AppEvent::OverlayRedrawRequested);
            }
        });
        Self { state }
    }

    fn request_redraw(&self) {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().expect("vsync mutex poisoned");
        if !st.armed && !st.stopped {
            st.armed = true;
            cvar.notify_one();
        }
    }
}

impl Drop for VsyncPacer {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().expect("vsync mutex poisoned");
        st.stopped = true;
        cvar.notify_one();
    }
}

struct WindowState {
    scale_factor: f32,
    proxy: AppProxy<AppEvent>,
    tracking_mouse: AtomicBool,
    cursor: HCURSOR,
}

struct WinWindow {
    hwnd: HWND,
    state: *mut WindowState,
}

impl WinWindow {
    fn new(geometry: MonitorGeometry, proxy: AppProxy<AppEvent>) -> Result<Self> {
        let class_name = to_wide(OsStr::new("TakeItOverlayWindow"));
        let title = to_wide(OsStr::new("TakeIt"));
        let hinstance =
            unsafe { GetModuleHandleW(None) }.context("failed to acquire Win32 module handle")?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                geometry.x,
                geometry.y,
                geometry.pixel_width as i32,
                geometry.pixel_height as i32,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
        }
        .with_context(|| format!("failed to create Win32 overlay window {}", geometry.id))?;

        let cursor = load_cursor(CursorIcon::Crosshair);
        let state = Box::into_raw(Box::new(WindowState {
            scale_factor: geometry.scale_factor.max(1.0),
            proxy,
            tracking_mouse: AtomicBool::new(false),
            cursor,
        }));
        unsafe {
            if let Err(err) = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                std::ptr::from_ref(&TRUE).cast(),
                size_of_val(&TRUE) as u32,
            ) {
                tracing::warn!("failed to disable overlay transitions: {err}");
            }
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                std::ptr::from_ref(&DWMWCP_DONOTROUND).cast(),
                size_of_val(&DWMWCP_DONOTROUND) as u32,
            );
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED,
            );
        }

        Ok(Self { hwnd, state })
    }

    fn set_visible(&self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    fn focus(&self) {
        unsafe {
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    fn set_cursor(&mut self, icon: CursorIcon) {
        let cursor = load_cursor(icon);
        unsafe {
            (*self.state).cursor = cursor;
            SetCursor(Some(cursor));
        }
    }
}

impl Drop for WinWindow {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            drop(Box::from_raw(self.state));
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &*ptr };

    match msg {
        WM_CLOSE => {
            state.proxy.send(AppEvent::OverlayCloseRequested);
            LRESULT(0)
        }
        WM_PAINT => {
            unsafe {
                let _ = ValidateRect(Some(hwnd), None);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == 1 {
                unsafe { SetCursor(Some(state.cursor)) };
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            state
                .proxy
                .send(OverlayInput(Event::WindowFocused(msg == WM_SETFOCUS)));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !state.tracking_mouse.swap(true, Ordering::AcqRel) {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            let pos = unpack_pos(lparam, state.scale_factor);
            state.proxy.send(OverlayInput(Event::PointerMoved(pos)));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.tracking_mouse.store(false, Ordering::Release);
            state.proxy.send(OverlayInput(Event::PointerGone));
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP => {
            let pressed = msg == WM_LBUTTONDOWN;
            unsafe {
                if pressed {
                    SetCapture(hwnd);
                } else {
                    let _ = ReleaseCapture();
                }
            }
            emit_button(state, lparam, PointerButton::Primary, pressed);
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_RBUTTONUP => {
            emit_button(
                state,
                lparam,
                PointerButton::Secondary,
                msg == WM_RBUTTONDOWN,
            );
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let key = if vk == VK_ESCAPE.0 {
                Key::Escape
            } else if vk == VK_RETURN.0 {
                Key::Enter
            } else {
                return LRESULT(0);
            };
            state.proxy.send(OverlayInput(key_down(key)));
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn emit_button(state: &WindowState, lparam: LPARAM, button: PointerButton, pressed: bool) {
    state.proxy.send(OverlayInput(Event::PointerButton {
        pos: unpack_pos(lparam, state.scale_factor),
        button,
        pressed,
        modifiers: Modifiers::NONE,
    }));
}

/// Convert signed client pixels to egui points. Drags can extend past the window edges.
fn unpack_pos(lparam: LPARAM, scale_factor: f32) -> Pos2 {
    let raw_x = (lparam.0 & 0xFFFF) as i16 as f32;
    let raw_y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    pos2(raw_x / scale_factor, raw_y / scale_factor)
}

fn load_cursor(icon: CursorIcon) -> HCURSOR {
    let id = match icon {
        CursorIcon::Crosshair => IDC_CROSS,
        CursorIcon::PointingHand => IDC_HAND,
        CursorIcon::Grab | CursorIcon::Grabbing => IDC_SIZEALL,
        CursorIcon::ResizeHorizontal => IDC_SIZEWE,
        CursorIcon::ResizeVertical => IDC_SIZENS,
        CursorIcon::ResizeNwSe => IDC_SIZENWSE,
        CursorIcon::ResizeNeSw => IDC_SIZENESW,
        _ => IDC_ARROW,
    };
    unsafe { LoadCursorW(None, id) }.unwrap_or_default()
}

fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}
