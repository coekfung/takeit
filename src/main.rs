#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod config;
mod export;
mod geometry;
mod hotkey;
mod logging;
#[cfg(target_os = "macos")]
mod macos;
mod pin;
mod platform;
mod tray;
mod ui;
#[cfg(target_os = "windows")]
mod windows;

rust_i18n::i18n!("locales", fallback = "en");

use std::collections::HashMap;
use std::env;
use std::fs;
use std::process::Command;
use std::sync::Arc;

use anyhow::{Context, Error, Result};
use rust_i18n::t;
use tracing::{error, info};

use crate::capture::CaptureOutcome;
use crate::config::{Config, Language, LogLevel};
use crate::export::CroppedImage;
use crate::hotkey::{HotkeyAction, Hotkeys};
use crate::pin::PinEvent;
use crate::platform::{AppHandler, AppProxy, CaptureEvent, CaptureHost, LoopControl, PinWindow};
use crate::tray::{Tray, TrayAction};

enum AppEvent {
    Hotkey(HotkeyAction),
    Tray(TrayAction),
    Capture(CaptureEvent),
    Pin(u64, PinEvent),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitAction {
    Quit,
    Restart,
}

struct Pin {
    image: CroppedImage,
    _window: PinWindow,
}

struct App {
    config: Config,
    hotkeys: Option<Hotkeys>,
    tray: Option<Tray>,
    capture: CaptureHost,
    pins: HashMap<u64, Pin>,
    next_pin_id: u64,
    exit_action: ExitAction,
    fatal_error: Option<Error>,
}

impl App {
    fn new(config: Config) -> Self {
        Self {
            config,
            hotkeys: None,
            tray: None,
            capture: CaptureHost::new(),
            pins: HashMap::new(),
            next_pin_id: 1,
            exit_action: ExitAction::Quit,
            fatal_error: None,
        }
    }

    fn start_capture(&mut self, proxy: &AppProxy<AppEvent>) -> Result<()> {
        let capture_proxy = proxy.clone();
        self.capture
            .start(Arc::new(move |event| {
                capture_proxy.send(AppEvent::Capture(event));
            }))
            .context("failed to start capture")
    }

    fn finish_capture(
        &mut self,
        proxy: &AppProxy<AppEvent>,
        outcome: CaptureOutcome,
    ) -> Result<()> {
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
            CaptureOutcome::Pin {
                image,
                monitor,
                region,
            } => {
                let id = self.next_pin_id;
                self.next_pin_id += 1;
                let width = image.width;
                let height = image.height;
                let pin_proxy = proxy.clone();
                let window = PinWindow::open(
                    &image,
                    monitor,
                    region,
                    Arc::new(move |event| pin_proxy.send(AppEvent::Pin(id, event))),
                )
                .context("failed to open pin window")?;
                self.pins.insert(
                    id,
                    Pin {
                        image,
                        _window: window,
                    },
                );
                info!(id, width, height, "pinned screenshot");
            }
        }
        Ok(())
    }

    fn handle_pin_event(&mut self, id: u64, event: PinEvent) -> Result<()> {
        match event {
            PinEvent::Close => {
                self.pins.remove(&id);
            }
            PinEvent::Copy => {
                if let Some(pin) = self.pins.get(&id) {
                    export::copy_to_clipboard(&pin.image)?;
                    info!(
                        id,
                        width = pin.image.width,
                        height = pin.image.height,
                        "copied pinned screenshot to clipboard"
                    );
                }
            }
            PinEvent::Save => {
                if let Some(pin) = self.pins.get(&id) {
                    let path =
                        export::save_to_dir(&pin.image, &self.config.save_dir, self.config.format)?;
                    info!(
                        id,
                        path = %path.display(),
                        width = pin.image.width,
                        height = pin.image.height,
                        "saved pinned screenshot"
                    );
                }
            }
        }
        Ok(())
    }

    fn fail(&mut self, control: &mut LoopControl, err: Error) {
        self.fatal_error = Some(err);
        self.capture.cancel();
        self.pins.clear();
        self.hotkeys = None;
        self.tray = None;
        control.exit();
    }

    fn exit(&mut self, control: &mut LoopControl, action: ExitAction) {
        self.exit_action = action;
        self.capture.cancel();
        self.pins.clear();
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
                self.capture.on_app_ready();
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
            AppEvent::Capture(event) => {
                if let Some(outcome) = self.capture.handle_event(event)
                    && let Err(err) = self.finish_capture(proxy, outcome)
                {
                    error!("{err:#}");
                }
            }
            AppEvent::Pin(id, event) => {
                if let Err(err) = self.handle_pin_event(id, event) {
                    error!("{err:#}");
                }
            }
        }
    }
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

fn init_logging(level: LogLevel) -> Result<tracing_appender::non_blocking::WorkerGuard> {
    let dir = platform::log_dir()?;
    logging::init(level, &dir)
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
            let guard = init_logging(LogLevel::default()).ok();
            error!("{err:#}");
            drop(guard);
            notify_fatal(&format!("{err:#}"));
            return Err(err);
        }
    };

    rust_i18n::set_locale(&config.language.resolve());

    let guard = match init_logging(config.log_level) {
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
