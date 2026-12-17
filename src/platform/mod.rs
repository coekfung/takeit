#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{ensure_screen_capture_permission, log_dir, open_dir, show_error};

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::{ensure_screen_capture_permission, log_dir, open_dir, show_error};
