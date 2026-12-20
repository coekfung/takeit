use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use dispatch2::DispatchQueue;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
    NSWorkspace,
};
use objc2_core_foundation::{
    CFOptionFlags, CFString, CFUserNotification, kCFUserNotificationStopAlertLevel,
};
use objc2_foundation::{MainThreadMarker, NSError, NSPoint, NSString, NSURL};
use rust_i18n::t;

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

const SM_APP_SERVICE_ENABLED: isize = 1;
const SM_APP_SERVICE_REQUIRES_APPROVAL: isize = 2;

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

pub fn log_dir() -> Result<PathBuf> {
    let home = dirs::home_dir().context("failed to determine home directory")?;
    Ok(home.join("Library").join("Logs").join("takeit"))
}

pub fn launch_at_login() -> bool {
    sm_main_app().is_ok_and(|(_, service)| {
        let status: isize = unsafe { msg_send![&*service, status] };
        status == SM_APP_SERVICE_ENABLED
    })
}

pub fn set_launch_at_login(enabled: bool) -> Result<()> {
    let (cls, service) = sm_main_app()?;
    let status: isize = unsafe { msg_send![&*service, status] };
    if (status == SM_APP_SERVICE_ENABLED) == enabled {
        return Ok(());
    }
    if enabled {
        if status == SM_APP_SERVICE_REQUIRES_APPROVAL {
            let _: () = unsafe { msg_send![cls, openSystemSettingsLoginItems] };
            return Ok(());
        }
        let res: Result<(), Retained<NSError>> =
            unsafe { msg_send![&*service, registerAndReturnError: _] };
        res.map_err(|err| anyhow!("failed to enable launch at login: {err}"))
    } else {
        let res: Result<(), Retained<NSError>> =
            unsafe { msg_send![&*service, unregisterAndReturnError: _] };
        res.map_err(|err| anyhow!("failed to disable launch at login: {err}"))
    }
}

fn sm_main_app() -> Result<(&'static AnyClass, Retained<AnyObject>)> {
    let cls = AnyClass::get(c"SMAppService").context("SMAppService unavailable")?;
    let service: Retained<AnyObject> = unsafe { msg_send![cls, mainAppService] };
    Ok((cls, service))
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
