mod gpu;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

use anyhow::Result;
use egui::{ClippedPrimitive, CursorIcon, Event, Key, Modifiers, Rect, TexturesDelta};

use crate::AppEvent;
use crate::capture::CapturedMonitor;
use crate::platform::AppProxy;

#[cfg(target_os = "macos")]
pub use macos::MacOverlay as NativeOverlay;
#[cfg(target_os = "windows")]
pub use windows::WinOverlay as NativeOverlay;

fn key_down(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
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

    fn new(resources: &mut Self::Resources, proxy: AppProxy<AppEvent>) -> Result<Self>;
    fn attach(&mut self, monitor: &CapturedMonitor) -> Result<()>;

    fn present(&self);
    fn request_redraw(&self);
    fn set_cursor(&mut self, cursor: CursorIcon);
    fn render(&mut self, frame: OverlayFrame) -> Result<()>;
}
