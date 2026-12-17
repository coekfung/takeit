mod config;
mod platform;
mod tray;

use std::path::PathBuf;

use anyhow::{Context, Result};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::WindowId;

use crate::config::Config;
use crate::tray::{Tray, TrayAction};

#[derive(Debug)]
enum AppEvent {
    Tray(TrayAction),
}

struct App {
    proxy: EventLoopProxy<AppEvent>,
    config: Config,
    config_dir: PathBuf,
    tray: Option<Tray>,
}

impl App {
    fn new(proxy: EventLoopProxy<AppEvent>, config: Config, config_dir: PathBuf) -> Self {
        Self {
            proxy,
            config,
            config_dir,
            tray: None,
        }
    }
}

impl ApplicationHandler<AppEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.tray.is_some() {
            return;
        }
        let proxy = self.proxy.clone();
        match Tray::new(move |action| {
            let _ = proxy.send_event(AppEvent::Tray(action));
        }) {
            Ok(tray) => self.tray = Some(tray),
            Err(err) => {
                eprintln!("failed to initialize tray: {err:#}");
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::Tray(TrayAction::Capture) => {
                println!("capture triggered: {:?}", self.config);
            }
            AppEvent::Tray(TrayAction::OpenConfigDir) => {
                if let Err(err) = platform::open_dir(&self.config_dir) {
                    eprintln!("failed to open config folder: {err:#}");
                }
            }
            AppEvent::Tray(TrayAction::Quit) => {
                self.tray = None;
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, _event_loop: &ActiveEventLoop, _id: WindowId, _event: WindowEvent) {}
}

fn main() -> Result<()> {
    let (config, config_dir) = Config::load().context("failed to load config")?;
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
    Ok(())
}
