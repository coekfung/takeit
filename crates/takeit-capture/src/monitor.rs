use anyhow::{Context, Result, bail};
use tracing::trace;
use xcap::Monitor;

use crate::{CapturedImage, PixelRect};

const MIN_WINDOW_PX: u32 = 16;

pub(crate) struct CapturedMonitor {
    pub display_id: u32,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub rgba: Vec<u8>,
    pub windows: Vec<PixelRect>,
}

impl CapturedMonitor {
    pub(crate) fn window_at(&self, px: u32, py: u32) -> Option<PixelRect> {
        if self.pixel_width == 0 || self.pixel_height == 0 {
            return None;
        }
        self.windows
            .iter()
            .copied()
            .find(|w| px >= w.x && px < w.x + w.width && py >= w.y && py < w.y + w.height)
            .or(Some(PixelRect {
                x: 0,
                y: 0,
                width: self.pixel_width,
                height: self.pixel_height,
            }))
    }

    pub(crate) fn crop(&self, region: PixelRect) -> Result<CapturedImage> {
        if region.width == 0 || region.height == 0 {
            bail!("cannot crop an empty region");
        }
        let end_x = region
            .x
            .checked_add(region.width)
            .context("crop region x overflow")?;
        let end_y = region
            .y
            .checked_add(region.height)
            .context("crop region y overflow")?;
        let pixel_width = self.pixel_width;
        let pixel_height = self.pixel_height;
        if end_x > pixel_width || end_y > pixel_height {
            bail!("crop region {region:?} exceeds monitor {pixel_width}x{pixel_height}");
        }

        let expected_len = pixel_width as usize * pixel_height as usize * 4;
        if self.rgba.len() != expected_len {
            bail!(
                "monitor buffer size {} does not match {pixel_width}x{pixel_height} RGBA",
                self.rgba.len(),
            );
        }

        let src_stride = pixel_width as usize * 4;
        let dst_stride = region.width as usize * 4;
        let x_byte = region.x as usize * 4;
        let mut rgba = Vec::with_capacity(dst_stride * region.height as usize);
        for row in region.y..end_y {
            let start = row as usize * src_stride + x_byte;
            rgba.extend_from_slice(&self.rgba[start..start + dst_stride]);
        }

        Ok(CapturedImage {
            width: region.width,
            height: region.height,
            rgba,
        })
    }
}

pub(crate) fn capture_current() -> Result<CapturedMonitor> {
    trace!("capturing active monitor");
    let (cursor_x, cursor_y) = cursor_position().context("failed to read cursor position")?;
    let monitor = Monitor::from_point(cursor_x, cursor_y)
        .with_context(|| format!("no active monitor at ({cursor_x}, {cursor_y})"))?;
    let display_id = monitor.id().context("failed to read monitor id")?;
    let image = monitor
        .capture_image()
        .with_context(|| format!("failed to capture monitor {display_id}"))?;
    let (pixel_width, pixel_height) = image.dimensions();
    let windows = visible_windows(display_id, (cursor_x, cursor_y), pixel_width, pixel_height);
    trace!(
        id = display_id,
        pixel_width,
        pixel_height,
        windows = windows.len(),
        bytes = image.len(),
        "captured monitor"
    );

    Ok(CapturedMonitor {
        display_id,
        pixel_width,
        pixel_height,
        rgba: image.into_raw(),
        windows,
    })
}

fn clip_to_monitor(
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    monitor_w: u32,
    monitor_h: u32,
) -> Option<PixelRect> {
    if monitor_w == 0 || monitor_h == 0 {
        return None;
    }
    let left = x0.round().clamp(0.0, f64::from(monitor_w)) as u32;
    let top = y0.round().clamp(0.0, f64::from(monitor_h)) as u32;
    let right = x1.round().clamp(0.0, f64::from(monitor_w)) as u32;
    let bottom = y1.round().clamp(0.0, f64::from(monitor_h)) as u32;
    let width = right.checked_sub(left)?;
    let height = bottom.checked_sub(top)?;
    (width >= MIN_WINDOW_PX && height >= MIN_WINDOW_PX).then_some(PixelRect {
        x: left,
        y: top,
        width,
        height,
    })
}

#[cfg(target_os = "macos")]
fn cursor_position() -> Option<(i32, i32)> {
    let event = objc2_core_graphics::CGEvent::new(None)?;
    let pt = objc2_core_graphics::CGEvent::location(Some(&event));
    Some((pt.x.floor() as i32, pt.y.floor() as i32))
}

