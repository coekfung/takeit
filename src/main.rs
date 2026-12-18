#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod config;
mod export;
mod hotkey;
mod logging;
mod overlay;
mod platform;
mod session;
mod tray;
mod ui;

rust_i18n::i18n!("locales", fallback = "en");

use std::env;
use std::fs;
use std::process::Command;
use std::sync::{Arc, mpsc};
use std::thread;

use anyhow::{Context, Error, Result};
use rust_i18n::t;
use tracing::{error, info};

use crate::config::{Config, Language, LogLevel};
use crate::hotkey::{HotkeyAction, Hotkeys};
use crate::overlay::{NativeOverlay, OverlayBackend, OverlayEvent, SurfaceId};
use crate::platform::{AppHandler, AppProxy, LoopControl};
use crate::session::{CaptureOutcome, CaptureSession};
use crate::tray::{Tray, TrayAction};

#[derive(Debug)]
enum AppEvent {
    Hotkey(HotkeyAction),
    Tray(TrayAction),
    Overlay(SurfaceId, OverlayEvent),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitAction {
    Quit,
    Restart,
}

struct App {
    config: Config,
    hotkeys: Option<Hotkeys>,
    tray: Option<Tray>,
    session: Option<CaptureSession<NativeOverlay>>,
    overlay_resources: <NativeOverlay as OverlayBackend>::Resources,
    exit_action: ExitAction,
    fatal_error: Option<Error>,
}

impl App {
    fn new(config: Config) -> Self {
        Self {
            config,
            hotkeys: None,
            tray: None,
            session: None,
            overlay_resources: Default::default(),
            exit_action: ExitAction::Quit,
            fatal_error: None,
        }
    }

    fn start_capture(&mut self, proxy: &AppProxy<AppEvent>) -> Result<()> {
        if self.session.is_some() {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        if !ensure_macos_screen_capture_permission(true) {
            return Ok(());
        }

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || capture::capture_all(tx));
        let event_proxy = proxy.clone();
        let session = CaptureSession::<NativeOverlay>::open(
            rx,
            &mut self.overlay_resources,
            Arc::new(move |id, event| event_proxy.send(AppEvent::Overlay(id, event))),
        )
        .context("failed to open overlay")?;
        self.session = Some(session);
        Ok(())
    }

    fn finish_capture(&self, outcome: CaptureOutcome) -> Result<()> {
        match outcome {
            CaptureOutcome::Cancel => {}
            CaptureOutcome::Copy(image) => {
                export::copy_to_clipboard(&image)?;
                info!(
                    width = image.width,
                    height = image.height,
                    "copied screenshot to clipboard"
                );
            }
            CaptureOutcome::Save(image) => {
                let path = export::save_to_dir(&image, &self.config.save_dir, self.config.format)?;
                info!(
                    path = %path.display(),
                    width = image.width,
                    height = image.height,
                    "saved screenshot"
                );
            }
        }
        Ok(())
    }

    fn fail(&mut self, control: &mut LoopControl, err: Error) {
        self.fatal_error = Some(err);
        self.session = None;
        self.hotkeys = None;
        self.tray = None;
        control.exit();
    }

    fn exit(&mut self, control: &mut LoopControl, action: ExitAction) {
        self.exit_action = action;
        self.session = None;
        self.hotkeys = None;
        self.tray = None;
        control.exit();
    }
}

impl AppHandler<AppEvent> for App {
    fn on_start(&mut self, proxy: &AppProxy<AppEvent>, control: &mut LoopControl) {
        let bindings = [(HotkeyAction::Capture, self.config.hotkeys.capture.as_str())];
        let hotkey_proxy = proxy.clone();
        let hotkeys = match Hotkeys::register(&bindings, move |action| {
            hotkey_proxy.send(AppEvent::Hotkey(action));
        }) {
            Ok(hotkeys) => hotkeys,
            Err(err) => {
                self.fail(control, err);
                return;
            }
        };

        let mut shortcuts = Vec::new();
        if hotkeys.is_registered(HotkeyAction::Capture) {
            shortcuts.push((TrayAction::Capture, self.config.hotkeys.capture.as_str()));
        }
        self.hotkeys = Some(hotkeys);

        let tray_proxy = proxy.clone();
        match Tray::new(&shortcuts, move |action| {
            tray_proxy.send(AppEvent::Tray(action));
        }) {
            Ok(tray) => {
                self.tray = Some(tray);
                #[cfg(target_os = "macos")]
                let _ = ensure_macos_screen_capture_permission(false);
            }
            Err(err) => self.fail(control, err.context("failed to initialize tray")),
        }
    }

