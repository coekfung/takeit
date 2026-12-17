use anyhow::{Context, Result, bail};
use tracing::trace;
use xcap::Monitor;

pub struct CapturedMonitor {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub rgba: Vec<u8>,
}

pub fn capture_all() -> Result<Vec<CapturedMonitor>> {
    trace!("capturing monitors");
    let monitors = Monitor::all().context("failed to enumerate monitors")?;
    if monitors.is_empty() {
        bail!("no active monitors found");
    }

    let mut captured = Vec::with_capacity(monitors.len());
    for monitor in monitors {
        let id = monitor.id().context("failed to read monitor id")?;
        let x = monitor.x().context("failed to read monitor x")?;
        let y = monitor.y().context("failed to read monitor y")?;
        let width = monitor.width().context("failed to read monitor width")?;
        let height = monitor.height().context("failed to read monitor height")?;
        let image = monitor
            .capture_image()
            .with_context(|| format!("failed to capture monitor {id}"))?;
        let (pixel_width, pixel_height) = image.dimensions();
        trace!(
            id,
            x,
            y,
            width,
            height,
            pixel_width,
            pixel_height,
            bytes = image.len(),
            "monitor"
        );

        captured.push(CapturedMonitor {
            id,
            x,
            y,
            width,
            height,
            pixel_width,
            pixel_height,
            rgba: image.into_raw(),
        });
    }

    trace!(count = captured.len(), "captured monitors");
    Ok(captured)
}