#[cfg(target_os = "macos")]
fn visible_windows(
    display_id: u32,
    _cursor: (i32, i32),
    pixel_width: u32,
    pixel_height: u32,
) -> Vec<PixelRect> {
    use objc2_core_foundation::{CFDictionary, CFNumber, CFString, CFType, CGRect};
    use objc2_core_graphics::{
        CGDisplayBounds, CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo,
        CGWindowListOption, kCGWindowAlpha, kCGWindowBounds, kCGWindowLayer,
    };

    fn dict_value<'a>(dict: &'a CFDictionary, key: &CFString) -> Option<&'a CFType> {
        let key_ptr: *const CFString = key;
        let value = unsafe { dict.value(key_ptr.cast()) };
        unsafe { value.cast::<CFType>().as_ref() }
    }

    let display_bounds = CGDisplayBounds(display_id);
    if display_bounds.size.width <= 0.0 || display_bounds.size.height <= 0.0 {
        return Vec::new();
    }
    let scale_x = f64::from(pixel_width) / display_bounds.size.width;
    let scale_y = f64::from(pixel_height) / display_bounds.size.height;

    let Some(list) = CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
    ) else {
        return Vec::new();
    };

    let mut windows = Vec::new();
    for i in 0..list.count() {
        let ptr = unsafe { list.value_at_index(i) };
        let Some(dict) = (unsafe { ptr.cast::<CFType>().as_ref() })
            .and_then(|obj| obj.downcast_ref::<CFDictionary>())
        else {
            continue;
        };

        let layer = dict_value(dict, unsafe { kCGWindowLayer })
            .and_then(|v| v.downcast_ref::<CFNumber>())
            .and_then(CFNumber::as_i32);
        if layer != Some(0) {
            continue;
        }

        let alpha = dict_value(dict, unsafe { kCGWindowAlpha })
            .and_then(|v| v.downcast_ref::<CFNumber>())
            .and_then(CFNumber::as_f64)
            .unwrap_or(1.0);
        if alpha <= 0.0 {
            continue;
        }

        let Some(bounds_dict) = dict_value(dict, unsafe { kCGWindowBounds })
            .and_then(|v| v.downcast_ref::<CFDictionary>())
        else {
            continue;
        };
        let mut rect = CGRect::default();
        if !unsafe { CGRectMakeWithDictionaryRepresentation(Some(bounds_dict), &mut rect) } {
            continue;
        }

        let x0 = (rect.origin.x - display_bounds.origin.x) * scale_x;
        let y0 = (rect.origin.y - display_bounds.origin.y) * scale_y;
        let x1 = x0 + rect.size.width * scale_x;
        let y1 = y0 + rect.size.height * scale_y;
        if let Some(px_rect) = clip_to_monitor(x0, y0, x1, y1, pixel_width, pixel_height)
            && !windows.contains(&px_rect)
        {
            windows.push(px_rect);
        }
    }
    windows
}

#[cfg(target_os = "windows")]
fn cursor_position() -> Option<(i32, i32)> {
    let mut pt = windows::Win32::Foundation::POINT::default();
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) }.ok()?;
    Some((pt.x, pt.y))
}

