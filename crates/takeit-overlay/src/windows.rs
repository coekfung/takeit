use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use takeit_gfx::{D3d11Gpu, D3d11Target};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmFlush,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIFactory, IDXGIOutput};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT,
    TrackMouseEvent, VK_A, VK_C, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RETURN, VK_RWIN,
    VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetCursorPos, GetWindowLongPtrW,
    HCURSOR, HWND_TOPMOST, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW,
    IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, KillTimer, LoadCursorW, PostMessageW, RegisterClassW,
    SW_HIDE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SetCursor, SetForegroundWindow,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_APP, WM_CLOSE, WM_KEYDOWN, WM_KEYUP,
    WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WNDCLASSW,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WindowFromPoint,
};
use windows::core::{BOOL, Interface, PCWSTR};

use crate::{
    CursorIcon, Key, Modifiers, MouseButton, OverlayControl, OverlayEvent, OverlayHandler,
};

const WM_OVERLAY_VSYNC: u32 = WM_APP + 1;
const REDRAW_TIMER_ID: usize = 1;

pub(crate) struct Control<'a> {
    state: &'a WindowState,
}

impl Control<'_> {
    pub(crate) fn set_cursor(&self, icon: CursorIcon) {
        self.state.set_cursor(icon);
    }

    pub(crate) fn request_redraw(&self) {
        self.state.request_redraw();
    }

    pub(crate) fn request_redraw_after(&self, delay: Duration) {
        self.state.request_redraw_after(delay);
    }

    pub(crate) fn close(&self) {
        if !self.state.closed.replace(true) {
            self.state.hide_and_stop();
        }
    }
}

pub(crate) struct Pending {
    hwnd: HWND,
    monitor_rect: RECT,
    scale_factor: f32,
    logical_size: (f32, f32),
    target: Option<D3d11Target>,
    output: Option<IDXGIOutput>,
    cursor_icon: Cell<CursorIcon>,
    cursor: Cell<HCURSOR>,
}

impl Pending {
    pub(crate) fn new(display_id: u32, gpu: &D3d11Gpu) -> Result<Self> {
        let (hmonitor, rc) = monitor_for_display(display_id)?;
        let width = u32::try_from(rc.right - rc.left)
            .ok()
            .filter(|&w| w > 0)
            .with_context(|| format!("invalid monitor width for display {display_id}"))?;
        let height = u32::try_from(rc.bottom - rc.top)
            .ok()
            .filter(|&h| h > 0)
            .with_context(|| format!("invalid monitor height for display {display_id}"))?;
        let hwnd = create_overlay_hwnd(rc.left, rc.top, width, height)?;
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let scale_factor = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
        let target = match gpu.create_target(hwnd, width, height) {
            Ok(target) => target,
            Err(err) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(err);
            }
        };
        let output = find_output(gpu.device(), hmonitor);
        Ok(Self {
            hwnd,
            monitor_rect: rc,
            scale_factor,
            logical_size: (width as f32 / scale_factor, height as f32 / scale_factor),
            target: Some(target),
            output,
            cursor_icon: Cell::new(CursorIcon::Crosshair),
            cursor: Cell::new(load_cursor(CursorIcon::Crosshair)),
        })
    }

    pub(crate) fn target(&self) -> &D3d11Target {
        self.target
            .as_ref()
            .expect("pending overlay missing target")
    }

    pub(crate) fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    pub(crate) fn logical_size(&self) -> (f32, f32) {
        self.logical_size
    }

    pub(crate) fn pointer_pos(&self) -> Option<(f32, f32)> {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt) }.ok()?;
        let rc = self.monitor_rect;
        if pt.x < rc.left || pt.x > rc.right || pt.y < rc.top || pt.y > rc.bottom {
            return None;
        }
        Some((
            (pt.x - rc.left) as f32 / self.scale_factor,
            (pt.y - rc.top) as f32 / self.scale_factor,
        ))
    }

    pub(crate) fn set_cursor(&self, icon: CursorIcon) {
        if self.cursor_icon.replace(icon) != icon {
            self.cursor.set(load_cursor(icon));
        }
    }

    pub(crate) fn show(mut self, handler: Box<dyn OverlayHandler>) -> Window {
        let hwnd = std::mem::take(&mut self.hwnd);
        let target = self.target.take();
        let output = self.output.take();
        let pacer = VsyncPacer::new(output, hwnd);
        let state = Box::into_raw(Box::new(WindowState {
            hwnd,
            scale_factor: self.scale_factor,
            logical_size: self.logical_size,
            pacer,
            target,
            handler: RefCell::new(Some(handler)),
            tracking_mouse: Cell::new(false),
            cursor_icon: Cell::new(self.cursor_icon.get()),
            cursor: Cell::new(self.cursor.get()),
            redraw_timer_armed: Cell::new(false),
            closed: Cell::new(false),
        }));
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
        Window { hwnd, state }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.target.take();
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

pub(crate) struct Window {
    hwnd: HWND,
    state: *mut WindowState,
}

impl Window {
    pub(crate) fn scale_factor(&self) -> f32 {
        unsafe { &*self.state }.scale_factor
    }

    pub(crate) fn logical_size(&self) -> (f32, f32) {
        unsafe { &*self.state }.logical_size
    }

    pub(crate) fn set_cursor(&self, icon: CursorIcon) {
        unsafe { &*self.state }.set_cursor(icon);
    }

    pub(crate) fn request_redraw(&self) {
        unsafe { &*self.state }.request_redraw();
    }

    pub(crate) fn waker(&self) -> Waker {
        unsafe { &*self.state }.pacer.waker()
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
        }
        let mut state = unsafe { Box::from_raw(self.state) };
        // Stop VSync before destroying the window and drop the DirectComposition target
        // before dropping the handler (which owns the D3D11Gpu that commits and trims).
        state.cancel_redraw_timer();
        state.pacer.stop();
        state.target.take();
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        state.handler.borrow_mut().take();
    }
}

