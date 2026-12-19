#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

use anyhow::Result;
use egui::{CursorIcon, Event, Key, Modifiers};

use super::CapturedMonitor;
use super::render::EguiFrame;
use crate::AppEvent;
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

pub trait OverlayBackend: Sized {
    type Resources: Default;

    fn new(resources: &mut Self::Resources, proxy: AppProxy<AppEvent>) -> Result<Self>;
    fn attach(&mut self, monitor: &CapturedMonitor) -> Result<()>;

    fn present(&self);
    fn request_redraw(&self);
    fn set_cursor(&mut self, cursor: CursorIcon);
    fn render(&mut self, frame: EguiFrame) -> Result<()>;
}
