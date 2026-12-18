mod gpu;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

use std::sync::Arc;

use anyhow::Result;
use egui::{ClippedPrimitive, CursorIcon, PointerButton, Rect, TexturesDelta};

use crate::capture::CapturedMonitor;

#[cfg(target_os = "macos")]
pub use macos::MacOverlay as NativeOverlay;
#[cfg(target_os = "windows")]
pub use windows::WinOverlay as NativeOverlay;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SurfaceId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKey {
    Escape,
    Enter,
}

#[derive(Debug, Clone, Copy)]
pub enum OverlayEvent {
    PointerMoved {
        x: f32,
        y: f32,
    },
    PointerButton {
        x: f32,
        y: f32,
        button: PointerButton,
        pressed: bool,
    },
    PointerEntered,
    PointerLeft,
    KeyDown {
        key: OverlayKey,
    },
    Focused(bool),
    CloseRequested,
    RedrawRequested,
}

pub struct OverlayFrame {
    pub dim_opacity: f32,
    pub selection_rect: Option<Rect>,
    pub pixels_per_point: f32,
    pub primitives: Vec<ClippedPrimitive>,
    pub textures_delta: TexturesDelta,
}

pub trait OverlayBackend: Sized {
    type Resources: Default;

    fn new(
        resources: &mut Self::Resources,
        on_event: Arc<dyn Fn(SurfaceId, OverlayEvent) + Send + Sync>,
    ) -> Result<Self>;
    fn add_surface(&mut self, monitor: &CapturedMonitor) -> Result<()>;

    fn present(&self);
    fn request_redraw(&self, id: SurfaceId);
    fn focus(&self, id: SurfaceId, force: bool);
    fn set_cursor(&mut self, id: SurfaceId, cursor: CursorIcon);
    fn reset_cursors(&mut self);
    fn render(&mut self, id: SurfaceId, frame: OverlayFrame) -> Result<()>;
}