struct WindowState {
    hwnd: HWND,
    scale_factor: f32,
    logical_size: (f32, f32),
    pacer: VsyncPacer,
    target: Option<D3d11Target>,
    handler: RefCell<Option<Box<dyn OverlayHandler>>>,
    tracking_mouse: Cell<bool>,
    cursor_icon: Cell<CursorIcon>,
    cursor: Cell<HCURSOR>,
    redraw_timer_armed: Cell<bool>,
    closed: Cell<bool>,
}

impl WindowState {
    fn set_cursor(&self, icon: CursorIcon) {
        if self.cursor_icon.replace(icon) != icon {
            self.cursor.set(load_cursor(icon));
        }
        self.apply_cursor();
    }

    fn apply_cursor(&self) {
        if self.closed.get() {
            return;
        }
        let mut pt = POINT::default();
        let over_window = unsafe { GetCapture() } == self.hwnd
            || (unsafe { GetCursorPos(&mut pt) }.is_ok()
                && unsafe { WindowFromPoint(pt) } == self.hwnd);
        if over_window {
            unsafe { SetCursor(Some(self.cursor.get())) };
        }
    }

    fn request_redraw(&self) {
        self.cancel_redraw_timer();
        if !self.closed.get() {
            self.pacer.request_redraw();
        }
    }

    fn request_redraw_after(&self, delay: Duration) {
        if delay.is_zero() {
            self.request_redraw();
            return;
        }
        self.cancel_redraw_timer();
        if self.closed.get() {
            return;
        }
        let ms = delay.as_millis().min(i32::MAX as u128) as u32;
        if ms == 0 {
            self.request_redraw();
            return;
        }
        let armed = unsafe { SetTimer(Some(self.hwnd), REDRAW_TIMER_ID, ms, None) } != 0;
        self.redraw_timer_armed.set(armed);
    }

