mod fade;
mod hud;
mod selection;

use std::time::Instant;

use egui::{CursorIcon, PointerButton, Pos2, Rect, ViewportId, pos2, vec2};

use crate::capture::{MonitorGeometry, PixelRect};
use crate::overlay::{OverlayEvent, OverlayFrame, OverlayKey};
use crate::ui::fade::Fade;
use crate::ui::hud::ToolbarAction;
use crate::ui::selection::SelectionState;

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
    pub reset_cursor: bool,
}

struct PassOutput {
    frame: OverlayFrame,
    cursor: CursorIcon,
    toolbar_action: Option<ToolbarAction>,
    repaint: bool,
}

pub struct OverlayUi {
    egui_ctx: egui::Context,
    geometry: MonitorGeometry,
    raw_input: egui::RawInput,
    focused: bool,
    started: Instant,
    fade: Fade,
    selection: SelectionState,
    bounds: Rect,
}

impl OverlayUi {
    pub fn new(geometry: MonitorGeometry) -> Self {
        Self {
            egui_ctx: egui::Context::default(),
            geometry,
            raw_input: egui::RawInput::default(),
            focused: false,
            started: Instant::now(),
            fade: Fade::Idle,
            selection: SelectionState::default(),
            bounds: Rect::NOTHING,
        }
    }

    pub fn start_fade_in(&mut self) {
        self.fade = Fade::start_in(Instant::now());
    }

    pub fn handle_event(&mut self, event: OverlayEvent) -> UiEffects {
        let mut effects = UiEffects::default();

        if self.fade.is_closing() {
            if matches!(event, OverlayEvent::CloseRequested) {
                effects.action = Some(UiAction::Cancel);
            }
            return effects;
        }

        match event {
            OverlayEvent::CloseRequested => {
                effects.action = Some(UiAction::Cancel);
            }
            OverlayEvent::KeyDown { key } => match key {
                OverlayKey::Escape => self.begin_cancel(&mut effects),
                OverlayKey::Enter if self.selection.has_completed_selection() => {
                    effects.action = Some(self.complete(CompleteKind::Copy));
                }
                _ => {}
            },
            OverlayEvent::PointerButton {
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
            }
            OverlayEvent::PointerButton {
                x,
                y,
                button,
                pressed,
            } => {
                let pos = pos2(x, y);
                self.raw_input.events.push(egui::Event::PointerMoved(pos));
                self.raw_input.events.push(egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
                effects.redraw = true;
            }
            OverlayEvent::PointerMoved { x, y } => {
                self.raw_input
                    .events
                    .push(egui::Event::PointerMoved(pos2(x, y)));
                effects.redraw = true;
            }
            OverlayEvent::PointerLeft => {
                if !self.selection.is_dragging() {
                    self.raw_input.events.push(egui::Event::PointerGone);
                    effects.redraw = true;
                }
            }
            OverlayEvent::Focused(focused) => {
                self.focused = focused;
                self.raw_input
                    .events
                    .push(egui::Event::WindowFocused(focused));
                effects.redraw = true;
            }
            OverlayEvent::RedrawRequested => {}
        }

        effects
    }

    pub fn render_initial(&mut self) -> (OverlayFrame, CursorIcon) {
        let out = self.run_pass(0.0, true);
        (out.frame, out.cursor)
    }

    pub fn render(&mut self) -> (Option<(OverlayFrame, CursorIcon)>, UiEffects) {
        let mut effects = UiEffects::default();
        let dim_opacity = self.fade.sample(Instant::now());

        if self.fade.is_closing() {
            if dim_opacity <= 0.0 {
                effects.action = Some(UiAction::Cancel);
                return (None, effects);
            }
            let out = self.run_pass(dim_opacity, false);
            effects.redraw = true;
            return (Some((out.frame, out.cursor)), effects);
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

        if self.fade.is_animating() || out.repaint {
            effects.redraw = true;
        }
        (Some((out.frame, out.cursor)), effects)
    }

    fn run_pass(&mut self, dim_opacity: f32, active: bool) -> PassOutput {
        let raw_input = self.take_raw_input();
        let pixel_size = (self.geometry.pixel_width, self.geometry.pixel_height);

        let mut bounds = Rect::NOTHING;
        let mut toolbar_action = None;
        let mut selection = active.then_some(&mut self.selection);
        let full_output = self.egui_ctx.run_ui(raw_input, |ui| {
            bounds = ui.max_rect();
            toolbar_action = hud::draw_hud(ui, pixel_size, selection.as_deref_mut());
        });
        self.bounds = bounds;

        let selection_rect = active.then(|| self.selection.rect()).flatten();
        let repaint = full_output
            .viewport_output
            .get(&ViewportId::ROOT)
            .is_some_and(|o| o.repaint_delay.is_zero());
        let primitives = self
            .egui_ctx
            .tessellate(full_output.shapes, full_output.pixels_per_point);

        PassOutput {
            frame: OverlayFrame {
                dim_opacity,
                selection_rect,
                pixels_per_point: full_output.pixels_per_point,
                primitives,
                textures_delta: full_output.textures_delta,
            },
            cursor: full_output.platform_output.cursor_icon,
            toolbar_action,
            repaint,
        }
    }

    fn take_raw_input(&mut self) -> egui::RawInput {
        let (logical_w, logical_h) = self.geometry.logical_size();
        let mut raw_input = self.raw_input.take();
        raw_input.time = Some(self.started.elapsed().as_secs_f64());
        raw_input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(logical_w, logical_h)));
        raw_input.viewport_id = ViewportId::ROOT;
        raw_input.focused = self.focused;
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
        effects.reset_cursor = true;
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
