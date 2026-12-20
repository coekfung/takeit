#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
compile_error!("takeit-overlay currently supports macOS and Windows");

use anyhow::{Result, bail};

#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(target_os = "windows")]
use windows as platform;

#[cfg(target_os = "macos")]
pub type NativeGpu = takeit_gfx::MetalGpu;
#[cfg(target_os = "windows")]
pub type NativeGpu = takeit_gfx::D3d11Gpu;

pub type RenderTarget = <NativeGpu as takeit_gfx::Gpu>::Target;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayDesc {
    /// Origin in the platform's desktop coordinates.
    pub x: i32,
    pub y: i32,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub scale_factor: f32,
}

impl OverlayDesc {
    pub fn normalized_scale(self) -> f32 {
        if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        }
    }

    pub fn logical_size(self) -> (f32, f32) {
        let scale = self.normalized_scale();
        (
            self.pixel_width as f32 / scale,
            self.pixel_height as f32 / scale,
        )
    }

    fn validate(self) -> Result<()> {
        if self.pixel_width == 0 || self.pixel_height == 0 {
            bail!(
                "cannot create empty overlay ({}x{})",
                self.pixel_width,
                self.pixel_height
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Escape,
    Enter,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub command: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorIcon {
    Default,
    Crosshair,
    PointingHand,
    Grab,
    Grabbing,
    ResizeHorizontal,
    ResizeVertical,
    ResizeNwSe,
    ResizeNeSw,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OverlayEvent {
    Focused(bool),
    PointerMoved {
        x: f32,
        y: f32,
    },
    PointerLeft,
    MouseButton {
        button: MouseButton,
        pressed: bool,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    KeyDown {
        key: Key,
        repeat: bool,
        modifiers: Modifiers,
    },
    CloseRequested,
}

/// Borrowed handle passed into [`OverlayHandler`] callbacks to control the live overlay.
pub struct OverlayControl<'a> {
    inner: platform::Control<'a>,
}

impl OverlayControl<'_> {
    pub fn set_cursor(&self, icon: CursorIcon) {
        self.inner.set_cursor(icon);
    }

    pub fn request_redraw(&self) {
        self.inner.request_redraw();
    }

    /// Hide the overlay and stop VSync immediately after the current callback returns.
    ///
    /// The caller still owns [`OverlayWindow`] and should drop it cleanly outside native callbacks.
    pub fn close(&self) {
        self.inner.close();
    }
}

/// Direct native callback receiver for a live [`OverlayWindow`].
pub trait OverlayHandler {
    fn on_event(&mut self, ctx: &OverlayControl<'_>, event: OverlayEvent);
    fn on_redraw(&mut self, ctx: &OverlayControl<'_>, target: &RenderTarget);
}

/// Hidden overlay window with an active render target for drawing the initial frame before display.
pub struct PendingOverlay {
    inner: platform::Pending,
}

impl PendingOverlay {
    pub fn new(desc: OverlayDesc, gpu: &NativeGpu) -> Result<Self> {
        desc.validate()?;
        Ok(Self {
            inner: platform::Pending::new(desc, gpu)?,
        })
    }

    pub fn target(&self) -> &RenderTarget {
        self.inner.target()
    }

    pub fn set_cursor(&self, icon: CursorIcon) {
        self.inner.set_cursor(icon);
    }

    /// Attach `handler`, show and focus the overlay, and arm VSync pacing.
    pub fn show<H: OverlayHandler + 'static>(self, handler: H) -> OverlayWindow {
        OverlayWindow {
            inner: self.inner.show(Box::new(handler)),
        }
    }
}

/// Live transient fullscreen overlay window attached to the caller's main-thread event loop.
///
/// Dropping `OverlayWindow` hides the window, stops VSync, releases the render target,
/// destroys the native window, and drops the attached handler last.
pub struct OverlayWindow {
    inner: platform::Window,
}

impl OverlayWindow {
    pub fn set_cursor(&self, icon: CursorIcon) {
        self.inner.set_cursor(icon);
    }

    pub fn request_redraw(&self) {
        self.inner.request_redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desc_normalizes_invalid_scale_factors() {
        for scale in [0.0, -2.0, f32::NAN, f32::INFINITY] {
            let desc = OverlayDesc {
                x: 0,
                y: 0,
                pixel_width: 1920,
                pixel_height: 1080,
                scale_factor: scale,
            };
            assert_eq!(desc.normalized_scale(), 1.0);
            assert_eq!(desc.logical_size(), (1920.0, 1080.0));
        }

        let retina = OverlayDesc {
            x: 100,
            y: 50,
            pixel_width: 2880,
            pixel_height: 1800,
            scale_factor: 2.0,
        };
        assert_eq!(retina.logical_size(), (1440.0, 900.0));
    }

    #[test]
    fn desc_rejects_zero_dimensions() {
        let zero_w = OverlayDesc {
            x: 0,
            y: 0,
            pixel_width: 0,
            pixel_height: 100,
            scale_factor: 1.0,
        };
        assert!(zero_w.validate().is_err());

        let zero_h = OverlayDesc {
            x: 0,
            y: 0,
            pixel_width: 100,
            pixel_height: 0,
            scale_factor: 1.0,
        };
        assert!(zero_h.validate().is_err());
    }
}
