#[cfg(target_os = "windows")]
mod d3d11;
mod egui;
#[cfg(target_os = "macos")]
mod metal;
mod screenshot;

#[cfg(target_os = "windows")]
pub(super) use d3d11::{D3d11Renderer, D3d11Target, DeviceCache};
pub(super) use egui::EguiFrame;
#[cfg(target_os = "macos")]
pub(super) use metal::MetalRenderer;
