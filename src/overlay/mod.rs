mod fade;
mod renderer;
mod selection;
mod ui;

use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use egui::Rect;
use tracing::trace;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, NamedKey};
use winit::window::{CursorIcon, WindowAttributes, WindowId};

use crate::capture::CapturedMonitor;
use crate::overlay::fade::Fade;
use crate::overlay::renderer::OverlayRenderer;
pub use crate::overlay::selection::PixelRect;
use crate::overlay::selection::SelectionState;
use crate::overlay::ui::ToolbarAction;
use crate::platform;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompleteKind {
    Copy,
    Save,
}

pub enum OverlayAction {
    Continue,
    Cancel,
    Complete {
        kind: CompleteKind,
        monitor: CapturedMonitor,
        region: PixelRect,
    },
}

struct ActiveSelection {
    window_id: WindowId,
    state: SelectionState,
    bounds: Rect,
}

pub struct OverlaySession {
    renderer: OverlayRenderer,
    active: Option<ActiveSelection>,
    fade: Fade,
}

#[cfg(target_os = "macos")]
impl Drop for OverlaySession {
    fn drop(&mut self) {
        if let Some(mtm) = objc2_foundation::MainThreadMarker::new() {
            objc2_app_kit::NSApplication::sharedApplication(mtm).hide(None);
        }
    }
}

impl OverlaySession {
    pub fn open(event_loop: &ActiveEventLoop, monitors: Vec<CapturedMonitor>) -> Result<Self> {
        if monitors.is_empty() {
            bail!("no monitors to display overlay");
        }

        let mut windows = Vec::with_capacity(monitors.len());
        for monitor in &monitors {
            let base = WindowAttributes::default()
                .with_title("TakeIt")
                .with_decorations(false)
                .with_resizable(false)
                .with_visible(false)
                .with_cursor(CursorIcon::Crosshair);
            let attrs = platform::configure_overlay_attributes(
                base,
                monitor.x,
                monitor.y,
                monitor.width,
                monitor.height,
            );
            let window = Arc::new(
                event_loop
                    .create_window(attrs)
                    .with_context(|| format!("failed to create overlay window {}", monitor.id))?,
            );
            platform::configure_overlay_window(
                &window,
                monitor.x,
                monitor.y,
                monitor.width,
                monitor.height,
            )?;
            windows.push(window);
        }

        let mut renderer = OverlayRenderer::new(event_loop, &windows, monitors)?;
        let render_initial = |renderer: &mut OverlayRenderer| {
            renderer.render_all(event_loop, |ui, texture_id, pixel_size| {
                ui::draw_overlay(
                    ui,
                    texture_id,
                    pixel_size,
                    0.0,
                    Some(&mut SelectionState::default()),
                );
            });
        };
        if cfg!(target_os = "macos") {
            // macOS wgpu skips hidden windows as Occluded; show transparent windows first.
            platform::present_overlay_windows(&windows)?;
            render_initial(&mut renderer);
        } else {
            render_initial(&mut renderer);
            platform::present_overlay_windows(&windows)?;
        }
        renderer.request_redraw_all();
        trace!("overlay opened");
        Ok(Self {
            renderer,
            active: None,
            fade: Fade::start_in(Instant::now()),
        })
    }

