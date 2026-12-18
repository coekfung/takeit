mod fade;
mod hud;
mod selection;

use std::sync::Arc;
use std::time::Instant;

use egui::{CursorIcon, PointerButton, Pos2, Rect, ViewportId, pos2, vec2};

use crate::capture::{MonitorGeometry, PixelRect};
use crate::overlay::{OverlayEvent, OverlayFrame, OverlayKey, SurfaceId};
use crate::ui::fade::Fade;
use crate::ui::hud::ToolbarAction;
use crate::ui::selection::SelectionState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompleteKind {
    Copy,
    Save,
}

pub enum UiAction {
    Cancel,
    Complete {
        kind: CompleteKind,
        surface_id: SurfaceId,
        region: PixelRect,
    },
}

#[derive(Default)]
pub struct UiEffects {
    pub action: Option<UiAction>,
    pub focus: Option<(SurfaceId, bool)>,
    pub redraw: Vec<SurfaceId>,
    pub redraw_all: bool,
    pub reset_cursors: bool,
}

struct ActiveSelection {
    surface_id: SurfaceId,
    state: SelectionState,
    bounds: Rect,
}

struct SurfaceUiState {
    viewport_id: ViewportId,
    geometry: MonitorGeometry,
    raw_input: egui::RawInput,
    focused: bool,
}

struct PassOutput {
    frame: OverlayFrame,
    cursor: CursorIcon,
    bounds: Rect,
    toolbar_action: Option<ToolbarAction>,
    repaint: bool,
}

pub struct OverlayUi {
    egui_ctx: egui::Context,
    started: Instant,
    fade: Fade,
    active: Option<ActiveSelection>,
    surfaces: Vec<SurfaceUiState>,
}

impl OverlayUi {
    pub fn new(surfaces: impl IntoIterator<Item = MonitorGeometry>) -> Self {
        let egui_ctx = egui::Context::default();
        egui_ctx.set_embed_viewports(false);

        let surfaces = surfaces
            .into_iter()
            .enumerate()
            .map(|(idx, geometry)| {
                let viewport_id = if idx == 0 {
                    ViewportId::ROOT
                } else {
                    register_child_viewport(&egui_ctx, geometry.id)
                };
                SurfaceUiState {
                    viewport_id,
                    geometry,
                    raw_input: egui::RawInput::default(),
                    focused: false,
                }
            })
            .collect();

        Self {
            egui_ctx,
            started: Instant::now(),
            fade: Fade::Idle,
            active: None,
            surfaces,
        }
    }

    pub fn start_fade_in(&mut self) {
        self.fade = Fade::start_in(Instant::now());
    }

    pub fn handle_event(&mut self, id: SurfaceId, event: OverlayEvent) -> UiEffects {
        let mut effects = UiEffects::default();
        if id.0 >= self.surfaces.len() {
            return effects;
        }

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
                OverlayKey::Enter
                    if self
                        .active
                        .as_ref()
                        .is_some_and(|a| a.state.has_completed_selection()) =>
                {
                    effects.action = Some(self.complete(CompleteKind::Copy));
                }
                _ => {}
            },
            OverlayEvent::PointerButton {
                button: PointerButton::Secondary,
                pressed: true,
                ..
            } => {
                if let Some(active) = self.active.take() {
                    effects.redraw.push(active.surface_id);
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
                let surface = &mut self.surfaces[id.0];
                let pos = pos2(x, y);
                surface
                    .raw_input
                    .events
                    .push(egui::Event::PointerMoved(pos));
                surface.raw_input.events.push(egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
                effects.redraw.push(id);
            }
            OverlayEvent::PointerMoved { x, y } => {
                if !self.is_dragging() {
                    effects.focus = Some((id, false));
                }
                self.surfaces[id.0]
                    .raw_input
                    .events
                    .push(egui::Event::PointerMoved(pos2(x, y)));
                effects.redraw.push(id);
            }
            OverlayEvent::PointerEntered => {
                if !self.is_dragging() {
                    effects.focus = Some((id, true));
                }
                effects.redraw.push(id);
            }
            OverlayEvent::PointerLeft => {
                let dragging_here = self
                    .active
                    .as_ref()
                    .is_some_and(|a| a.surface_id == id && a.state.is_dragging());
                if !dragging_here {
                    self.surfaces[id.0]
                        .raw_input
                        .events
                        .push(egui::Event::PointerGone);
                    effects.redraw.push(id);
                }
            }
            OverlayEvent::Focused(focused) => {
                let surface = &mut self.surfaces[id.0];
                surface.focused = focused;
                surface
                    .raw_input
                    .events
                    .push(egui::Event::WindowFocused(focused));
                effects.redraw.push(id);
            }
            OverlayEvent::RedrawRequested => {}
        }

        effects
    }

    pub fn render_initial(&mut self, id: SurfaceId) -> Option<(OverlayFrame, CursorIcon)> {
        let mut empty = SelectionState::default();
        let out = self.run_pass(id, 0.0, Some(&mut empty))?;
        Some((out.frame, out.cursor))
    }

