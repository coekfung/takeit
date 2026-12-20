#[cfg(feature = "build")]
pub mod build;

#[cfg(all(feature = "runtime", target_os = "windows"))]
mod d3d11;
#[cfg(all(feature = "runtime", target_os = "macos"))]
mod metal;
#[cfg(feature = "runtime")]
mod runtime;

#[cfg(all(feature = "runtime", target_os = "windows"))]
pub use d3d11::{D3d11Gpu, D3d11Target, DeviceCache};
#[cfg(all(feature = "runtime", target_os = "macos"))]
pub use metal::MetalGpu;
#[cfg(feature = "runtime")]
pub use runtime::*;

#[cfg(feature = "runtime")]
pub(crate) use runtime::{Pool, clamp_scissor, validate_texture_bounds, validate_texture_bytes};
