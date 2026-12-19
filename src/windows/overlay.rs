use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;

use anyhow::{Context, Result};
use egui::{CursorIcon, Event, Key, Modifiers, PointerButton, Pos2, pos2};
use tracing::{error, trace};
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

use super::app::to_wide;
use super::capture::{self, CapturedMonitor};
use super::render::{D3d11Renderer, D3d11Target, DeviceCache};
use crate::capture::{CaptureOutcome, finish_action};
use crate::geometry::MonitorGeometry;
use crate::ui::{OverlayUi, UiEffects};

type EventCallback = Arc<dyn Fn(CaptureEvent) + Send + Sync>;

pub struct CaptureEvent(CaptureEventKind);

enum CaptureEventKind {
    Input(Event),
    RedrawRequested,
    CloseRequested,
}

pub struct CaptureHost {
    cache: DeviceCache,
    session: Option<Box<ActiveSession>>,
}

impl CaptureHost {
    pub fn new() -> Self {
        Self {
            cache: None,
            session: None,
        }
    }

    pub fn on_app_ready(&mut self) {}

    /// Render the undimmed screenshot before showing the window to avoid a blank first frame.
    pub fn start(&mut self, on_event: EventCallback) -> Result<()> {
        if self.session.is_some() {
            return Ok(());
        }

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || capture::capture_current(tx));
        // Initialize D3D11 while the capture thread reads the screen.
        let mut renderer =
            D3d11Renderer::new(&mut self.cache).context("failed to initialize overlay")?;

        let monitor = rx
            .recv()
            .context("capture thread exited without producing a monitor")?
            .context("failed to capture screen")?;
        let geom = monitor.geometry;

        let mut window = WinWindow::new(geom, Arc::clone(&on_event))?;
        let target = renderer.create_target(window.hwnd, geom.pixel_width, geom.pixel_height)?;
        renderer.upload_screenshot(&monitor)?;
        let output = renderer.find_output(geom);
        let pacer = VsyncPacer::new(output, on_event);

        let mut ui = OverlayUi::new(geom);
        let (frame, cursor) = ui.render_initial();
        window.set_cursor(cursor);
        renderer.render(&target, frame)?;

        window.set_visible(true);
        window.focus();
        ui.start_fade_in();
        pacer.request_redraw();

        self.session = Some(Box::new(ActiveSession {
            monitor,
            ui,
            pacer,
            target,
            window,
            renderer,
        }));
        trace!(id = geom.id, "Windows overlay opened");
        Ok(())
    }

    pub fn handle_event(&mut self, event: CaptureEvent) -> Option<CaptureOutcome> {
        let outcome = match event.0 {
            CaptureEventKind::Input(input) => self.session.as_mut()?.handle_input(input),
            CaptureEventKind::RedrawRequested => self.session.as_mut()?.render(),
            CaptureEventKind::CloseRequested => {
                self.session = None;
                return None;
            }
        };
        if outcome.is_some() {
            // Drop the overlay before export or pinning.
            self.session = None;
        }
        outcome
    }

    pub fn cancel(&mut self) {
        self.session = None;
    }
}

struct ActiveSession {
    monitor: CapturedMonitor,
    ui: OverlayUi,
    pacer: VsyncPacer,
    target: D3d11Target,
    window: WinWindow,
    // Drop the surface target before the renderer commits its removal.
    renderer: D3d11Renderer,
}

impl Drop for ActiveSession {
    fn drop(&mut self) {
        self.window.set_visible(false);
    }
}

impl ActiveSession {
    fn handle_input(&mut self, event: Event) -> Option<CaptureOutcome> {
        let effects = self.ui.handle_input(event);
        self.apply_effects(effects)
    }

    fn render(&mut self) -> Option<CaptureOutcome> {
        let (frame, effects) = self.ui.render();
        if let Some(frame) = frame
            && let Err(err) = self.renderer.render(&self.target, frame)
        {
            error!("overlay render failed: {err:#}");
        }
        self.apply_effects(effects)
    }

    fn apply_effects(&mut self, effects: UiEffects) -> Option<CaptureOutcome> {
        if let Some(cursor) = effects.cursor {
            self.window.set_cursor(cursor);
        }
        if let Some(action) = effects.action {
            return Some(finish_action(action, self.monitor.geometry, |region| {
                self.monitor.crop(region)
            }));
        }
        if effects.redraw {
            self.pacer.request_redraw();
        }
        None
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
    fn new(output: Option<IDXGIOutput>, on_event: EventCallback) -> Self {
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
                on_event(CaptureEvent(CaptureEventKind::RedrawRequested));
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
    on_event: EventCallback,
    tracking_mouse: AtomicBool,
    cursor: HCURSOR,
}

struct WinWindow {
    hwnd: HWND,
    state: *mut WindowState,
}

impl WinWindow {
    fn new(geometry: MonitorGeometry, on_event: EventCallback) -> Result<Self> {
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
            (state.on_event)(CaptureEvent(CaptureEventKind::CloseRequested));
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
            (state.on_event)(CaptureEvent(CaptureEventKind::Input(Event::WindowFocused(
                msg == WM_SETFOCUS,
            ))));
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
            (state.on_event)(CaptureEvent(CaptureEventKind::Input(Event::PointerMoved(
                pos,
            ))));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.tracking_mouse.store(false, Ordering::Release);
            (state.on_event)(CaptureEvent(CaptureEventKind::Input(Event::PointerGone)));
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
            (state.on_event)(CaptureEvent(CaptureEventKind::Input(key_down(key))));
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn key_down(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

fn emit_button(state: &WindowState, lparam: LPARAM, button: PointerButton, pressed: bool) {
    (state.on_event)(CaptureEvent(CaptureEventKind::Input(
        Event::PointerButton {
            pos: unpack_pos(lparam, state.scale_factor),
            button,
            pressed,
            modifiers: Modifiers::NONE,
        },
    )));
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
