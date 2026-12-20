use std::cell::Cell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::slice;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection,
    CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, EnumDisplayMonitors,
    FillRect, GetMonitorInfoW, HALFTONE, HBITMAP, HDC, HGDIOBJ, HMONITOR, InvalidateRect,
    MONITORINFO, PAINTSTRUCT, SRCCOPY, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_C, VK_CONTROL, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CS_DROPSHADOW, CS_HREDRAW, CS_VREDRAW, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyMenu, DestroyWindow, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW,
    GetWindowRect, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTLEFT, HTRIGHT, HTTOP,
    HTTOPLEFT, HTTOPRIGHT, IDC_ARROW, LoadCursorW, MF_SEPARATOR, MF_STRING, RegisterClassW,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, WA_INACTIVE,
    WM_ACTIVATE, WM_CLOSE, WM_CONTEXTMENU, WM_DPICHANGED, WM_ENTERSIZEMOVE, WM_ERASEBKGND,
    WM_EXITSIZEMOVE, WM_KEYDOWN, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCRBUTTONUP, WM_PAINT,
    WM_SIZING, WMSZ_BOTTOM, WMSZ_BOTTOMLEFT, WMSZ_BOTTOMRIGHT, WMSZ_LEFT, WMSZ_RIGHT, WMSZ_TOP,
    WMSZ_TOPLEFT, WMSZ_TOPRIGHT, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR};

use crate::{
    EventCallback, FOCUS_BORDER_RGB, FOCUS_BORDER_WIDTH, MenuCommand, PinDesc, PinEvent, PinLabels,
    min_size_for,
};

const RESIZE_MARGIN: f64 = 8.0;
const UNFOCUSED_BORDER_RGB: (u8, u8, u8) = (80, 80, 86);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResizeEdge {
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Top-left origin rectangle (`left < right`, `top < bottom`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct PinRect {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl PinRect {
    fn width(self) -> f64 {
        self.right - self.left
    }

    fn height(self) -> f64 {
        self.bottom - self.top
    }

    fn center_x(self) -> f64 {
        (self.left + self.right) * 0.5
    }

    fn center_y(self) -> f64 {
        (self.top + self.bottom) * 0.5
    }
}

struct DibBuffer {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
}

impl DibBuffer {
    fn new(width: u32, height: u32, rgba: &[u8]) -> Result<Self> {
        let width = i32::try_from(width).context("pin image width overflow")?;
        let height = i32::try_from(height).context("pin image height overflow")?;
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits = std::ptr::null_mut();
        let bitmap = unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }
            .context("failed to create DIB section for pin")?;
        if bits.is_null() {
            unsafe {
                let _ = DeleteObject(bitmap.into());
            }
            bail!("CreateDIBSection returned a null pixel buffer");
        }

        let dst = unsafe { slice::from_raw_parts_mut(bits.cast::<u8>(), rgba.len()) };
        for (src_px, dst_px) in rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<4>().0)
        {
            dst_px[0] = src_px[2];
            dst_px[1] = src_px[1];
            dst_px[2] = src_px[0];
            dst_px[3] = 255;
        }

        let mem_dc = unsafe { CreateCompatibleDC(None) };
        if mem_dc.is_invalid() {
            unsafe {
                let _ = DeleteObject(bitmap.into());
            }
            bail!("failed to create compatible DC for pin");
        }
        let old_obj = unsafe { SelectObject(mem_dc, bitmap.into()) };
        Ok(Self {
            mem_dc,
            bitmap,
            old_obj,
        })
    }
}

impl Drop for DibBuffer {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteDC(self.mem_dc);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

struct WindowState {
    on_event: EventCallback,
    labels: PinLabels,
    dib: DibBuffer,
    img_w: i32,
    img_h: i32,
    base_dpi: u32,
    dpi: Cell<u32>,
    focused: Cell<bool>,
    sizing_start: Cell<Option<PinRect>>,
}

impl WindowState {
    fn actual_size(&self) -> (f64, f64) {
        let scale = f64::from(self.dpi.get()) / f64::from(self.base_dpi);
        (
            (f64::from(self.img_w) * scale).max(1.0),
            (f64::from(self.img_h) * scale).max(1.0),
        )
    }
}

pub(crate) struct PinWindow {
    hwnd: HWND,
    state: *mut WindowState,
}

impl PinWindow {
    pub(crate) fn open(desc: PinDesc<'_>, on_event: EventCallback) -> Result<Self> {
        let rc = monitor_rect_for_display(desc.display_id)?;
        let dib = DibBuffer::new(desc.width, desc.height, desc.rgba)?;

        let class_name = to_wide(OsStr::new("TakeItPinWindow"));
        let title = to_wide(OsStr::new("TakeIt Pin"));
        let hinstance =
            unsafe { GetModuleHandleW(None) }.context("failed to acquire Win32 module handle")?;
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DROPSHADOW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            hCursor: cursor,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }

        let scale_x = f64::from(rc.right - rc.left) / f64::from(desc.source_size.0.max(1));
        let scale_y = f64::from(rc.bottom - rc.top) / f64::from(desc.source_size.1.max(1));
        let x = rc.left + (f64::from(desc.region.x) * scale_x).round() as i32;
        let y = rc.top + (f64::from(desc.region.y) * scale_y).round() as i32;
        let width = (f64::from(desc.region.width) * scale_x).round().max(1.0) as i32;
        let height = (f64::from(desc.region.height) * scale_y).round().max(1.0) as i32;

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                x,
                y,
                width,
                height,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
        }
        .context("failed to create Win32 pin window")?;

        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let base_dpi = if dpi > 0 { dpi } else { 96 };

        let state = Box::into_raw(Box::new(WindowState {
            on_event,
            labels: desc.labels,
            dib,
            img_w: desc.width as i32,
            img_h: desc.height as i32,
            base_dpi,
            dpi: Cell::new(base_dpi),
            focused: Cell::new(false),
            sizing_start: Cell::new(None),
        }));

        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                std::ptr::from_ref(&DWMWCP_DONOTROUND).cast(),
                size_of_val(&DWMWCP_DONOTROUND) as u32,
            );
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }

        Ok(Self { hwnd, state })
    }
}

