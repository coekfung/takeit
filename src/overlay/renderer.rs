use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Arc;

use anyhow::{Context, Result};
use egui::{Rect, TextureId, TexturesDelta, Ui, ViewportId};
use egui_wgpu::wgpu;
use egui_wgpu::winit::Painter;
use egui_wgpu::{RendererOptions, WgpuConfiguration, WgpuSetup};
use tracing::trace;
use winit::dpi::PhysicalSize;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::{CursorIcon, Window, WindowId};

use crate::capture::CapturedMonitor;
use crate::platform;

struct OverlaySurface {
    viewport_id: ViewportId,
    egui_state: egui_winit::State,
    texture_id: TextureId,
    pixel_size: (u32, u32),
    monitor: Option<CapturedMonitor>,
    window: Arc<Window>,
    #[cfg(target_os = "macos")]
    cursor_synced: bool,
}

pub(super) struct OverlayRenderer {
    egui_ctx: egui::Context,
    painter: Painter,
    textures_delta: TexturesDelta,
    surfaces: HashMap<WindowId, OverlaySurface>,
}

impl Drop for OverlayRenderer {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        for surface in self.surfaces.values() {
            surface.window.set_visible(false);
        }
        self.textures_delta.clear();
    }
}

impl OverlayRenderer {
    pub(super) fn new(
        event_loop: &ActiveEventLoop,
        windows: &[Arc<Window>],
        monitors: Vec<CapturedMonitor>,
    ) -> Result<Self> {
        let egui_ctx = egui::Context::default();
        egui_ctx.set_embed_viewports(false);
        let config = WgpuConfiguration {
            wgpu_setup: WgpuSetup::from_display_handle(event_loop.owned_display_handle()),
            ..Default::default()
        };
        let mut painter = pollster::block_on(Painter::new(
            egui_ctx.clone(),
            config,
            cfg!(target_os = "macos"),
            RendererOptions::default(),
        ));

        let mut surfaces = HashMap::with_capacity(windows.len());
        for (idx, (window, monitor)) in windows.iter().cloned().zip(monitors).enumerate() {
            let viewport_id = if idx == 0 {
                ViewportId::ROOT
            } else {
                register_child_viewport(&egui_ctx, monitor.id)
            };
            pollster::block_on(painter.set_window(viewport_id, Some(Arc::clone(&window))))
                .with_context(|| format!("failed to attach overlay window {}", monitor.id))?;

            let egui_state = egui_winit::State::new(
                egui_ctx.clone(),
                viewport_id,
                event_loop,
                Some(window.scale_factor() as f32),
                None,
                painter.max_texture_side(),
            );
            let texture_id = upload_screenshot_texture(&painter, &monitor)?;
            let pixel_size = (monitor.pixel_width, monitor.pixel_height);

            surfaces.insert(
                window.id(),
                OverlaySurface {
                    viewport_id,
                    egui_state,
                    texture_id,
                    pixel_size,
                    monitor: Some(monitor),
                    window,
                    #[cfg(target_os = "macos")]
                    cursor_synced: false,
                },
            );
        }

        trace!("overlay renderer initialized");

        Ok(Self {
            egui_ctx,
            painter,
            textures_delta: TexturesDelta::default(),
            surfaces,
        })
    }

    pub(super) fn contains(&self, window_id: WindowId) -> bool {
        self.surfaces.contains_key(&window_id)
    }

    pub(super) fn pixel_size(&self, window_id: WindowId) -> Option<(u32, u32)> {
        self.surfaces.get(&window_id).map(|s| s.pixel_size)
    }

    pub(super) fn take_monitor(&mut self, window_id: WindowId) -> Option<CapturedMonitor> {
        self.surfaces
            .get_mut(&window_id)
            .and_then(|s| s.monitor.take())
    }

    pub(super) fn focus(&self, window_id: WindowId, force: bool) {
        let Some(surface) = self.surfaces.get(&window_id) else {
            return;
        };
        if force || !surface.window.has_focus() {
            let _ = platform::focus_overlay_window(&surface.window);
        }
    }

    pub(super) fn request_redraw(&self, window_id: WindowId) {
        if let Some(surface) = self.surfaces.get(&window_id) {
            surface.window.request_redraw();
        }
    }

    pub(super) fn request_redraw_all(&self) {
        for surface in self.surfaces.values() {
            surface.window.request_redraw();
        }
    }

    pub(super) fn reset_cursors(&self) {
        for surface in self.surfaces.values() {
            surface.window.set_cursor(CursorIcon::Default);
        }
        #[cfg(target_os = "macos")]
        objc2_app_kit::NSCursor::arrowCursor().set();
    }