#[cfg(target_os = "windows")]
fn visible_windows(
    _display_id: u32,
    cursor: (i32, i32),
    pixel_width: u32,
    pixel_height: u32,
) -> Vec<PixelRect> {
    use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GWL_EXSTYLE, GetClassNameW, GetLayeredWindowAttributes, GetWindowLongPtrW,
        GetWindowRect, IsIconic, IsWindowVisible, LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA,
        WINDOW_EX_STYLE, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    };
    use windows::core::BOOL;

    fn matches_ascii(wide: &[u16], ascii: &str) -> bool {
        wide.len() == ascii.len()
            && wide
                .iter()
                .zip(ascii.bytes())
                .all(|(&w, b)| w == u16::from(b))
    }

    struct EnumContext {
        origin_x: f64,
        origin_y: f64,
        scale_x: f64,
        scale_y: f64,
        pixel_width: u32,
        pixel_height: u32,
        windows: Vec<PixelRect>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() || unsafe { IsIconic(hwnd) }.as_bool() {
            return BOOL(1);
        }

        let ex_style = WINDOW_EX_STYLE(unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32);
        if ex_style.contains(WS_EX_TOOLWINDOW) {
            return BOOL(1);
        }
        if ex_style.contains(WS_EX_LAYERED) {
            let mut alpha = 255u8;
            let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
            if unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)) }
                .is_ok()
                && flags.contains(LWA_ALPHA)
                && alpha == 0
            {
                return BOOL(1);
            }
        }

        let mut cloaked = 0u32;
        if unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                std::ptr::from_mut(&mut cloaked).cast(),
                size_of::<u32>() as u32,
            )
        }
        .is_ok()
            && cloaked != 0
        {
            return BOOL(1);
        }

        let mut class_buf = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, &mut class_buf) }.max(0) as usize;
        if matches_ascii(&class_buf[..len], "Progman")
            || matches_ascii(&class_buf[..len], "WorkerW")
        {
            return BOOL(1);
        }

        let mut rect = RECT::default();
        if unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                std::ptr::from_mut(&mut rect).cast(),
                size_of::<RECT>() as u32,
            )
        }
        .is_err()
            && unsafe { GetWindowRect(hwnd, &mut rect) }.is_err()
        {
            return BOOL(1);
        }

        let ctx = unsafe { &mut *(lparam.0 as *mut EnumContext) };
        let x0 = (f64::from(rect.left) - ctx.origin_x) * ctx.scale_x;
        let y0 = (f64::from(rect.top) - ctx.origin_y) * ctx.scale_y;
        let x1 = (f64::from(rect.right) - ctx.origin_x) * ctx.scale_x;
        let y1 = (f64::from(rect.bottom) - ctx.origin_y) * ctx.scale_y;
        if let Some(px_rect) = clip_to_monitor(x0, y0, x1, y1, ctx.pixel_width, ctx.pixel_height)
            && !ctx.windows.contains(&px_rect)
        {
            ctx.windows.push(px_rect);
        }
        BOOL(1)
    }

    let hmonitor = unsafe {
        MonitorFromPoint(
            POINT {
                x: cursor.0,
                y: cursor.1,
            },
            MONITOR_DEFAULTTONEAREST,
        )
    };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(hmonitor, &mut info) }.as_bool() {
        return Vec::new();
    }
    let rc = info.rcMonitor;
    let mon_w = rc.right - rc.left;
    let mon_h = rc.bottom - rc.top;
    if mon_w <= 0 || mon_h <= 0 {
        return Vec::new();
    }

    let mut ctx = EnumContext {
        origin_x: f64::from(rc.left),
        origin_y: f64::from(rc.top),
        scale_x: f64::from(pixel_width) / f64::from(mon_w),
        scale_y: f64::from(pixel_height) / f64::from(mon_h),
        pixel_width,
        pixel_height,
        windows: Vec::new(),
    };
    let _ = unsafe {
        EnumWindows(
            Some(enum_proc),
            LPARAM(std::ptr::from_mut(&mut ctx) as isize),
        )
    };
    ctx.windows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_monitor() -> CapturedMonitor {
        let mut rgba = Vec::with_capacity(4 * 3 * 4);
        for y in 0..3u8 {
            for x in 0..4u8 {
                rgba.extend_from_slice(&[x, y, 100, 255]);
            }
        }
        CapturedMonitor {
            display_id: 1,
            pixel_width: 4,
            pixel_height: 3,
            rgba,
            windows: Vec::new(),
        }
    }

    #[test]
    fn crop_extracts_exact_subregion() {
        let monitor = sample_monitor();
        let cropped = monitor
            .crop(PixelRect {
                x: 1,
                y: 1,
                width: 2,
                height: 2,
            })
            .unwrap();

        assert_eq!(cropped.width, 2);
        assert_eq!(cropped.height, 2);
        assert_eq!(
            cropped.rgba,
            vec![
                1, 1, 100, 255, 2, 1, 100, 255, // row 1
                1, 2, 100, 255, 2, 2, 100, 255, // row 2
            ]
        );
    }

    #[test]
    fn crop_rejects_out_of_bounds_region() {
        let monitor = sample_monitor();
        assert!(
            monitor
                .crop(PixelRect {
                    x: 3,
                    y: 0,
                    width: 2,
                    height: 1,
                })
                .is_err()
        );
    }

    #[test]
    fn clip_to_monitor_trims_partial_windows_and_rejects_tiny_ones() {
        assert_eq!(
            clip_to_monitor(-20.0, 10.0, 120.0, 210.0, 1000, 800),
            Some(PixelRect {
                x: 0,
                y: 10,
                width: 120,
                height: 200,
            })
        );
        assert_eq!(clip_to_monitor(0.0, 0.0, 10.0, 100.0, 1000, 800), None);
        assert_eq!(clip_to_monitor(1050.0, 0.0, 1200.0, 200.0, 1000, 800), None);
    }

    #[test]
    fn window_at_picks_topmost_match_and_falls_back_to_fullscreen() {
        let top = PixelRect {
            x: 100,
            y: 100,
            width: 200,
            height: 200,
        };
        let bottom = PixelRect {
            x: 50,
            y: 50,
            width: 400,
            height: 400,
        };
        let monitor = CapturedMonitor {
            display_id: 1,
            pixel_width: 1000,
            pixel_height: 800,
            rgba: Vec::new(),
            windows: vec![top, bottom],
        };

        assert_eq!(monitor.window_at(150, 150), Some(top));
        assert_eq!(monitor.window_at(60, 60), Some(bottom));
        assert_eq!(
            monitor.window_at(900, 700),
            Some(PixelRect {
                x: 0,
                y: 0,
                width: 1000,
                height: 800,
            })
        );
    }
}
