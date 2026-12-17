#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod config;
mod export;
mod hotkey;
mod logging;
mod overlay;
mod platform;
mod tray;

rust_i18n::i18n!("locales", fallback = "en");

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Error, Result};
use rust_i18n::t;
use tracing::{error, info, trace};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::WindowId;

use crate::config::{Config, Language, LogLevel};
use crate::hotkey::{HotkeyAction, Hotkeys};
use crate::overlay::{CompleteKind, OverlayAction, OverlaySession};
use crate::tray::{Tray, TrayAction};

#[derive(Debug)]
enum AppEvent {
    Hotkey(HotkeyAction),
    Tray(TrayAction),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitAction {
    Quit,
    Restart,
}

struct App {
    proxy: EventLoopProxy<AppEvent>,
    config: Config,
    config_dir: PathBuf,
    hotkeys: Option<Hotkeys>,
    tray: Option<Tray>,
    overlay: Option<OverlaySession>,
    exit_action: ExitAction,
    fatal_error: Option<Error>,
}

impl App {
    fn new(proxy: EventLoopProxy<AppEvent>, config: Config, config_dir: PathBuf) -> Self {
        Self {
            proxy,
            config,
            config_dir,
            hotkeys: None,
            tray: None,
            overlay: None,
            exit_action: ExitAction::Quit,
            fatal_error: None,
        }
    }
}

impl ApplicationHandler<AppEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.tray.is_some() {
            return;
        }

        let bindings = [(HotkeyAction::Capture, self.config.hotkeys.capture.as_str())];
        let proxy = self.proxy.clone();
        let hotkeys = match Hotkeys::register(&bindings, move |action| {
            let _ = proxy.send_event(AppEvent::Hotkey(action));
        }) {
            Ok(hotkeys) => hotkeys,
            Err(err) => {
                self.fatal_error = Some(err);
                event_loop.exit();
                return;
            }
        };

        let mut shortcuts = Vec::new();
        if hotkeys.is_registered(HotkeyAction::Capture) {
            shortcuts.push((TrayAction::Capture, self.config.hotkeys.capture.as_str()));
        }
        self.hotkeys = Some(hotkeys);

        let proxy = self.proxy.clone();
        match Tray::new(&shortcuts, move |action| {
            let _ = proxy.send_event(AppEvent::Tray(action));
        }) {
            Ok(tray) => self.tray = Some(tray),
            Err(err) => {
                self.hotkeys = None;
                self.fatal_error = Some(err.context("failed to initialize tray"));
                event_loop.exit();
                return;
            }
        }

        #[cfg(target_os = "macos")]
        let _ = ensure_macos_screen_capture_permission(false);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::Hotkey(HotkeyAction::Capture) | AppEvent::Tray(TrayAction::Capture) => {
                if self.overlay.is_some() {
                    return;
                }
                #[cfg(target_os = "macos")]
                if !ensure_macos_screen_capture_permission(true) {
                    return;
                }

                trace!("capturing monitors");
                let monitors = match capture::capture_all() {
                    Ok(monitors) => monitors,
                    Err(err) => {
                        error!("failed to capture screen: {err:#}");
                        return;
                    }
                };
                trace!(count = monitors.len(), "captured monitors");
                for m in &monitors {
                    trace!(
                        id = m.id,
                        x = m.x,
                        y = m.y,
                        width = m.width,
                        height = m.height,
                        scale_factor = m.scale_factor,
                        pixel_width = m.pixel_width,
                        pixel_height = m.pixel_height,
                        bytes = m.rgba.len(),
                        "monitor"
                    );
                }

                match OverlaySession::open(event_loop, monitors) {
                    Ok(session) => self.overlay = Some(session),
                    Err(err) => error!("failed to open overlay: {err:#}"),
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
                if let Err(err) = platform::open_dir(&self.config_dir) {
                    error!("failed to open config folder: {err:#}");
                }
            }
            AppEvent::Tray(TrayAction::Restart) => {
                self.exit_action = ExitAction::Restart;
                self.overlay = None;
                self.hotkeys = None;
                self.tray = None;
                event_loop.exit();
            }
            AppEvent::Tray(TrayAction::Quit) => {
                self.overlay = None;
                self.hotkeys = None;
                self.tray = None;
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(overlay) = self.overlay.as_mut() else {
            return;
        };
        match overlay.handle_window_event(event_loop, id, &event) {
            OverlayAction::Continue => {}
            OverlayAction::Cancel => {
                self.overlay = None;
            }
            OverlayAction::Complete {
                kind,
                monitor,
                region,
            } => {
                self.overlay = None;
                let image = match export::crop(&monitor, region) {
                    Ok(image) => image,
                    Err(err) => {
                        error!("failed to crop screenshot: {err:#}");
                        return;
                    }
                };
                match kind {
                    CompleteKind::Copy => match export::copy_to_clipboard(&image) {
                        Ok(()) => info!(
                            width = image.width,
                            height = image.height,
                            "copied screenshot to clipboard"
                        ),
                        Err(err) => error!("failed to copy screenshot: {err:#}"),
                    },
                    CompleteKind::Save => {
                        match export::save_to_dir(&image, &self.config.save_dir, self.config.format)
                        {
                            Ok(path) => info!(
                                path = %path.display(),
                                width = image.width,
                                height = image.height,
                                "saved screenshot"
                            ),
                            Err(err) => error!("failed to save screenshot: {err:#}"),
                        }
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

fn run(config: Config, config_dir: PathBuf) -> Result<ExitAction> {
    let mut builder = EventLoop::<AppEvent>::with_user_event();

    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder
            .with_activation_policy(ActivationPolicy::Accessory)
            .with_default_menu(false)
            .with_activate_ignoring_other_apps(false);
    }

    let event_loop = builder.build().context("failed to create event loop")?;
    event_loop.set_control_flow(ControlFlow::Wait);

    let mut app = App::new(event_loop.create_proxy(), config, config_dir);
    event_loop
        .run_app(&mut app)
        .context("event loop exited with error")?;
    if let Some(err) = app.fatal_error {
        return Err(err);
    }
    Ok(app.exit_action)
}

fn main() -> Result<()> {
    rust_i18n::set_locale(&Language::Auto.resolve());
    install_panic_hook();

    let (config, config_dir) = match Config::load() {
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

    match run(config, config_dir) {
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