    fn cancel_redraw_timer(&self) {
        if self.redraw_timer_armed.replace(false) {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), REDRAW_TIMER_ID);
            }
        }
    }

    fn dispatch_event(&self, event: OverlayEvent) {
        if self.closed.get() {
            return;
        }
        if let Ok(mut guard) = self.handler.try_borrow_mut()
            && let Some(handler) = guard.as_deref_mut()
        {
            let ctx = OverlayControl {
                inner: Control { state: self },
            };
            handler.on_event(&ctx, event);
        }
    }

    fn dispatch_redraw(&self) {
        self.cancel_redraw_timer();
        if self.closed.get() {
            return;
        }
        let Some(target) = self.target.as_ref() else {
            return;
        };
        if let Ok(mut guard) = self.handler.try_borrow_mut()
            && let Some(handler) = guard.as_deref_mut()
        {
            let ctx = OverlayControl {
                inner: Control { state: self },
            };
            handler.on_redraw(&ctx, target);
        }
    }

    fn hide_and_stop(&self) {
        self.cancel_redraw_timer();
        self.pacer.stop();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

struct VsyncState {
    armed: bool,
    stopped: bool,
}

#[derive(Clone)]
pub(crate) struct Waker {
    state: Arc<(Mutex<VsyncState>, Condvar)>,
}

impl Waker {
    pub(crate) fn request_redraw(&self) {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().expect("vsync mutex poisoned");
        if !st.armed && !st.stopped {
            st.armed = true;
            cvar.notify_one();
        }
    }
}

struct VsyncPacer {
    waker: Waker,
}

impl VsyncPacer {
    fn new(output: Option<IDXGIOutput>, hwnd: HWND) -> Self {
        let state = Arc::new((
            Mutex::new(VsyncState {
                armed: false,
                stopped: false,
            }),
            Condvar::new(),
        ));
        let worker_state = Arc::clone(&state);
        let hwnd_raw = hwnd.0 as isize;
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
                let mut st = lock.lock().expect("vsync mutex poisoned");
                if st.stopped {
                    return;
                }
                st.armed = false;
                let target_hwnd = HWND(hwnd_raw as *mut c_void);
                if unsafe {
                    PostMessageW(Some(target_hwnd), WM_OVERLAY_VSYNC, WPARAM(0), LPARAM(0))
                }
                .is_err()
                {
                    st.stopped = true;
                    return;
                }
            }
        });
        Self {
            waker: Waker { state },
        }
    }

    fn waker(&self) -> Waker {
        self.waker.clone()
    }

    fn request_redraw(&self) {
        self.waker.request_redraw();
    }

    fn stop(&self) {
        let (lock, cvar) = &*self.waker.state;
        let mut st = lock.lock().expect("vsync mutex poisoned");
        st.stopped = true;
        cvar.notify_one();
    }
}

impl Drop for VsyncPacer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn create_overlay_hwnd(x: i32, y: i32, width: u32, height: u32) -> Result<HWND> {
    let class_name = to_wide("TakeItOverlayWindow");
    let title = to_wide("TakeIt");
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
            x,
            y,
            width as i32,
            height as i32,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .context("failed to create Win32 overlay window")?;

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

    Ok(hwnd)
}

fn monitor_for_display(display_id: u32) -> Result<(HMONITOR, RECT)> {
    struct Search {
        target: u32,
        found: Option<HMONITOR>,
    }

    unsafe extern "system" fn enum_proc(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let search = unsafe { &mut *(data.0 as *mut Search) };
        if hmonitor.0 as u32 == search.target {
            search.found = Some(hmonitor);
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut search = Search {
        target: display_id,
        found: None,
    };
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM(std::ptr::from_mut(&mut search) as isize),
        );
    }
    let hmonitor = search
        .found
        .with_context(|| format!("display {display_id} not found"))?;
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(hmonitor, &mut info) }.as_bool() {
        bail!("GetMonitorInfoW failed for display {display_id}");
    }
    Ok((hmonitor, info.rcMonitor))
}

