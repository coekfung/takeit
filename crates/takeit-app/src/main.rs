#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod export;
mod hotkey;
mod logging;
#[cfg(target_os = "macos")]
mod macos;
mod platform;
mod tray;
#[cfg(target_os = "windows")]
mod windows;

rust_i18n::i18n!("locales", fallback = "en");

use std::collections::HashMap;
use std::env;
use std::fs;
use std::process::{Command, ExitCode};

use anyhow::{Context, Error, Result};
use rust_i18n::t;
use takeit_capture::{CaptureEvent, CaptureHost, CapturedImage, PinRequest};
use takeit_pin::{PinDesc, PinEvent, PinLabels, PinRegion, PinWindow};
use tracing::{error, info};

use crate::config::{Config, Language, LogLevel};
use crate::hotkey::{HotkeyAction, Hotkeys};
use crate::platform::{EventProxy, LoopControl};
use crate::tray::{Tray, TrayAction};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitAction {
    Quit,
    Restart,
}

struct Pin {
    image: CapturedImage,
    _window: PinWindow,
}

enum AppEvent {
    Start,
    Hotkey(HotkeyAction),
    Tray(TrayAction),
    Capture(CaptureEvent),
    Pin(u64, PinEvent),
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

    fn handle_event(
        &mut self,
        event: AppEvent,
        proxy: &EventProxy<AppEvent>,
        control: &mut LoopControl,
    ) {
        match event {
            AppEvent::Start => self.start(proxy, control),
            AppEvent::Hotkey(HotkeyAction::Capture) => self.start_capture(proxy),
            AppEvent::Tray(action) => match action {
                TrayAction::Capture => self.start_capture(proxy),
                TrayAction::OpenSaveDir => self.open_save_dir(),
                TrayAction::OpenConfigDir => open_config_dir(),
                TrayAction::ToggleLaunchAtLogin => self.toggle_launch_at_login(),
                TrayAction::Restart => self.exit(control, ExitAction::Restart),
                TrayAction::Quit => self.exit(control, ExitAction::Quit),
            },
            AppEvent::Capture(event) => self.handle_capture(proxy, event),
            AppEvent::Pin(id, event) => match event {
                PinEvent::Close => {
                    self.pins.remove(&id);
                }
                PinEvent::Copy => {
                    if let Some(pin) = self.pins.get(&id) {
                        copy_image(&pin.image, Some(id));
                    }
                }
                PinEvent::Save => {
                    if let Some(pin) = self.pins.get(&id) {
                        self.save_image(&pin.image, Some(id));
                    }
                }
            },
        }
    }

