mod fade;
pub mod frame;
mod hud;
mod selection;

use std::time::Instant;

use egui::{CursorIcon, Event, Key, PointerButton, Pos2, Rect, ViewportId};

use crate::geometry::{MonitorGeometry, PixelRect};
use fade::Fade;
pub use frame::EguiFrame;
use hud::ToolbarAction;
use selection::SelectionState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompleteKind {
    Copy,
    Save,
    Pin,
}

pub enum UiAction {
    Cancel,
    Complete {
        kind: CompleteKind,
        region: PixelRect,
    },
}

#[derive(Default)]
pub struct UiEffects {
    pub action: Option<UiAction>,
    pub redraw: bool,
    pub cursor: Option<CursorIcon>,
}

struct PassOutput {
    frame: EguiFrame,
    cursor: CursorIcon,
    toolbar_action: Option<ToolbarAction>,
    repaint: bool,
}

pub struct OverlayUi {
    egui_ctx: egui::Context,
    geometry: MonitorGeometry,
    raw_input: egui::RawInput,
    started: Instant,
    fade: Fade,
    selection: SelectionState,
    bounds: Rect,
    redraw_pending: bool,
}

impl OverlayUi {
    pub fn new(geometry: MonitorGeometry) -> Self {
        Self {
            egui_ctx: egui::Context::default(),
            geometry,
            raw_input: egui::RawInput {
                focused: false,
                ..Default::default()
            },
            started: Instant::now(),
            fade: Fade::Idle,
            selection: SelectionState::default(),
            bounds: Rect::NOTHING,
            redraw_pending: false,
        }
    }

    pub fn start_fade_in(&mut self) {
        self.fade = Fade::start_in(Instant::now());
        self.redraw_pending = true;
    }

    /// Handle shortcuts and right-clicks immediately. Drag updates run in the next egui pass.
    pub fn handle_input(&mut self, event: Event) -> UiEffects {
        let mut effects = self.process_input(event);
        self.dedup_redraw(&mut effects);
        effects
    }

    fn process_input(&mut self, event: Event) -> UiEffects {
        let mut effects = UiEffects::default();

        if self.fade.is_closing() {
            return effects;
        }

        match event {
            Event::Key {
                key, pressed: true, ..
            } => {
                match key {
                    Key::Escape => self.begin_cancel(&mut effects),
                    Key::Enter if self.selection.has_completed_selection() => {
                        effects.action = Some(self.complete(CompleteKind::Copy));
                    }
                    _ => {}
                }
                return effects;
            }
            Event::PointerButton {
                button: PointerButton::Secondary,
                pressed: true,
                ..
            } => {
                if self.selection.rect().is_some() {
                    self.selection = SelectionState::default();
                    effects.redraw = true;
                } else {
                    self.begin_cancel(&mut effects);
                }
                return effects;
            }
            Event::PointerGone if self.selection.is_dragging() => return effects,
            Event::PointerButton { pos, .. } => {
                // A click can arrive before the first mouse move.
                self.raw_input.events.push(Event::PointerMoved(pos));
            }
            Event::WindowFocused(focused) => self.raw_input.focused = focused,
            _ => {}
        }

        self.raw_input.events.push(event);
        effects.redraw = true;
        effects
    }

    pub fn render_initial(&mut self) -> (EguiFrame, CursorIcon) {
        let out = self.run_pass(0.0, true);
        (out.frame, out.cursor)
    }

    pub fn render(&mut self) -> (Option<EguiFrame>, UiEffects) {
        // Clear before rendering so animations can schedule the next frame.
        self.redraw_pending = false;
        let (frame, mut effects) = self.render_pass();
        self.dedup_redraw(&mut effects);
        (frame, effects)
    }

    fn render_pass(&mut self) -> (Option<EguiFrame>, UiEffects) {
        let mut effects = UiEffects::default();
        let dim_opacity = self.fade.sample(Instant::now());

        if self.fade.is_closing() {
            if dim_opacity <= 0.0 {
                effects.action = Some(UiAction::Cancel);
                return (None, effects);
            }
            let out = self.run_pass(dim_opacity, false);
            effects.cursor = Some(out.cursor);
            effects.redraw = true;
            return (Some(out.frame), effects);
        }

        let mut out = self.run_pass(dim_opacity, true);

        match out.toolbar_action {
            None => {}
            Some(ToolbarAction::Cancel) => self.begin_cancel(&mut effects),
            Some(ToolbarAction::Copy) => effects.action = Some(self.complete(CompleteKind::Copy)),
            Some(ToolbarAction::Save) => effects.action = Some(self.complete(CompleteKind::Save)),
            Some(ToolbarAction::Pin) => effects.action = Some(self.complete(CompleteKind::Pin)),
        }

        if effects.action.is_some() {
            out.frame.textures_delta.clear();
            return (None, effects);
        }

        if effects.cursor.is_none() {
            effects.cursor = Some(out.cursor);
        }
        if self.fade.is_animating() || out.repaint {
            effects.redraw = true;
        }
        (Some(out.frame), effects)
    }

    fn dedup_redraw(&mut self, effects: &mut UiEffects) {
        if effects.redraw {
            if self.redraw_pending {
                effects.redraw = false;
            } else {
                self.redraw_pending = true;
            }
        }
    }

    fn run_pass(&mut self, dim_opacity: f32, active: bool) -> PassOutput {
        let screen_size = self.geometry.logical_size().into();
        let raw_input = self.take_raw_input(screen_size);
        let pixel_size = (self.geometry.pixel_width, self.geometry.pixel_height);

        let mut bounds = Rect::NOTHING;
        let mut toolbar_action = None;
        let mut selection = active.then_some(&mut self.selection);
        let full_output = self.egui_ctx.run_ui(raw_input, |ui| {
            bounds = ui.max_rect();
            toolbar_action = hud::draw_hud(ui, pixel_size, dim_opacity, selection.as_deref_mut());
        });
        self.bounds = bounds;

        let repaint = full_output
            .viewport_output
            .get(&ViewportId::ROOT)
            .is_some_and(|o| o.repaint_delay.is_zero());
        let primitives = self
            .egui_ctx
            .tessellate(full_output.shapes, full_output.pixels_per_point);

        PassOutput {
            frame: EguiFrame {
                screen_size,
                pixels_per_point: full_output.pixels_per_point,
                primitives,
                textures_delta: full_output.textures_delta,
            },
            cursor: full_output.platform_output.cursor_icon,
            toolbar_action,
            repaint,
        }
    }

    fn take_raw_input(&mut self, screen_size: [f32; 2]) -> egui::RawInput {
        let mut raw_input = self.raw_input.take();
        raw_input.time = Some(self.started.elapsed().as_secs_f64());
        raw_input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, screen_size.into()));
        raw_input.viewport_id = ViewportId::ROOT;
        raw_input
            .viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(self.geometry.scale_factor);
        raw_input
    }

    fn begin_cancel(&mut self, effects: &mut UiEffects) {
        if self.fade.is_closing() {
            return;
        }
        if !self.fade.start_out(Instant::now()) {
            effects.action = Some(UiAction::Cancel);
            return;
        }
        self.selection = SelectionState::default();
        effects.cursor = Some(CursorIcon::Default);
        effects.redraw = true;
    }

    fn complete(&mut self, kind: CompleteKind) -> UiAction {
        let Some(region) = self.selection.pixel_rect(
            self.bounds,
            self.geometry.pixel_width,
            self.geometry.pixel_height,
        ) else {
            return UiAction::Cancel;
        };
        UiAction::Complete { kind, region }
    }
}
