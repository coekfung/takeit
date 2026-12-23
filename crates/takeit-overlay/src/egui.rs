use std::time::Instant;

use egui::{Event, PointerButton, Pos2, Rect, ViewportId};

use crate::{CursorIcon, Key, Modifiers, MouseButton, OverlayEvent};

// Guaranteed 2D texture dimension limit on Metal (macOS 15+) and D3D11 (Feature Level 11_0).
const MAX_TEXTURE_SIDE: usize = 16384;

/// Collects [`OverlayEvent`]s into [`egui::RawInput`] for an overlay window.
pub struct EguiInput {
    logical_size: [f32; 2],
    raw_input: egui::RawInput,
    started: Instant,
    modifiers: egui::Modifiers,
}

impl EguiInput {
    pub fn new(logical_size: (f32, f32), scale_factor: f32) -> Self {
        let mut raw_input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, logical_size.into())),
            max_texture_side: Some(MAX_TEXTURE_SIDE),
            focused: false,
            ..Default::default()
        };
        raw_input
            .viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(scale_factor);
        Self {
            logical_size: logical_size.into(),
            raw_input,
            started: Instant::now(),
            modifiers: egui::Modifiers::NONE,
        }
    }

    pub fn logical_size(&self) -> [f32; 2] {
        self.logical_size
    }

    /// Feed an [`OverlayEvent`] into the pending [`egui::RawInput`].
    /// Returns `false` for [`OverlayEvent::CloseRequested`].
    pub fn on_event(&mut self, event: OverlayEvent) -> bool {
        match event {
            OverlayEvent::Focused(focused) => {
                self.raw_input.focused = focused;
                if let Some(vp) = self.raw_input.viewports.get_mut(&ViewportId::ROOT) {
                    vp.focused = Some(focused);
                }
                if !focused {
                    self.modifiers = egui::Modifiers::NONE;
                }
                self.raw_input.events.push(Event::WindowFocused(focused));
            }
            OverlayEvent::ModifiersChanged(modifiers) => {
                self.sync_modifiers(modifiers.into());
            }
            OverlayEvent::PointerMoved { x, y } => {
                self.raw_input
                    .events
                    .push(Event::PointerMoved(egui::pos2(x, y)));
            }
            OverlayEvent::PointerLeft => {
                self.raw_input.events.push(Event::PointerGone);
            }
            OverlayEvent::MouseButton {
                button,
                pressed,
                x,
                y,
                modifiers,
            } => {
                let modifiers = modifiers.into();
                self.sync_modifiers(modifiers);
                self.raw_input.events.push(Event::PointerButton {
                    pos: egui::pos2(x, y),
                    button: match button {
                        MouseButton::Left => PointerButton::Primary,
                        MouseButton::Right => PointerButton::Secondary,
                    },
                    pressed,
                    modifiers,
                });
            }
            OverlayEvent::Key {
                key,
                pressed,
                modifiers,
            } => {
                let modifiers: egui::Modifiers = modifiers.into();
                self.sync_modifiers(modifiers);
                if pressed
                    && key == Key::C
                    && modifiers.command_only()
                    && (!cfg!(target_os = "macos") || !modifiers.ctrl)
                {
                    self.raw_input.events.push(Event::Copy);
                    return true;
                }
                self.raw_input.events.push(Event::Key {
                    key: match key {
                        Key::Escape => egui::Key::Escape,
                        Key::Enter => egui::Key::Enter,
                        Key::A => egui::Key::A,
                        Key::C => egui::Key::C,
                    },
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers,
                });
            }
            OverlayEvent::CloseRequested => return false,
        }
        true
    }

    pub fn take(&mut self) -> egui::RawInput {
        let mut input = self.raw_input.take();
        input.time = Some(self.started.elapsed().as_secs_f64());
        input
    }

    fn sync_modifiers(&mut self, modifiers: egui::Modifiers) {
        if self.modifiers != modifiers {
            self.modifiers = modifiers;
            self.raw_input
                .events
                .push(Event::ModifiersChanged(modifiers));
        }
    }
}

impl From<Modifiers> for egui::Modifiers {
    fn from(modifiers: Modifiers) -> Self {
        Self {
            alt: modifiers.alt,
            ctrl: modifiers.ctrl,
            shift: modifiers.shift,
            mac_cmd: cfg!(target_os = "macos") && modifiers.command,
            command: if cfg!(target_os = "macos") {
                modifiers.command
            } else {
                modifiers.ctrl
            },
        }
    }
}

impl From<egui::CursorIcon> for CursorIcon {
    fn from(icon: egui::CursorIcon) -> Self {
        match icon {
            egui::CursorIcon::Crosshair => Self::Crosshair,
            egui::CursorIcon::PointingHand => Self::PointingHand,
            egui::CursorIcon::Text => Self::Text,
            egui::CursorIcon::Grab => Self::Grab,
            egui::CursorIcon::Grabbing => Self::Grabbing,
            egui::CursorIcon::ResizeHorizontal => Self::ResizeHorizontal,
            egui::CursorIcon::ResizeVertical => Self::ResizeVertical,
            egui::CursorIcon::ResizeNwSe => Self::ResizeNwSe,
            egui::CursorIcon::ResizeNeSw => Self::ResizeNeSw,
            _ => Self::Default,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command_mods() -> Modifiers {
        Modifiers {
            command: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Default::default()
        }
    }

    #[test]
    fn command_only_c_emits_copy_event() {
        let mut input = EguiInput::new((800.0, 600.0), 1.0);
        let cmd = command_mods();
        assert!(input.on_event(OverlayEvent::Key {
            key: Key::C,
            pressed: true,
            modifiers: cmd,
        }));
        let events = input.take().events;
        assert_eq!(
            events,
            vec![Event::ModifiersChanged(cmd.into()), Event::Copy]
        );

        let cmd_shift = Modifiers { shift: true, ..cmd };
        assert!(input.on_event(OverlayEvent::Key {
            key: Key::C,
            pressed: true,
            modifiers: cmd_shift,
        }));
        let events = input.take().events;
        assert!(events.iter().all(|e| !matches!(e, Event::Copy)));
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Key {
                key: egui::Key::C,
                pressed: true,
                ..
            }
        )));
    }
}