    fn start(&mut self, proxy: &EventProxy<AppEvent>, control: &mut LoopControl) {
        let bindings = [(HotkeyAction::Capture, self.config.hotkeys.capture.as_str())];
        let hotkey_proxy = proxy.clone();
        let hotkeys = match Hotkeys::register(&bindings, move |action| {
            hotkey_proxy.send_event(AppEvent::Hotkey(action));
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
        match Tray::new(&shortcuts, platform::launch_at_login(), move |action| {
            tray_proxy.send_event(AppEvent::Tray(action));
        }) {
            Ok(tray) => {
                self.tray = Some(tray);
                let _ = self.capture.preflight_permission();
            }
            Err(err) => self.fail(control, err.context("failed to initialize tray")),
        }
    }

    fn start_capture(&mut self, proxy: &EventProxy<AppEvent>) {
        if self.capture.is_active() {
            return;
        }
        if !self.capture.preflight_permission() {
            platform::show_error(
                &t!("dialog.permission_title"),
                &t!("dialog.screen_capture_permission_macos"),
            );
            return;
        }
        let capture_proxy = proxy.clone();
        if let Err(err) = self
            .capture
            .start(move |event| capture_proxy.send_event(AppEvent::Capture(event)))
            .context("failed to start capture")
        {
            error!("{err:#}");
        }
    }

    fn handle_capture(&mut self, proxy: &EventProxy<AppEvent>, event: CaptureEvent) {
        if let CaptureEvent::CopyText(text) = event {
            copy_text(&text);
            return;
        }
        self.capture.close();
        match event {
            CaptureEvent::Copy(image) => copy_image(&image, None),
            CaptureEvent::Save(image) => self.save_image(&image, None),
            CaptureEvent::Pin(pin) => self.open_pin(proxy, pin),
            CaptureEvent::Cancelled | CaptureEvent::CopyText(_) => {}
        }
    }

    fn open_pin(&mut self, proxy: &EventProxy<AppEvent>, pin: PinRequest) {
        let id = self.next_pin_id;
        self.next_pin_id += 1;
        let width = pin.image.width;
        let height = pin.image.height;
        let pin_proxy = proxy.clone();
        let window = match PinWindow::open(
            PinDesc {
                width: pin.image.width,
                height: pin.image.height,
                rgba: &pin.image.rgba,
                display_id: pin.display_id,
                source_size: pin.source_size,
                region: PinRegion {
                    x: pin.region.x,
                    y: pin.region.y,
                    width: pin.region.width,
                    height: pin.region.height,
                },
                labels: PinLabels {
                    copy: t!("pin.copy").into_owned(),
                    save: t!("pin.save").into_owned(),
                    reset_size: t!("pin.reset_size").into_owned(),
                    close: t!("pin.close").into_owned(),
                },
            },
            move |event| pin_proxy.send_event(AppEvent::Pin(id, event)),
        )
        .context("failed to open pin window")
        {
            Ok(window) => window,
            Err(err) => {
                error!("{err:#}");
                return;
            }
        };
        self.pins.insert(
            id,
            Pin {
                image: pin.image,
                _window: window,
            },
        );
        info!(id, width, height, "pinned screenshot");
    }

    fn save_image(&self, image: &CapturedImage, pin: Option<u64>) {
        match export::save_to_dir(image, &self.config.save_dir, self.config.format) {
            Ok(path) => info!(
                pin,
                path = %path.display(),
                width = image.width,
                height = image.height,
                "saved screenshot"
            ),
            Err(err) => error!("{err:#}"),
        }
    }

    fn open_save_dir(&self) {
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

    fn toggle_launch_at_login(&mut self) {
        let target = !platform::launch_at_login();
        match platform::set_launch_at_login(target) {
            Ok(()) => info!(
                enabled = platform::launch_at_login(),
                "updated launch at login"
            ),
            Err(err) => error!("{err:#}"),
        }
        if let Some(tray) = &self.tray {
            tray.set_launch_at_login(platform::launch_at_login());
        }
    }

    fn fail(&mut self, control: &mut LoopControl, err: Error) {
        self.fatal_error = Some(err);
        self.exit(control, ExitAction::Quit);
    }

    fn exit(&mut self, control: &mut LoopControl, action: ExitAction) {
        self.exit_action = action;
        self.capture.close();
        self.pins.clear();
        self.hotkeys = None;
        self.tray = None;
        control.exit();
    }
}

fn copy_image(image: &CapturedImage, pin: Option<u64>) {
    if let Err(err) = export::copy_to_clipboard(image) {
        error!("{err:#}");
        return;
    }
    info!(
        pin,
        width = image.width,
        height = image.height,
        "copied screenshot to clipboard"
    );
}

fn copy_text(text: &str) {
    if let Err(err) = export::copy_text_to_clipboard(text) {
        error!("{err:#}");
        return;
    }
    info!(chars = text.chars().count(), "copied OCR text to clipboard");
}

fn open_config_dir() {
    let result = Config::dir().and_then(|dir| platform::open_dir(&dir));
    if let Err(err) = result {
        error!("failed to open config folder: {err:#}");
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

fn run_loop(config: Config) -> Result<ExitAction> {
    let app = platform::run_app(App::new(config), AppEvent::Start, App::handle_event)
        .context("event loop exited with error")?;
    if let Some(err) = app.fatal_error {
        return Err(err);
    }
    Ok(app.exit_action)
}

fn main() -> ExitCode {
    rust_i18n::set_locale(&Language::Auto.resolve());
    install_panic_hook();

    let config = match Config::load() {
        Ok(loaded) => loaded,
        Err(err) => {
            let guard = init_logging(LogLevel::default()).ok();
            error!("{err:#}");
            drop(guard);
            notify_fatal(&format!("{err:#}"));
            return ExitCode::FAILURE;
        }
    };

    rust_i18n::set_locale(&config.language.resolve());

    let guard = match init_logging(config.log_level) {
        Ok(guard) => guard,
        Err(err) => {
            notify_fatal(&format!("{err:#}"));
            return ExitCode::FAILURE;
        }
    };

    match run_loop(config) {
        Ok(ExitAction::Quit) => ExitCode::SUCCESS,
        Ok(ExitAction::Restart) => {
            info!("restarting");
            drop(guard);
            if let Err(err) = restart_self() {
                notify_fatal(&format!("{err:#}"));
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            error!("{err:#}");
            drop(guard);
            notify_fatal(&format!("{err:#}"));
            ExitCode::FAILURE
        }
    }
}
