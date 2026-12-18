use std::sync::mpsc::Sender;

use anyhow::{Context, Result, anyhow};
use tracing::trace;
use xcap::Monitor;

use crate::platform;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct MonitorGeometry {
    pub id: u32,
    /// Origin in the platform's desktop coordinates.
    pub x: i32,
    pub y: i32,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub scale_factor: f32,
}

impl MonitorGeometry {
    pub fn logical_size(self) -> (f32, f32) {
        let scale = if self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        (
            self.pixel_width as f32 / scale,
            self.pixel_height as f32 / scale,
        )
    }
}

pub struct CapturedMonitor {
    pub geometry: MonitorGeometry,
    pub rgba: Vec<u8>,
}

pub fn capture_current(tx: Sender<Result<CapturedMonitor>>) {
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
    // Derive the scale so `logical_size` matches the native window size: display bounds in
    // points on macOS, physical pixels scaled by DPI on Windows.
    #[cfg(target_os = "macos")]
    let scale_factor = pixel_width as f32 / width as f32;
    #[cfg(target_os = "windows")]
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
    if let Some((x, y)) = platform::cursor_position()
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