    pub fn handle_window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: &WindowEvent,
    ) -> OverlayAction {
        if !self.renderer.contains(window_id) {
            return OverlayAction::Continue;
        }

        if self.fade.is_closing() {
            match event {
                WindowEvent::CloseRequested => return OverlayAction::Cancel,
                WindowEvent::Resized(size) => {
                    self.renderer.resize(window_id, *size);
                    self.renderer.request_redraw(window_id);
                }
                WindowEvent::ScaleFactorChanged { .. } => {
                    self.renderer.request_redraw(window_id);
                }
                WindowEvent::RedrawRequested => {
                    return self.render_window(event_loop, window_id);
                }
                _ => {}
            }
            return OverlayAction::Continue;
        }

        match event {
            WindowEvent::CloseRequested => return OverlayAction::Cancel,
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                match event.logical_key {
                    Key::Named(NamedKey::Escape) => return self.begin_cancel(),
                    Key::Named(NamedKey::Enter)
                        if self
                            .active
                            .as_ref()
                            .is_some_and(|a| a.state.has_completed_selection()) =>
                    {
                        return self.complete(CompleteKind::Copy);
                    }
                    _ => {}
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Right,
                ..
            } => {
                if let Some(active) = self.active.take() {
                    self.renderer.request_redraw(active.window_id);
                    return OverlayAction::Continue;
                }
                return self.begin_cancel();
            }
            WindowEvent::CursorEntered { .. } => {
                if !self.is_dragging() {
                    self.renderer.focus(window_id, true);
                }
            }
            WindowEvent::CursorMoved { .. } => {
                if !self.is_dragging() {
                    self.renderer.focus(window_id, false);
                }
            }
            WindowEvent::CursorLeft { .. } if self.is_dragging_window(window_id) => {
                return OverlayAction::Continue;
            }
            WindowEvent::Resized(size) => {
                self.renderer.resize(window_id, *size);
                self.renderer.request_redraw(window_id);
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                self.renderer.request_redraw(window_id);
            }
            WindowEvent::RedrawRequested => {
                return self.render_window(event_loop, window_id);
            }
            _ => {}
        }

        if self.renderer.on_window_event(window_id, event) {
            self.renderer.request_redraw(window_id);
        }
        OverlayAction::Continue
    }

    fn is_dragging(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.state.is_dragging())
    }

    fn is_dragging_window(&self, window_id: WindowId) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| a.window_id == window_id && a.state.is_dragging())
    }

    fn begin_cancel(&mut self) -> OverlayAction {
        if self.fade.is_closing() {
            return OverlayAction::Continue;
        }
        if !self.fade.start_out(Instant::now()) {
            return OverlayAction::Cancel;
        }
        self.active = None;
        self.renderer.reset_cursors();
        self.renderer.request_redraw_all();
        OverlayAction::Continue
    }

    fn render_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
    ) -> OverlayAction {
        let dim_opacity = self.fade.sample(Instant::now());
        if self.fade.is_closing() {
            if dim_opacity <= 0.0 {
                return OverlayAction::Cancel;
            }
            self.renderer
                .render(window_id, event_loop, |ui, texture_id, pixel_size| {
                    ui::draw_overlay(ui, texture_id, pixel_size, dim_opacity, None)
                });
            self.renderer.request_redraw(window_id);
            return OverlayAction::Continue;
        }

        let mut state = self
            .active
            .take_if(|a| a.window_id == window_id)
            .map(|a| a.state)
            .unwrap_or_default();

        let Some((action, bounds)) =
            self.renderer
                .render(window_id, event_loop, |ui, texture_id, pixel_size| {
                    ui::draw_overlay(ui, texture_id, pixel_size, dim_opacity, Some(&mut state))
                })
        else {
            return OverlayAction::Continue;
        };

        if state.rect().is_some() {
            if let Some(prev) = self.active.take() {
                self.renderer.request_redraw(prev.window_id);
            }
            self.active = Some(ActiveSelection {
                window_id,
                state,
                bounds,
            });
        }

        let outcome = match action {
            None => OverlayAction::Continue,
            Some(ToolbarAction::Cancel) => self.begin_cancel(),
            Some(ToolbarAction::Copy) => self.complete(CompleteKind::Copy),
            Some(ToolbarAction::Save) => self.complete(CompleteKind::Save),
        };
        if matches!(outcome, OverlayAction::Continue) && self.fade.is_animating() {
            self.renderer.request_redraw(window_id);
        }
        outcome
    }

    fn complete(&mut self, kind: CompleteKind) -> OverlayAction {
        let Some(active) = self.active.take() else {
            return OverlayAction::Cancel;
        };
        let Some((pixel_width, pixel_height)) = self.renderer.pixel_size(active.window_id) else {
            return OverlayAction::Cancel;
        };
        let Some(region) = active
            .state
            .pixel_rect(active.bounds, pixel_width, pixel_height)
        else {
            return OverlayAction::Cancel;
        };
        let Some(monitor) = self.renderer.take_monitor(active.window_id) else {
            return OverlayAction::Cancel;
        };
        OverlayAction::Complete {
            kind,
            monitor,
            region,
        }
    }
}