impl Drop for PinWindow {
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
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WindowState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &*ptr };

    match msg {
        WM_CLOSE => {
            (state.on_event)(PinEvent::Close);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_ACTIVATE => {
            let focused = (wparam.0 & 0xFFFF) as u32 != WA_INACTIVE;
            if state.focused.replace(focused) != focused {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_NCHITTEST => {
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
                return LRESULT(HTCAPTION as isize);
            }
            let sx = (lparam.0 & 0xFFFF) as i16 as f64;
            let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as f64;
            let margin = RESIZE_MARGIN * f64::from(state.dpi.get()) / 96.0;
            let hit = match hit_test_edge(
                sx - f64::from(rect.left),
                sy - f64::from(rect.top),
                f64::from(rect.right - rect.left),
                f64::from(rect.bottom - rect.top),
                margin,
            ) {
                None => HTCAPTION,
                Some(ResizeEdge::Left) => HTLEFT,
                Some(ResizeEdge::Right) => HTRIGHT,
                Some(ResizeEdge::Top) => HTTOP,
                Some(ResizeEdge::Bottom) => HTBOTTOM,
                Some(ResizeEdge::TopLeft) => HTTOPLEFT,
                Some(ResizeEdge::TopRight) => HTTOPRIGHT,
                Some(ResizeEdge::BottomLeft) => HTBOTTOMLEFT,
                Some(ResizeEdge::BottomRight) => HTBOTTOMRIGHT,
            };
            LRESULT(hit as isize)
        }
        WM_NCLBUTTONDBLCLK => LRESULT(0),
        WM_ENTERSIZEMOVE => {
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
                state.sizing_start.set(Some(rect_to_pin_rect(rect)));
            }
            LRESULT(0)
        }
        WM_EXITSIZEMOVE => {
            state.sizing_start.set(None);
            LRESULT(0)
        }
        WM_SIZING => {
            let Some(edge) = edge_from_wmsz(wparam.0 as u32) else {
                return LRESULT(0);
            };
            let rect = unsafe { &mut *(lparam.0 as *mut RECT) };
            let start = state
                .sizing_start
                .get()
                .unwrap_or_else(|| rect_to_pin_rect(*rect));
            let (cand_w, cand_h) = candidate_size_from_rect(start, edge, rect_to_pin_rect(*rect));
            let (base_w, base_h) = state.actual_size();
            let next = resize_proportional(start, edge, cand_w, cand_h, base_w, base_h);
            *rect = pin_rect_to_rect(next);
            LRESULT(1)
        }
        WM_DPICHANGED => {
            let new_dpi = ((wparam.0 & 0xFFFF) as u32).max(96);
            state.dpi.set(new_dpi);
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if !hdc.is_invalid() {
                paint_pin(hwnd, hdc, state);
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                (state.on_event)(PinEvent::Close);
            } else if vk == VK_C.0
                && (unsafe { GetKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000) != 0
            {
                (state.on_event)(PinEvent::Copy);
            }
            LRESULT(0)
        }
        WM_NCRBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            show_context_menu(hwnd, state, x, y);
            LRESULT(0)
        }
        WM_CONTEXTMENU => {
            let mut x = (lparam.0 & 0xFFFF) as i16 as i32;
            let mut y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if x == -1 && y == -1 {
                let mut rect = RECT::default();
                if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
                    x = (rect.left + rect.right) / 2;
                    y = (rect.top + rect.bottom) / 2;
                }
            }
            show_context_menu(hwnd, state, x, y);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn paint_pin(hwnd: HWND, hdc: HDC, state: &WindowState) {
    let mut rc = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
        return;
    }
    let dst_w = rc.right - rc.left;
    let dst_h = rc.bottom - rc.top;
    if dst_w <= 0 || dst_h <= 0 {
        return;
    }

    unsafe {
        if dst_w == state.img_w && dst_h == state.img_h {
            let _ = BitBlt(
                hdc,
                0,
                0,
                dst_w,
                dst_h,
                Some(state.dib.mem_dc),
                0,
                0,
                SRCCOPY,
            );
        } else {
            let _ = SetStretchBltMode(hdc, HALFTONE);
            let _ = SetBrushOrgEx(hdc, 0, 0, None);
            let _ = StretchBlt(
                hdc,
                0,
                0,
                dst_w,
                dst_h,
                Some(state.dib.mem_dc),
                0,
                0,
                state.img_w,
                state.img_h,
                SRCCOPY,
            );
        }
    }

    if state.focused.get() {
        let thickness = (FOCUS_BORDER_WIDTH * f64::from(state.dpi.get()) / 96.0)
            .round()
            .max(2.0) as i32;
        let (r, g, b) = FOCUS_BORDER_RGB;
        draw_border(hdc, dst_w, dst_h, thickness, rgb(r, g, b));
    } else {
        let (r, g, b) = UNFOCUSED_BORDER_RGB;
        draw_border(hdc, dst_w, dst_h, 1, rgb(r, g, b));
    }
}

fn draw_border(hdc: HDC, width: i32, height: i32, thickness: i32, color: COLORREF) {
    let t = thickness.min(width / 2).min(height / 2);
    if t <= 0 {
        return;
    }
    let brush = unsafe { CreateSolidBrush(color) };
    if brush.is_invalid() {
        return;
    }
    let strips = [
        RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: t,
        },
        RECT {
            left: 0,
            top: height - t,
            right: width,
            bottom: height,
        },
        RECT {
            left: 0,
            top: t,
            right: t,
            bottom: height - t,
        },
        RECT {
            left: width - t,
            top: t,
            right: width,
            bottom: height - t,
        },
    ];
    unsafe {
        for strip in &strips {
            let _ = FillRect(hdc, strip, brush);
        }
        let _ = DeleteObject(brush.into());
    }
}

