use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
    NSWorkspace,
};
use objc2_core_foundation::{
    CFOptionFlags, CFString, CFUserNotification, CGPoint, kCFUserNotificationStopAlertLevel,
};
use objc2_core_graphics::{CGEvent, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_foundation::{MainThreadMarker, NSPoint, NSString, NSURL};
use rust_i18n::t;

pub(crate) struct NativeLoop {
    app: Retained<NSApplication>,
    on_wake: fn(),
}

impl NativeLoop {
    pub(crate) fn new(on_wake: fn()) -> Result<Self> {
        let mtm = MainThreadMarker::new().context("app event loop must run on the main thread")?;
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        Ok(Self { app, on_wake })
    }

    pub(crate) fn waker(&self) -> impl Fn() -> bool + Send + 'static {
        let on_wake = self.on_wake;
        move || {
            DispatchQueue::main().exec_async(on_wake);
            true
        }
    }

    pub(crate) fn run(&self) {
        self.app.run();
    }

    pub(crate) fn stop(&self) {
        self.app.stop(None);
        // `NSApplication::stop` only takes effect after the run loop processes another event.
        if let Some(event) =
            NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                NSEventType::ApplicationDefined,
                NSPoint::ZERO,
                NSEventModifierFlags::empty(),
                0.0,
                0,
                None,
                0,
                0,
                0,
            )
        {
            self.app.postEvent_atStart(&event, true);
        }
    }
}

pub(super) fn cursor_location() -> Option<CGPoint> {
    let event = CGEvent::new(None)?;
    Some(CGEvent::location(Some(&event)))
}

pub(super) fn ensure_screen_capture_permission(notify: bool) -> bool {
    if CGPreflightScreenCaptureAccess() {
        return true;
    }
    CGRequestScreenCaptureAccess();
    tracing::warn!("screen recording permission not granted");
    if notify {
        show_error(
            &t!("dialog.permission_title"),
            &t!("dialog.screen_capture_permission_macos"),
        );
    }
    false
}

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
