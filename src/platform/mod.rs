#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{
    configure_overlay_attributes, configure_overlay_window, ensure_screen_capture_permission,
    focus_overlay_window, log_dir, open_dir, present_overlay_windows, show_error,
};

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::{
    configure_overlay_attributes, configure_overlay_window, ensure_screen_capture_permission,
    focus_overlay_window, log_dir, open_dir, present_overlay_windows, show_error,
};
