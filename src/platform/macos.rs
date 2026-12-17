use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use objc2_app_kit::NSWorkspace;
use objc2_core_foundation::{
    CFOptionFlags, CFString, CFUserNotification, kCFUserNotificationStopAlertLevel,
};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_foundation::{NSString, NSURL};
use rust_i18n::t;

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
