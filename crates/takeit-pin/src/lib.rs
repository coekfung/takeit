#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
compile_error!("takeit-pin currently supports macOS and Windows");

use anyhow::{Context, Result, bail};

#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(target_os = "windows")]
use windows as platform;

pub(crate) const FOCUS_BORDER_RGB: (u8, u8, u8) = (14, 165, 233);
pub(crate) const FOCUS_BORDER_WIDTH: f64 = 2.0;

pub(crate) type EventCallback = Box<dyn Fn(PinEvent) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinEvent {
    Copy,
    Save,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct PinLabels {
    pub copy: String,
    pub save: String,
    pub reset_size: String,
    pub close: String,
}

impl Default for PinLabels {
    fn default() -> Self {
        Self {
            copy: "Copy".into(),
            save: "Save".into(),
            reset_size: "Actual Size".into(),
            close: "Close".into(),
        }
    }
}

pub struct PinDesc<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
    pub display_id: u32,
    pub source_size: (u32, u32),
    pub region: PinRegion,
    pub labels: PinLabels,
}

/// Native floating image window with aspect-preserving resize and context menu.
pub struct PinWindow {
    _inner: platform::PinWindow,
}

impl PinWindow {
    pub fn open(
        desc: PinDesc<'_>,
        on_event: impl Fn(PinEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        if desc.width == 0 || desc.height == 0 {
            bail!("cannot open a pin window for an empty image");
        }
        let expected_len = (desc.width as usize)
            .checked_mul(desc.height as usize)
            .and_then(|px| px.checked_mul(4))
            .context("pin image dimensions overflow")?;
        if desc.rgba.len() != expected_len {
            bail!(
                "pin RGBA buffer size {} does not match {}x{}",
                desc.rgba.len(),
                desc.width,
                desc.height
            );
        }
        Ok(Self {
            _inner: platform::PinWindow::open(desc, Box::new(on_event))?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(isize)]
pub(crate) enum MenuCommand {
    Copy = 1,
    Save = 2,
    ResetSize = 3,
    Close = 4,
}

impl MenuCommand {
    pub(crate) fn from_tag(tag: isize) -> Option<Self> {
        match tag {
            1 => Some(Self::Copy),
            2 => Some(Self::Save),
            3 => Some(Self::ResetSize),
            4 => Some(Self::Close),
            _ => None,
        }
    }
}

pub(crate) fn min_size_for(base_w: f64, base_h: f64) -> (f64, f64) {
    let aspect = base_w / base_h;
    let min_h_from_small = 24.0_f64.min(base_h);
    let min_w_from_small = 24.0_f64.min(base_w);
    let min_h_from_large = if aspect >= 1.0 {
        48.0_f64.min(base_w) / aspect
    } else {
        48.0_f64.min(base_h)
    };
    let min_h = min_h_from_small
        .max(min_w_from_small / aspect)
        .max(min_h_from_large);
    (min_h * aspect, min_h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn min_size_preserves_aspect_without_inflating_tiny_captures() {
        let (w, h) = min_size_for(200.0, 100.0);
        assert!((w - 48.0).abs() < 1e-6);
        assert!((h - 24.0).abs() < 1e-6);

        let (tw, th) = min_size_for(20.0, 20.0);
        assert!((tw - 20.0).abs() < 1e-6);
        assert!((th - 20.0).abs() < 1e-6);
    }
}
