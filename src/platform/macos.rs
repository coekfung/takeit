use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use objc2_app_kit::{
    NSApplication, NSEvent, NSScreenSaverWindowLevel, NSView, NSWindow, NSWindowAnimationBehavior,
    NSWindowCollectionBehavior, NSWorkspace,
};
use objc2_core_foundation::{
    CFOptionFlags, CFString, CFUserNotification, kCFUserNotificationStopAlertLevel,
};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_foundation::{MainThreadMarker, NSString, NSURL};
use rust_i18n::t;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::platform::macos::WindowAttributesExtMacOS;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowAttributes};

pub fn log_dir() -> Result<PathBuf> {
    let home = dirs::home_dir().context("failed to determine home directory")?;
    Ok(home.join("Library").join("Logs").join("takeit"))
}

pub fn open_dir(path: &Path) -> Result<()> {
    let path_str = path
        .to_str()
        .with_context(|| format!("path is not valid UTF-8: {}", path.display()))?;
    let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path_str), true);
    if !NSWorkspace::sharedWorkspace().openURL(&url) {
        bail!("NSWorkspace failed to open {}", path.display());
    }
    Ok(())
}

pub fn ensure_screen_capture_permission(notify: bool) -> bool {
    if CGPreflightScreenCaptureAccess() {
        return true;
    }
    CGRequestScreenCaptureAccess();
    if notify {
        show_error(
            &t!("dialog.permission_title"),
            &t!("dialog.screen_capture_permission_macos"),
        );
    }
    false
}

pub fn configure_overlay_attributes(
    attrs: WindowAttributes,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> WindowAttributes {
    attrs
        .with_position(LogicalPosition::new(x, y))
        .with_inner_size(LogicalSize::new(width, height))
        .with_has_shadow(false)
        .with_accepts_first_mouse(true)
        .with_movable_by_window_background(false)
}

pub fn configure_overlay_window(
    window: &Window,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<()> {
    with_ns_window(window, |ns_window, _| {
        ns_window.setAnimationBehavior(NSWindowAnimationBehavior::None);
        ns_window.setLevel(NSScreenSaverWindowLevel);
        ns_window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary,
        );
    })?;
    // Re-apply frame after raising level so macOS does not clamp below the menu bar.
    window.set_outer_position(LogicalPosition::new(x, y));
    let _ = window.request_inner_size(LogicalSize::new(width, height));
    Ok(())
}

pub fn present_overlay_windows(windows: &[Arc<Window>]) -> Result<()> {
    let mtm = MainThreadMarker::new().context("overlay must be presented on the main thread")?;
    for window in windows {
        window.set_visible(true);
        with_ns_window(window, |ns_window, _| ns_window.orderFrontRegardless())?;
    }
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);

    let cursor = NSEvent::mouseLocation();
    let target = windows
        .iter()
        .find(|window| {
            with_ns_window(window, |ns_window, _| {
                let frame = ns_window.frame();
                cursor.x >= frame.origin.x
                    && cursor.x < frame.origin.x + frame.size.width
                    && cursor.y >= frame.origin.y
                    && cursor.y < frame.origin.y + frame.size.height
            })
            .unwrap_or(false)
        })
        .or_else(|| windows.first());

    if let Some(window) = target {
        focus_overlay_window(window)?;
    }
    Ok(())
}

pub fn focus_overlay_window(window: &Window) -> Result<()> {
    with_ns_window(window, |ns_window, ns_view| {
        ns_window.makeKeyAndOrderFront(None);
        ns_window.invalidateCursorRectsForView(ns_view);
    })
}

fn with_ns_window<R>(window: &Window, f: impl FnOnce(&NSWindow, &NSView) -> R) -> Result<R> {
    let handle = window
        .window_handle()
        .context("failed to acquire macOS window handle")?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        bail!("unexpected non-AppKit window handle on macOS");
    };
    let ns_view: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
    let ns_window = ns_view
        .window()
        .context("NSView is not attached to an NSWindow")?;
    Ok(f(&ns_window, ns_view))
}

pub fn show_error(title: &str, message: &str) {
    let header = CFString::from_str(title);
    let body = CFString::from_str(message);
    let ok = CFString::from_str(&t!("dialog.ok"));
    let mut response: CFOptionFlags = 0;

    unsafe {
        CFUserNotification::display_alert(
            0.0,
            kCFUserNotificationStopAlertLevel,
            None,
            None,
            None,
            Some(&header),
            Some(&body),
            Some(&ok),
            None,
            None,
            &mut response,
        );
    }
}
