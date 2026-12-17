mod renderer;

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use egui::{Color32, CursorIcon, Rect, TextureId, Ui, pos2};
use tracing::trace;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, NamedKey};
use winit::window::{WindowAttributes, WindowId};

use crate::capture::CapturedMonitor;
use crate::overlay::renderer::OverlayRenderer;
use crate::platform;

const DIM_ALPHA: u8 = 96;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayControl {
    Continue,
    Close,
}

pub struct OverlaySession {
    renderer: OverlayRenderer,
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
                .with_visible(false);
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
        renderer.render_all(event_loop, draw_backdrop);
        platform::present_overlay_windows(&windows)?;
        trace!("overlay opened");
        Ok(Self { renderer })
    }

    pub fn handle_window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: &WindowEvent,
    ) -> OverlayControl {
        if !self.renderer.contains(window_id) {
            return OverlayControl::Continue;
        }

        match event {
            WindowEvent::CloseRequested => return OverlayControl::Close,
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed
                    && event.logical_key == Key::Named(NamedKey::Escape) =>
            {
                return OverlayControl::Close;
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Right,
                ..
            } => return OverlayControl::Close,
            WindowEvent::CursorEntered { .. } => {
                self.renderer.focus(window_id, true);
            }
            WindowEvent::CursorMoved { .. } => {
                self.renderer.focus(window_id, false);
            }
            WindowEvent::Resized(size) => {
                self.renderer.resize(window_id, *size);
                self.renderer.request_redraw(window_id);
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                self.renderer.request_redraw(window_id);
            }
            WindowEvent::RedrawRequested => {
                self.renderer.render(window_id, event_loop, draw_backdrop);
                return OverlayControl::Continue;
            }
            _ => {}
        }

        if self.renderer.on_window_event(window_id, event) {
            self.renderer.request_redraw(window_id);
        }
        OverlayControl::Continue
    }
}

fn draw_backdrop(ui: &mut Ui, texture_id: TextureId) {
    let rect = ui.max_rect();
    let painter = ui.painter();
    painter.image(
        texture_id,
        rect,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );
    painter.rect_filled(rect, 0.0, Color32::from_black_alpha(DIM_ALPHA));
    ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
}
