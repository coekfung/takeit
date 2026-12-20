use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tracing::{info, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    Capture,
}

pub struct Hotkeys {
    _manager: Option<GlobalHotKeyManager>,
    registered: HashSet<HotkeyAction>,
}

impl Hotkeys {
    pub fn register(
        bindings: &[(HotkeyAction, &str)],
        on_action: impl Fn(HotkeyAction) + Send + Sync + 'static,
    ) -> Result<Self> {
        let parsed: Vec<(HotkeyAction, &str, HotKey)> = bindings
            .iter()
            .filter_map(|&(action, shortcut)| {
                let shortcut = shortcut.trim();
                if shortcut.is_empty() {
                    return None;
                }
                let result = shortcut
                    .parse()
                    .with_context(|| format!("invalid hotkey \"{shortcut}\" for {action:?}"))
                    .map(|hotkey| (action, shortcut, hotkey));
                Some(result)
            })
            .collect::<Result<_>>()?;

        if parsed.is_empty() {
            return Ok(Self {
                _manager: None,
                registered: HashSet::new(),
            });
        }

        let manager =
            GlobalHotKeyManager::new().context("failed to initialize global hotkey manager")?;

        let mut action_by_id = HashMap::new();
        let mut registered = HashSet::new();
        for (action, shortcut, hotkey) in parsed {
            match manager.register(hotkey) {
                Ok(()) => {
                    action_by_id.insert(hotkey.id(), action);
                    registered.insert(action);
                    info!(?action, hotkey = shortcut, "registered global hotkey");
                }
                Err(global_hotkey::Error::AlreadyRegistered(_)) => {
                    warn!(
                        ?action,
                        hotkey = shortcut,
                        "hotkey is already in use, skipping"
                    );
                }
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!("failed to register hotkey \"{shortcut}\" for {action:?}")
                    });
                }
            }
        }

        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state == HotKeyState::Pressed
                && let Some(&action) = action_by_id.get(&event.id)
            {
                on_action(action);
            }
        }));

        Ok(Self {
            _manager: Some(manager),
            registered,
        })
    }

    pub fn is_registered(&self, action: HotkeyAction) -> bool {
        self.registered.contains(&action)
    }
}
