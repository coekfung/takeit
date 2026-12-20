use anyhow::{Context, Result, bail};
use tracing::trace;
use xcap::Monitor;

use crate::{CapturedImage, PixelRect};

pub(crate) struct CapturedMonitor {
    pub display_id: u32,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub rgba: Vec<u8>,
}

impl CapturedMonitor {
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
    let monitor = current_monitor()?;
    let display_id = monitor.id().context("failed to read monitor id")?;
    let image = monitor
        .capture_image()
        .with_context(|| format!("failed to capture monitor {display_id}"))?;
    let (pixel_width, pixel_height) = image.dimensions();
    trace!(
        id = display_id,
        pixel_width,
        pixel_height,
        bytes = image.len(),
        "captured monitor"
    );

    Ok(CapturedMonitor {
        display_id,
        pixel_width,
        pixel_height,
        rgba: image.into_raw(),
    })
}

fn current_monitor() -> Result<Monitor> {
    let (x, y) = cursor_position().context("failed to read cursor position")?;
    Monitor::from_point(x, y).with_context(|| format!("no active monitor at ({x}, {y})"))
}

#[cfg(target_os = "macos")]
fn cursor_position() -> Option<(i32, i32)> {
    let event = objc2_core_graphics::CGEvent::new(None)?;
    let pt = objc2_core_graphics::CGEvent::location(Some(&event));
    Some((pt.x.floor() as i32, pt.y.floor() as i32))
}

#[cfg(target_os = "windows")]
fn cursor_position() -> Option<(i32, i32)> {
    let mut pt = windows::Win32::Foundation::POINT::default();
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) }.ok()?;
    Some((pt.x, pt.y))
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
}