    fn on_event(&mut self, proxy: &AppProxy<AppEvent>, control: &mut LoopControl, event: AppEvent) {
        match event {
            AppEvent::Hotkey(HotkeyAction::Capture) | AppEvent::Tray(TrayAction::Capture) => {
                if let Err(err) = self.start_capture(proxy) {
                    error!("{err:#}");
                }
            }
            AppEvent::Tray(TrayAction::OpenSaveDir) => {
                let result = fs::create_dir_all(&self.config.save_dir)
                    .with_context(|| {
                        format!(
                            "failed to create screenshots folder {}",
                            self.config.save_dir.display()
                        )
                    })
                    .and_then(|()| platform::open_dir(&self.config.save_dir));
                if let Err(err) = result {
                    error!("failed to open screenshots folder: {err:#}");
                }
            }
            AppEvent::Tray(TrayAction::OpenConfigDir) => {
                let result = Config::dir().and_then(|dir| platform::open_dir(&dir));
                if let Err(err) = result {
                    error!("failed to open config folder: {err:#}");
                }
            }
            AppEvent::Tray(TrayAction::Restart) => self.exit(control, ExitAction::Restart),
            AppEvent::Tray(TrayAction::Quit) => self.exit(control, ExitAction::Quit),
            AppEvent::Overlay(id, overlay_event) => {
                let Some(session) = self.session.as_mut() else {
                    return;
                };
                if let Some(outcome) = session.handle_event(id, overlay_event) {
                    self.session = None;
                    if let Err(err) = self.finish_capture(outcome) {
                        error!("{err:#}");
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn ensure_macos_screen_capture_permission(notify: bool) -> bool {
    use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};

    if CGPreflightScreenCaptureAccess() {
        return true;
    }
    CGRequestScreenCaptureAccess();
    tracing::warn!("screen recording permission not granted");
    if notify {
        platform::show_error(
            &t!("dialog.permission_title"),
            &t!("dialog.screen_capture_permission_macos"),
        );
    }
    false
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_hook(info);
        let message = info.to_string();
        error!("panic: {message}");
        notify_fatal(&message);
    }));
}

fn notify_fatal(detail: &str) {
    let message = match platform::log_dir() {
        Ok(dir) => format!("{detail}\n\n{}", t!("dialog.logs", path = dir.display())),
        Err(_) => detail.to_string(),
    };
    platform::show_error(&t!("dialog.error_title"), &message);
}

fn restart_self() -> Result<()> {
    let exe = env::current_exe().context("failed to determine current executable path")?;
    Command::new(&exe)
        .args(env::args_os().skip(1))
        .spawn()
        .with_context(|| format!("failed to relaunch {}", exe.display()))?;
    Ok(())
}

fn run(config: Config) -> Result<ExitAction> {
    let app = platform::run_app(App::new(config)).context("event loop exited with error")?;
    if let Some(err) = app.fatal_error {
        return Err(err);
    }
    Ok(app.exit_action)
}

fn main() -> Result<()> {
    rust_i18n::set_locale(&Language::Auto.resolve());
    install_panic_hook();

    let config = match Config::load() {
        Ok(loaded) => loaded,
        Err(err) => {
            let guard = logging::init(LogLevel::default()).ok();
            error!("{err:#}");
            drop(guard);
            notify_fatal(&format!("{err:#}"));
            return Err(err);
        }
    };

    rust_i18n::set_locale(&config.language.resolve());

    let guard = match logging::init(config.log_level) {
        Ok(guard) => guard,
        Err(err) => {
            notify_fatal(&format!("{err:#}"));
            return Err(err);
        }
    };

    match run(config) {
        Ok(ExitAction::Quit) => Ok(()),
        Ok(ExitAction::Restart) => {
            info!("restarting");
            drop(guard);
            if let Err(err) = restart_self() {
                notify_fatal(&format!("{err:#}"));
                return Err(err);
            }
            Ok(())
        }
        Err(err) => {
            error!("{err:#}");
            drop(guard);
            notify_fatal(&format!("{err:#}"));
            Err(err)
        }
    }
}
