use std::sync::mpsc::Sender;

use anyhow::{Context, Result, anyhow, bail};
use tracing::trace;
use xcap::Monitor;

use super::app::cursor_position;
use crate::export::CroppedImage;
use crate::geometry::{MonitorGeometry, PixelRect};

pub(super) struct CapturedMonitor {
    pub geometry: MonitorGeometry,
    pub rgba: Vec<u8>,
}

impl CapturedMonitor {
    pub(super) fn crop(&self, region: PixelRect) -> Result<CroppedImage> {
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
        let pixel_width = self.geometry.pixel_width;
        let pixel_height = self.geometry.pixel_height;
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

        Ok(CroppedImage {
            width: region.width,
            height: region.height,
            rgba,
        })
    }
}

pub(super) fn capture_current(tx: Sender<Result<CapturedMonitor>>) {
    let _ = tx.send(capture_cursor_monitor());
}

fn capture_cursor_monitor() -> Result<CapturedMonitor> {
    trace!("capturing active monitor");
    let monitor = current_monitor()?;
    let id = monitor.id().context("failed to read monitor id")?;
    let x = monitor.x().context("failed to read monitor x")?;
    let y = monitor.y().context("failed to read monitor y")?;
    let width = monitor.width().context("failed to read monitor width")?;
    let height = monitor.height().context("failed to read monitor height")?;
    let image = monitor
        .capture_image()
        .with_context(|| format!("failed to capture monitor {id}"))?;
    let (pixel_width, pixel_height) = image.dimensions();
    let scale_factor = monitor
        .scale_factor()
        .ok()
        .filter(|s| *s > 0.0)
        .unwrap_or(1.0);
    trace!(
        id,
        x,
        y,
        width,
        height,
        scale_factor,
        pixel_width,
        pixel_height,
        bytes = image.len(),
        "captured monitor"
    );

    Ok(CapturedMonitor {
        geometry: MonitorGeometry {
            id,
            x,
            y,
            pixel_width,
            pixel_height,
            scale_factor,
        },
        rgba: image.into_raw(),
    })
}

fn current_monitor() -> Result<Monitor> {
    if let Some((x, y)) = cursor_position()
        && let Ok(monitor) = Monitor::from_point(x, y)
    {
        return Ok(monitor);
    }
    let mut monitors = Monitor::all().context("failed to enumerate monitors")?;
    if let Some(idx) = monitors
        .iter()
        .position(|m| m.is_primary().unwrap_or(false))
    {
        return Ok(monitors.swap_remove(idx));
    }
    monitors
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("no active monitors found"))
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
            geometry: MonitorGeometry {
                id: 1,
                x: 0,
                y: 0,
                pixel_width: 4,
                pixel_height: 3,
                scale_factor: 1.0,
            },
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