fn find_output(device: &ID3D11Device, hmonitor: HMONITOR) -> Option<IDXGIOutput> {
    let dxgi_device: IDXGIDevice = device.cast().ok()?;
    let adapter = unsafe { dxgi_device.GetAdapter() }.ok()?;
    let factory: IDXGIFactory = unsafe { adapter.GetParent() }.ok()?;
    let mut adapter_idx = 0;
    while let Ok(adapter) = unsafe { factory.EnumAdapters(adapter_idx) } {
        let mut output_idx = 0;
        while let Ok(output) = unsafe { adapter.EnumOutputs(output_idx) } {
            if let Ok(output_desc) = unsafe { output.GetDesc() }
                && output_desc.Monitor == hmonitor
            {
                return Some(output);
            }
            output_idx += 1;
        }
        adapter_idx += 1;
    }
    None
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

    if state.closed.get() {
        return match msg {
            WM_CLOSE | WM_OVERLAY_VSYNC | WM_TIMER => LRESULT(0),
            WM_PAINT => {
                unsafe {
                    let _ = ValidateRect(Some(hwnd), None);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        };
    }

    match msg {
        WM_CLOSE => {
            state.dispatch_event(OverlayEvent::CloseRequested);
            LRESULT(0)
        }
        WM_OVERLAY_VSYNC => {
            state.dispatch_redraw();
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == REDRAW_TIMER_ID => {
            state.request_redraw();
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
                unsafe { SetCursor(Some(state.cursor.get())) };
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            state.dispatch_event(OverlayEvent::Focused(msg == WM_SETFOCUS));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !state.tracking_mouse.replace(true) {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            let (x, y) = unpack_pos(lparam, state.scale_factor);
            state.dispatch_event(OverlayEvent::PointerMoved { x, y });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.tracking_mouse.set(false);
            state.dispatch_event(OverlayEvent::PointerLeft);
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
            emit_button(state, lparam, MouseButton::Left, pressed);
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_RBUTTONUP => {
            emit_button(state, lparam, MouseButton::Right, msg == WM_RBUTTONDOWN);
            LRESULT(0)
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            let vk = wparam.0 as u16;
            let pressed = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
            let is_sys = matches!(msg, WM_SYSKEYDOWN | WM_SYSKEYUP);
            if vk == VK_SHIFT.0
                || vk == VK_CONTROL.0
                || vk == VK_MENU.0
                || vk == VK_LWIN.0
                || vk == VK_RWIN.0
            {
                let is_repeat = pressed && (lparam.0 & (1 << 30)) != 0;
                if !is_repeat {
                    state.dispatch_event(OverlayEvent::ModifiersChanged(current_modifiers()));
                }
                return if is_sys {
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                } else {
                    LRESULT(0)
                };
            }
            if is_sys {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            let key = if vk == VK_ESCAPE.0 {
                Key::Escape
            } else if vk == VK_RETURN.0 {
                Key::Enter
            } else if vk == VK_A.0 {
                Key::A
            } else if vk == VK_C.0 {
                Key::C
            } else {
                return LRESULT(0);
            };
            state.dispatch_event(OverlayEvent::Key {
                key,
                pressed,
                modifiers: current_modifiers(),
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn emit_button(state: &WindowState, lparam: LPARAM, button: MouseButton, pressed: bool) {
    let (x, y) = unpack_pos(lparam, state.scale_factor);
    state.dispatch_event(OverlayEvent::MouseButton {
        button,
        pressed,
        x,
        y,
        modifiers: current_modifiers(),
    });
}

fn current_modifiers() -> Modifiers {
    let down = |vk: u16| unsafe { GetKeyState(i32::from(vk)) } < 0;
    Modifiers {
        shift: down(VK_SHIFT.0),
        ctrl: down(VK_CONTROL.0),
        alt: down(VK_MENU.0),
        command: down(VK_LWIN.0) || down(VK_RWIN.0),
    }
}

/// Convert signed client pixels to logical points. Drags can extend past the window edges.
fn unpack_pos(lparam: LPARAM, scale_factor: f32) -> (f32, f32) {
    let raw_x = (lparam.0 & 0xFFFF) as i16 as f32;
    let raw_y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    (raw_x / scale_factor, raw_y / scale_factor)
}

fn load_cursor(icon: CursorIcon) -> HCURSOR {
    let id = match icon {
        CursorIcon::Crosshair => IDC_CROSS,
        CursorIcon::PointingHand => IDC_HAND,
        CursorIcon::Text => IDC_IBEAM,
        CursorIcon::Grab | CursorIcon::Grabbing => IDC_SIZEALL,
        CursorIcon::ResizeHorizontal => IDC_SIZEWE,
        CursorIcon::ResizeVertical => IDC_SIZENS,
        CursorIcon::ResizeNwSe => IDC_SIZENWSE,
        CursorIcon::ResizeNeSw => IDC_SIZENESW,
        CursorIcon::Default => IDC_ARROW,
    };
    unsafe { LoadCursorW(None, id) }.unwrap_or_default()
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