    pub(super) fn on_window_event(&mut self, window_id: WindowId, event: &WindowEvent) -> bool {
        let Some(surface) = self.surfaces.get_mut(&window_id) else {
            return false;
        };
        #[cfg(target_os = "macos")]
        match event {
            WindowEvent::Focused(true) if surface.window.has_focus() => {
                surface.cursor_synced = false;
                invalidate_cursor_rects(&surface.window);
                if !surface.egui_state.is_pointer_in_window() {
                    objc2_app_kit::NSCursor::crosshairCursor().set();
                }
            }
            WindowEvent::CursorLeft { .. } => {
                surface.cursor_synced = false;
            }
            _ => {}
        }
        surface
            .egui_state
            .on_window_event(&surface.window, event)
            .repaint
    }

    pub(super) fn resize(&mut self, window_id: WindowId, size: PhysicalSize<u32>) {
        let Some(surface) = self.surfaces.get(&window_id) else {
            return;
        };
        if let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        {
            self.painter
                .on_window_resized(surface.viewport_id, width, height);
        }
    }

    pub(super) fn render_all(
        &mut self,
        event_loop: &ActiveEventLoop,
        mut draw_ui: impl FnMut(&mut Ui, TextureId, (u32, u32)),
    ) {
        let ids: Vec<WindowId> = self.surfaces.keys().copied().collect();
        for id in ids {
            let _ = self.render(id, event_loop, |ui, tex, px| draw_ui(ui, tex, px));
        }
    }

    pub(super) fn render<R>(
        &mut self,
        window_id: WindowId,
        event_loop: &ActiveEventLoop,
        mut draw_ui: impl FnMut(&mut Ui, TextureId, (u32, u32)) -> R,
    ) -> Option<(R, Rect)> {
        let surface = self.surfaces.get_mut(&window_id)?;

        let texture_id = surface.texture_id;
        let pixel_size = surface.pixel_size;
        let raw_input = surface.egui_state.take_egui_input(&surface.window);
        let mut result = None;
        let mut bounds = Rect::NOTHING;
        let full_output = self.egui_ctx.run_ui(raw_input, |ui| {
            bounds = ui.max_rect();
            result = Some(draw_ui(ui, texture_id, pixel_size));
        });

        surface.egui_state.handle_platform_output_with_event_loop(
            &surface.window,
            event_loop,
            full_output.platform_output,
        );

        let needs_repaint = full_output
            .viewport_output
            .get(&surface.viewport_id)
            .is_some_and(|o| o.repaint_delay.is_zero());

        let paint_jobs = self
            .egui_ctx
            .tessellate(full_output.shapes, full_output.pixels_per_point);
        self.textures_delta.append(full_output.textures_delta);
        self.painter.paint_and_update_textures(
            surface.viewport_id,
            full_output.pixels_per_point,
            [0.0, 0.0, 0.0, 1.0],
            &paint_jobs,
            &mut self.textures_delta,
            Vec::new(),
            &surface.window,
        );
        #[cfg(target_os = "macos")]
        if !surface.cursor_synced
            && surface.window.has_focus()
            && surface.egui_state.is_pointer_in_window()
        {
            surface.cursor_synced = true;
            invalidate_cursor_rects(&surface.window);
        }
        if needs_repaint {
            surface.window.request_redraw();
        }

        result.map(|r| (r, bounds))
    }
}

#[cfg(target_os = "macos")]
fn invalidate_cursor_rects(window: &Window) {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    if let Ok(handle) = window.window_handle()
        && let RawWindowHandle::AppKit(appkit) = handle.as_raw()
    {
        let ns_view: &objc2_app_kit::NSView = unsafe { appkit.ns_view.cast().as_ref() };
        if let Some(ns_window) = ns_view.window() {
            ns_window.invalidateCursorRectsForView(ns_view);
        }
    }
}

fn register_child_viewport(ctx: &egui::Context, monitor_id: u32) -> ViewportId {
    let id = ViewportId::from_hash_of(monitor_id);
    // Winit draws each window separately. egui needs the child declared on every root pass.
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

fn upload_screenshot_texture(painter: &Painter, monitor: &CapturedMonitor) -> Result<TextureId> {
    let state = painter
        .render_state()
        .context("overlay GPU render state not initialized")?;
    let size = wgpu::Extent3d {
        width: monitor.pixel_width,
        height: monitor.pixel_height,
        depth_or_array_layers: 1,
    };
    let texture = state.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("takeit-screenshot"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    state.queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &monitor.rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(monitor.pixel_width * 4),
            rows_per_image: Some(monitor.pixel_height),
        },
        size,
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let id = state.renderer.write().register_native_texture(
        &state.device,
        &view,
        wgpu::FilterMode::Nearest,
    );
    Ok(id)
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