    pub fn render(&mut self, id: SurfaceId) -> (Option<(OverlayFrame, CursorIcon)>, UiEffects) {
        let mut effects = UiEffects::default();
        let dim_opacity = self.fade.sample(Instant::now());

        if self.fade.is_closing() {
            if dim_opacity <= 0.0 {
                effects.action = Some(UiAction::Cancel);
                return (None, effects);
            }
            let rendered = self.run_pass(id, dim_opacity, None).map(|out| {
                effects.redraw.push(id);
                (out.frame, out.cursor)
            });
            return (rendered, effects);
        }

        let mut state = self
            .active
            .take_if(|a| a.surface_id == id)
            .map(|a| a.state)
            .unwrap_or_default();

        let Some(mut out) = self.run_pass(id, dim_opacity, Some(&mut state)) else {
            return (None, effects);
        };

        if state.rect().is_some() {
            if let Some(prev) = self.active.take() {
                effects.redraw.push(prev.surface_id);
            }
            self.active = Some(ActiveSelection {
                surface_id: id,
                state,
                bounds: out.bounds,
            });
        }

        match out.toolbar_action {
            None => {}
            Some(ToolbarAction::Cancel) => self.begin_cancel(&mut effects),
            Some(ToolbarAction::Copy) => effects.action = Some(self.complete(CompleteKind::Copy)),
            Some(ToolbarAction::Save) => effects.action = Some(self.complete(CompleteKind::Save)),
        }

        if effects.action.is_some() {
            out.frame.textures_delta.clear();
            return (None, effects);
        }

        if self.fade.is_animating() || out.repaint {
            effects.redraw.push(id);
        }
        (Some((out.frame, out.cursor)), effects)
    }

    fn run_pass(
        &mut self,
        id: SurfaceId,
        dim_opacity: f32,
        mut selection: Option<&mut SelectionState>,
    ) -> Option<PassOutput> {
        let surface = self.surfaces.get_mut(id.0)?;
        let raw_input = take_raw_input(surface, self.started);
        let viewport_id = surface.viewport_id;
        let pixel_size = (surface.geometry.pixel_width, surface.geometry.pixel_height);

        let mut bounds = Rect::NOTHING;
        let mut toolbar_action = None;
        let full_output = self.egui_ctx.run_ui(raw_input, |ui| {
            bounds = ui.max_rect();
            toolbar_action = hud::draw_hud(ui, pixel_size, selection.as_deref_mut());
        });

        let selection_rect = selection.as_deref().and_then(|s| s.rect());
        let repaint = full_output
            .viewport_output
            .get(&viewport_id)
            .is_some_and(|o| o.repaint_delay.is_zero());
        let primitives = self
            .egui_ctx
            .tessellate(full_output.shapes, full_output.pixels_per_point);

        Some(PassOutput {
            frame: OverlayFrame {
                dim_opacity,
                selection_rect,
                pixels_per_point: full_output.pixels_per_point,
                primitives,
                textures_delta: full_output.textures_delta,
            },
            cursor: full_output.platform_output.cursor_icon,
            bounds,
            toolbar_action,
            repaint,
        })
    }

    fn is_dragging(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.state.is_dragging())
    }

    fn begin_cancel(&mut self, effects: &mut UiEffects) {
        if self.fade.is_closing() {
            return;
        }
        if !self.fade.start_out(Instant::now()) {
            effects.action = Some(UiAction::Cancel);
            return;
        }
        self.active = None;
        effects.reset_cursors = true;
        effects.redraw_all = true;
    }

    fn complete(&mut self, kind: CompleteKind) -> UiAction {
        let Some(active) = self.active.take() else {
            return UiAction::Cancel;
        };
        let Some(surface) = self.surfaces.get(active.surface_id.0) else {
            return UiAction::Cancel;
        };
        let Some(region) = active.state.pixel_rect(
            active.bounds,
            surface.geometry.pixel_width,
            surface.geometry.pixel_height,
        ) else {
            return UiAction::Cancel;
        };
        UiAction::Complete {
            kind,
            surface_id: active.surface_id,
            region,
        }
    }
}

fn take_raw_input(surface: &mut SurfaceUiState, started: Instant) -> egui::RawInput {
    let (logical_w, logical_h) = surface.geometry.logical_size();
    let mut raw_input = surface.raw_input.take();
    raw_input.time = Some(started.elapsed().as_secs_f64());
    raw_input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(logical_w, logical_h)));
    raw_input.viewport_id = surface.viewport_id;
    raw_input.focused = surface.focused;
    raw_input
        .viewports
        .entry(surface.viewport_id)
        .or_default()
        .native_pixels_per_point = Some(surface.geometry.scale_factor);
    raw_input
}

fn register_child_viewport(ctx: &egui::Context, monitor_id: u32) -> ViewportId {
    let id = ViewportId::from_hash_of(monitor_id);
    ctx.on_begin_pass(
        "overlay viewport",
        Arc::new(move |ui| {
            if ui.ctx().viewport_id() == ViewportId::ROOT {
                ui.ctx()
                    .show_viewport_deferred(id, Default::default(), |_, _| {});
            }
        }),
    );
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_redraw_preserves_child_viewport() {
        let ctx = egui::Context::default();
        ctx.set_embed_viewports(false);
        let child = register_child_viewport(&ctx, 2);
        let mut input = egui::RawInput {
            viewport_id: child,
            ..Default::default()
        };
        input.viewports.entry(child).or_default();
        ctx.run_ui(input, |_| {}).drop_without_applying_deltas();
        ctx.run_ui(Default::default(), |_| {})
            .drop_without_applying_deltas();
        assert!(ctx.cumulative_pass_nr_for(child) > 0);
    }
}
