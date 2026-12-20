use std::sync::Arc;

use anyhow::{Context, Result};
use rust_i18n::t;
use tracing::warn;
use tray_icon::menu::accelerator::Accelerator;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    Capture,
    OpenSaveDir,
    OpenConfigDir,
    ToggleLaunchAtLogin,
    Restart,
    Quit,
}

pub struct Tray {
    _icon: TrayIcon,
    launch_at_login: CheckMenuItem,
}

impl Tray {
    pub fn new(
        shortcuts: &[(TrayAction, &str)],
        launch_at_login_enabled: bool,
        on_action: impl Fn(TrayAction) + Send + Sync + 'static,
    ) -> Result<Self> {
        let capture = MenuItem::new(t!("tray.capture"), true, None);
        let open_save_dir = MenuItem::new(t!("tray.open_save_dir"), true, None);
        let open_config_dir = MenuItem::new(t!("tray.open_config_dir"), true, None);
        let launch_at_login = CheckMenuItem::new(
            t!("tray.launch_at_login"),
            true,
            launch_at_login_enabled,
            None,
        );
        let restart = MenuItem::new(t!("tray.restart"), true, None);
        let quit = MenuItem::new(t!("tray.quit"), true, None);
        let capture_id = capture.id().clone();
        let open_save_dir_id = open_save_dir.id().clone();
        let open_config_dir_id = open_config_dir.id().clone();
        let launch_at_login_id = launch_at_login.id().clone();
        let restart_id = restart.id().clone();
        let quit_id = quit.id().clone();

        let menu = Menu::with_items(&[
            &capture,
            &open_save_dir,
            &open_config_dir,
            &PredefinedMenuItem::separator(),
            &launch_at_login,
            &PredefinedMenuItem::separator(),
            &restart,
            &quit,
        ])
        .context("failed to build tray menu")?;

        for &(action, shortcut) in shortcuts {
            let shortcut = shortcut.trim();
            if shortcut.is_empty() {
                continue;
            }
            let item = match action {
                TrayAction::Capture => &capture,
                TrayAction::OpenSaveDir => &open_save_dir,
                TrayAction::OpenConfigDir => &open_config_dir,
                TrayAction::ToggleLaunchAtLogin => continue,
                TrayAction::Restart => &restart,
                TrayAction::Quit => &quit,
            };
            match shortcut.parse::<Accelerator>() {
                Ok(accel) => {
                    if let Err(err) = item.set_accelerator(Some(accel)) {
                        warn!(?action, shortcut, "failed to display tray shortcut: {err}");
                    }
                }
                Err(err) => {
                    warn!(?action, shortcut, "failed to parse tray shortcut: {err}");
                }
            }
        }

        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let action = if event.id == capture_id {
                TrayAction::Capture
            } else if event.id == open_save_dir_id {
                TrayAction::OpenSaveDir
            } else if event.id == open_config_dir_id {
                TrayAction::OpenConfigDir
            } else if event.id == launch_at_login_id {
                TrayAction::ToggleLaunchAtLogin
            } else if event.id == restart_id {
                TrayAction::Restart
            } else if event.id == quit_id {
                TrayAction::Quit
            } else {
                return;
            };
            on_action(action);
        })));

        let icon = build_icon().context("failed to build tray icon image")?;
        let builder = TrayIconBuilder::new()
            .with_tooltip("TakeIt")
            .with_menu(Box::new(menu));

        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(icon);
        #[cfg(not(target_os = "macos"))]
        let builder = builder.with_icon(icon);

        Ok(Self {
            _icon: builder.build().context("failed to register tray icon")?,
            launch_at_login,
        })
    }

    pub fn set_launch_at_login(&self, enabled: bool) {
        self.launch_at_login.set_checked(enabled);
    }
}

fn build_icon() -> Result<Icon, tray_icon::BadIcon> {
    const SIZE: usize = 32;
    const COLOR: [u8; 4] = [0x0E, 0xA5, 0xE9, 0xFF];
    let mut rgba = vec![0u8; SIZE * SIZE * 4];

    for y in 0..SIZE {
        for x in 0..SIZE {
            let in_h_bar = (3..6).contains(&y) || (26..29).contains(&y);
            let in_v_bar = (3..6).contains(&x) || (26..29).contains(&x);
            let in_h_arm = (3..11).contains(&x) || (21..29).contains(&x);
            let in_v_arm = (3..11).contains(&y) || (21..29).contains(&y);
            let in_center = (14..18).contains(&x) && (14..18).contains(&y);

            if (in_h_bar && in_h_arm) || (in_v_bar && in_v_arm) || in_center {
                let i = (y * SIZE + x) * 4;
                rgba[i..i + 4].copy_from_slice(&COLOR);
            }
        }
    }

    Icon::from_rgba_with_scale(rgba, SIZE as u32, SIZE as u32, 2.0)
}