fn show_context_menu(hwnd: HWND, state: &WindowState, x: i32, y: i32) {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let copy_label = to_wide(OsStr::new(&state.labels.copy));
    let save_label = to_wide(OsStr::new(&state.labels.save));
    let reset_label = to_wide(OsStr::new(&state.labels.reset_size));
    let close_label = to_wide(OsStr::new(&state.labels.close));

    unsafe {
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MenuCommand::Copy as usize,
            PCWSTR(copy_label.as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MenuCommand::Save as usize,
            PCWSTR(save_label.as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MenuCommand::ResetSize as usize,
            PCWSTR(reset_label.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MenuCommand::Close as usize,
            PCWSTR(close_label.as_ptr()),
        );
        let _ = SetForegroundWindow(hwnd);
    }

    let cmd =
        unsafe { TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, x, y, hwnd, None) };
    unsafe {
        let _ = DestroyMenu(menu);
    }

    match MenuCommand::from_tag(cmd.0 as isize) {
        Some(MenuCommand::Copy) => (state.on_event)(PinEvent::Copy),
        Some(MenuCommand::Save) => (state.on_event)(PinEvent::Save),
        Some(MenuCommand::ResetSize) => reset_size(hwnd, state),
        Some(MenuCommand::Close) => (state.on_event)(PinEvent::Close),
        None => {}
    }
}

fn reset_size(hwnd: HWND, state: &WindowState) {
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return;
    }
    let (base_w, base_h) = state.actual_size();
    let next = pin_rect_to_rect(reset_size_centered(rect_to_pin_rect(rect), base_w, base_h));
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            next.left,
            next.top,
            next.right - next.left,
            next.bottom - next.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn hit_test_edge(x: f64, y: f64, width: f64, height: f64, margin: f64) -> Option<ResizeEdge> {
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let m = margin.min(width / 4.0).min(height / 4.0);
    let left = x <= m;
    let right = x >= width - m;
    let top = y <= m;
    let bottom = y >= height - m;

    match (left, right, top, bottom) {
        (true, _, true, _) => Some(ResizeEdge::TopLeft),
        (_, true, true, _) => Some(ResizeEdge::TopRight),
        (true, _, _, true) => Some(ResizeEdge::BottomLeft),
        (_, true, _, true) => Some(ResizeEdge::BottomRight),
        (true, _, _, _) => Some(ResizeEdge::Left),
        (_, true, _, _) => Some(ResizeEdge::Right),
        (_, _, true, _) => Some(ResizeEdge::Top),
        (_, _, _, true) => Some(ResizeEdge::Bottom),
        _ => None,
    }
}

fn candidate_size_from_rect(start: PinRect, edge: ResizeEdge, proposed: PinRect) -> (f64, f64) {
    match edge {
        ResizeEdge::Left => (start.right - proposed.left, start.height()),
        ResizeEdge::Right => (proposed.right - start.left, start.height()),
        ResizeEdge::Top => (start.width(), start.bottom - proposed.top),
        ResizeEdge::Bottom => (start.width(), proposed.bottom - start.top),
        ResizeEdge::TopLeft => (start.right - proposed.left, start.bottom - proposed.top),
        ResizeEdge::TopRight => (proposed.right - start.left, start.bottom - proposed.top),
        ResizeEdge::BottomLeft => (start.right - proposed.left, proposed.bottom - start.top),
        ResizeEdge::BottomRight => (proposed.right - start.left, proposed.bottom - start.top),
    }
}

fn resize_proportional(
    start: PinRect,
    edge: ResizeEdge,
    cand_w: f64,
    cand_h: f64,
    base_w: f64,
    base_h: f64,
) -> PinRect {
    let aspect = base_w / base_h;
    let (min_w, min_h) = min_size_for(base_w, base_h);

    let (w, h) = match edge {
        ResizeEdge::Left | ResizeEdge::Right => {
            let w = cand_w.max(min_w);
            (w, w / aspect)
        }
        ResizeEdge::Top | ResizeEdge::Bottom => {
            let h = cand_h.max(min_h);
            (h * aspect, h)
        }
        ResizeEdge::TopLeft
        | ResizeEdge::TopRight
        | ResizeEdge::BottomLeft
        | ResizeEdge::BottomRight => {
            let h = ((cand_w * aspect + cand_h) / (aspect * aspect + 1.0)).max(min_h);
            (h * aspect, h)
        }
    };

    match edge {
        ResizeEdge::Left => {
            let top = start.center_y() - h * 0.5;
            PinRect {
                left: start.right - w,
                top,
                right: start.right,
                bottom: top + h,
            }
        }
        ResizeEdge::Right => {
            let top = start.center_y() - h * 0.5;
            PinRect {
                left: start.left,
                top,
                right: start.left + w,
                bottom: top + h,
            }
        }
        ResizeEdge::Top => {
            let left = start.center_x() - w * 0.5;
            PinRect {
                left,
                top: start.bottom - h,
                right: left + w,
                bottom: start.bottom,
            }
        }
        ResizeEdge::Bottom => {
            let left = start.center_x() - w * 0.5;
            PinRect {
                left,
                top: start.top,
                right: left + w,
                bottom: start.top + h,
            }
        }
        ResizeEdge::TopLeft => PinRect {
            left: start.right - w,
            top: start.bottom - h,
            right: start.right,
            bottom: start.bottom,
        },
        ResizeEdge::TopRight => PinRect {
            left: start.left,
            top: start.bottom - h,
            right: start.left + w,
            bottom: start.bottom,
        },
        ResizeEdge::BottomLeft => PinRect {
            left: start.right - w,
            top: start.top,
            right: start.right,
            bottom: start.top + h,
        },
        ResizeEdge::BottomRight => PinRect {
            left: start.left,
            top: start.top,
            right: start.left + w,
            bottom: start.top + h,
        },
    }
}

fn reset_size_centered(current: PinRect, target_w: f64, target_h: f64) -> PinRect {
    let left = current.center_x() - target_w * 0.5;
    let top = current.center_y() - target_h * 0.5;
    PinRect {
        left,
        top,
        right: left + target_w,
        bottom: top + target_h,
    }
}

fn edge_from_wmsz(wmsz: u32) -> Option<ResizeEdge> {
    match wmsz {
        WMSZ_LEFT => Some(ResizeEdge::Left),
        WMSZ_RIGHT => Some(ResizeEdge::Right),
        WMSZ_TOP => Some(ResizeEdge::Top),
        WMSZ_BOTTOM => Some(ResizeEdge::Bottom),
        WMSZ_TOPLEFT => Some(ResizeEdge::TopLeft),
        WMSZ_TOPRIGHT => Some(ResizeEdge::TopRight),
        WMSZ_BOTTOMLEFT => Some(ResizeEdge::BottomLeft),
        WMSZ_BOTTOMRIGHT => Some(ResizeEdge::BottomRight),
        _ => None,
    }
}

fn rect_to_pin_rect(r: RECT) -> PinRect {
    PinRect {
        left: f64::from(r.left),
        top: f64::from(r.top),
        right: f64::from(r.right),
        bottom: f64::from(r.bottom),
    }
}

fn pin_rect_to_rect(r: PinRect) -> RECT {
    RECT {
        left: r.left.round() as i32,
        top: r.top.round() as i32,
        right: r.right.round() as i32,
        bottom: r.bottom.round() as i32,
    }
}

fn monitor_rect_for_display(display_id: u32) -> Result<RECT> {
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
    Ok(info.rcMonitor)
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_detects_edges_corners_and_body() {
        assert_eq!(
            hit_test_edge(2.0, 2.0, 200.0, 100.0, 8.0),
            Some(ResizeEdge::TopLeft)
        );
        assert_eq!(
            hit_test_edge(196.0, 96.0, 200.0, 100.0, 8.0),
            Some(ResizeEdge::BottomRight)
        );
        assert_eq!(
            hit_test_edge(100.0, 4.0, 200.0, 100.0, 8.0),
            Some(ResizeEdge::Top)
        );
        assert_eq!(
            hit_test_edge(4.0, 50.0, 200.0, 100.0, 8.0),
            Some(ResizeEdge::Left)
        );
        assert_eq!(hit_test_edge(100.0, 50.0, 200.0, 100.0, 8.0), None);
        // Tiny window shrinks the hit margin so the center stays draggable.
        assert_eq!(hit_test_edge(10.0, 10.0, 20.0, 20.0, 8.0), None);
    }

    #[test]
    fn proportional_resize_preserves_aspect_and_anchor() {
        let start = PinRect {
            left: 100.0,
            top: 50.0,
            right: 300.0,
            bottom: 150.0,
        };
        let next = resize_proportional(start, ResizeEdge::BottomRight, 400.0, 200.0, 200.0, 100.0);
        assert_eq!(next.left, 100.0);
        assert_eq!(next.top, 50.0);
        assert!((next.width() - 400.0).abs() < 1e-6);
        assert!((next.height() - 200.0).abs() < 1e-6);

        let top_left = resize_proportional(start, ResizeEdge::TopLeft, 100.0, 50.0, 200.0, 100.0);
        assert_eq!(top_left.right, 300.0);
        assert_eq!(top_left.bottom, 150.0);
        assert!((top_left.width() / top_left.height() - 2.0).abs() < 1e-6);

        let right = resize_proportional(start, ResizeEdge::Right, 100.0, 100.0, 200.0, 100.0);
        assert_eq!(right.left, 100.0);
        assert!((right.center_y() - start.center_y()).abs() < 1e-6);
        assert!((right.width() - 100.0).abs() < 1e-6);
        assert!((right.height() - 50.0).abs() < 1e-6);
    }

    #[test]
    fn reset_size_preserves_center() {
        let current = PinRect {
            left: 100.0,
            top: 100.0,
            right: 500.0,
            bottom: 300.0,
        };
        let reset = reset_size_centered(current, 200.0, 100.0);
        assert!((reset.center_x() - current.center_x()).abs() < 1e-6);
        assert!((reset.center_y() - current.center_y()).abs() < 1e-6);
        assert!((reset.width() - 200.0).abs() < 1e-6);
        assert!((reset.height() - 100.0).abs() < 1e-6);
    }
}
