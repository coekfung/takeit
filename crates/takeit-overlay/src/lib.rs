#[cfg(feature = "egui")]
mod egui;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
compile_error!("takeit-overlay currently supports macOS and Windows");

use std::time::Duration;

use anyhow::Result;

#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(target_os = "windows")]
use windows as platform;

#[cfg(feature = "egui")]
pub use egui::EguiInput;

#[cfg(target_os = "macos")]
pub type NativeGpu = takeit_gfx::MetalGpu;
#[cfg(target_os = "windows")]
pub type NativeGpu = takeit_gfx::D3d11Gpu;

pub type RenderTarget = <NativeGpu as takeit_gfx::Gpu>::Target;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Escape,
    Enter,
    A,
    C,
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
    Text,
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
    ModifiersChanged(Modifiers),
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
    Key {
        key: Key,
        pressed: bool,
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

    pub fn request_redraw_after(&self, delay: Duration) {
        self.inner.request_redraw_after(delay);
    }

    /// Hide the overlay and stop VSync immediately.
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
    /// Create a hidden fullscreen overlay covering the OS display identified by `display_id`.
    pub fn new(display_id: u32, gpu: &NativeGpu) -> Result<Self> {
        Ok(Self {
            inner: platform::Pending::new(display_id, gpu)?,
        })
    }

    pub fn target(&self) -> &RenderTarget {
        self.inner.target()
    }

    pub fn scale_factor(&self) -> f32 {
        self.inner.scale_factor()
    }

    pub fn logical_size(&self) -> (f32, f32) {
        self.inner.logical_size()
    }

    pub fn pointer_pos(&self) -> Option<(f32, f32)> {
        self.inner.pointer_pos()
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

/// Thread-safe handle to request a redraw on a live [`OverlayWindow`] from any thread.
///
/// Becomes a no-op once the overlay is closed or dropped.
#[derive(Clone)]
pub struct OverlayWaker {
    inner: platform::Waker,
}

impl OverlayWaker {
    pub fn request_redraw(&self) {
        self.inner.request_redraw();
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
    pub fn scale_factor(&self) -> f32 {
        self.inner.scale_factor()
    }

    pub fn logical_size(&self) -> (f32, f32) {
        self.inner.logical_size()
    }

    pub fn set_cursor(&self, icon: CursorIcon) {
        self.inner.set_cursor(icon);
    }

    pub fn request_redraw(&self) {
        self.inner.request_redraw();
    }

    pub fn waker(&self) -> OverlayWaker {
        OverlayWaker {
            inner: self.inner.waker(),
        }
    }
}
