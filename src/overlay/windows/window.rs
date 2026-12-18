use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use egui::{CursorIcon, PointerButton};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, TRUE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
    VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetForegroundWindow,
    GetWindowLongPtrW, HCURSOR, HWND_TOPMOST, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_SIZEALL,
    IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, LoadCursorW, RegisterClassW, SW_HIDE,
    SW_SHOW, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SetCursor, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_CLOSE, WM_KEYDOWN, WM_KILLFOCUS,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SETFOCUS, WNDCLASSW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::PCWSTR;

use crate::capture::MonitorGeometry;
use crate::overlay::{OverlayEvent, OverlayKey, SurfaceId};

type EventCallback = Arc<dyn Fn(SurfaceId, OverlayEvent) + Send + Sync>;

struct WindowState {
    surface_id: SurfaceId,
    scale_factor: f32,
    on_event: EventCallback,
    tracking_mouse: AtomicBool,
    cursor: HCURSOR,
}

pub(super) struct WinWindow {
    hwnd: HWND,
    state: *mut WindowState,
}

impl WinWindow {
    pub(super) fn new(
        surface_id: SurfaceId,
        geometry: MonitorGeometry,
        on_event: EventCallback,
    ) -> Result<Self> {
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
            surface_id,
            scale_factor: geometry.scale_factor.max(1.0),
            on_event,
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

    pub(super) fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub(super) fn set_visible(&self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    pub(super) fn request_redraw(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub(super) fn focus(&self, force: bool) {
        unsafe {
            if force || GetForegroundWindow() != self.hwnd {
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(Some(self.hwnd));
            }
        }
    }

    pub(super) fn set_cursor(&mut self, icon: CursorIcon) {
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
            (state.on_event)(state.surface_id, OverlayEvent::CloseRequested);
            LRESULT(0)
        }
        WM_PAINT => {
            unsafe {
                let _ = ValidateRect(Some(hwnd), None);
            }
            (state.on_event)(state.surface_id, OverlayEvent::RedrawRequested);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == 1 {
                unsafe { SetCursor(Some(state.cursor)) };
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SETFOCUS => {
            (state.on_event)(state.surface_id, OverlayEvent::Focused(true));
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            (state.on_event)(state.surface_id, OverlayEvent::Focused(false));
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
                (state.on_event)(state.surface_id, OverlayEvent::PointerEntered);
            }
            let (x, y) = unpack_pos(lparam, state.scale_factor);
            (state.on_event)(state.surface_id, OverlayEvent::PointerMoved { x, y });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.tracking_mouse.store(false, Ordering::Release);
            (state.on_event)(state.surface_id, OverlayEvent::PointerLeft);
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
                Some(OverlayKey::Escape)
            } else if vk == VK_RETURN.0 {
                Some(OverlayKey::Enter)
            } else {
                None
            };
            if let Some(key) = key {
                (state.on_event)(state.surface_id, OverlayEvent::KeyDown { key });
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn emit_button(state: &WindowState, lparam: LPARAM, button: PointerButton, pressed: bool) {
    let (x, y) = unpack_pos(lparam, state.scale_factor);
    (state.on_event)(
        state.surface_id,
        OverlayEvent::PointerButton {
            x,
            y,
            button,
            pressed,
        },
    );
}

fn unpack_pos(lparam: LPARAM, scale_factor: f32) -> (f32, f32) {
    let raw_x = (lparam.0 & 0xFFFF) as i16 as f32;
    let raw_y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    (raw_x / scale_factor, raw_y / scale_factor)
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
