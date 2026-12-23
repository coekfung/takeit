mod monitor;
mod render;
mod ui;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
compile_error!("takeit-capture currently supports macOS and Windows");

use std::mem;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use takeit_egui::EguiFrame;
use takeit_gfx::{Gpu, PixelFormat, TextureDesc};
use takeit_overlay::{
    CursorIcon, EguiInput, NativeGpu, OverlayControl, OverlayEvent, OverlayHandler, OverlayWindow,
    PendingOverlay, RenderTarget,
};
use tracing::{error, trace};

use monitor::CapturedMonitor;
use render::OverlayRenderer;
use ui::OverlayUi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

pub struct CapturedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct PinRequest {
    pub image: CapturedImage,
    pub display_id: u32,
    pub source_size: (u32, u32),
    pub region: PixelRect,
}

/// Terminal outcome of an active capture session.
///
/// The overlay is hidden before this event is emitted; call [`CaptureHost::close`] on the main
/// loop to release the overlay window.
pub enum CaptureEvent {
    Copy(CapturedImage),
    Save(CapturedImage),
    Pin(PinRequest),
    Cancelled,
}

pub struct CaptureHost {
    active: Option<OverlayWindow>,
    #[cfg(target_os = "windows")]
    cache: takeit_gfx::DeviceCache,
}

impl Default for CaptureHost {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureHost {
    pub fn new() -> Self {
        Self {
            active: None,
            #[cfg(target_os = "windows")]
            cache: takeit_gfx::DeviceCache::prewarmed(),
        }
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn preflight_permission(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            if objc2_core_graphics::CGPreflightScreenCaptureAccess() {
                return true;
            }
            objc2_core_graphics::CGRequestScreenCaptureAccess();
            tracing::warn!("screen recording permission not granted");
            false
        }
        #[cfg(target_os = "windows")]
        {
            true
        }
    }

    pub fn start(
        &mut self,
        on_finish: impl FnOnce(CaptureEvent) + 'static,
        on_copy_text: impl FnMut(String) + 'static,
    ) -> Result<()> {
        if self.active.is_some() {
            return Ok(());
        }

        let capture = thread::spawn(monitor::capture_current);
        // Initialize the GPU pipelines while the capture thread reads the screen.
        #[cfg(target_os = "windows")]
        let gpu = NativeGpu::new(&mut self.cache);
        #[cfg(target_os = "macos")]
        let gpu = NativeGpu::new();
        let mut renderer = gpu
            .and_then(OverlayRenderer::new)
            .context("failed to initialize overlay")?;

        let captured = capture
            .join()
            .map_err(|_| anyhow!("capture thread panicked"))?
            .context("failed to capture screen")?;
        let display_id = captured.display_id;

        let screenshot = renderer.gpu_mut().create_texture(
            TextureDesc {
                width: captured.pixel_width,
                height: captured.pixel_height,
                format: PixelFormat::Rgba8Unorm,
            },
            Some(&captured.rgba),
        )?;
        let screenshot_tex = renderer.set_screenshot(screenshot)?;

        let window = open_overlay(captured, renderer, screenshot_tex, on_finish, on_copy_text)?;
        self.active = Some(window);
        trace!(id = display_id, "capture overlay opened");
        Ok(())
    }

    pub fn close(&mut self) {
        self.active = None;
    }
}

/// Render the initial undimmed screenshot before showing the overlay to avoid a blank first frame.
fn open_overlay(
    captured: CapturedMonitor,
    renderer: OverlayRenderer<NativeGpu>,
    screenshot_tex: egui::TextureId,
    on_finish: impl FnOnce(CaptureEvent) + 'static,
    on_copy_text: impl FnMut(String) + 'static,
) -> Result<OverlayWindow> {
    let pending = PendingOverlay::new(captured.display_id, renderer.gpu())?;
    let egui_ctx = egui::Context::default();
    egui_ctx.options_mut(|opt| {
        opt.zoom_with_keyboard = false;
        opt.quit_shortcuts.clear();
        opt.sync_window_theme = false;
    });
    let mut session = SessionHandler {
        renderer,
        egui_ctx: egui_ctx.clone(),
        egui_input: EguiInput::new(pending.logical_size(), pending.scale_factor()),
        ui: OverlayUi::new(captured, screenshot_tex),
        on_finish: Some(on_finish),
        on_copy_text,
    };

    let output = session.egui_ctx.run_ui(session.egui_input.take(), |ui| {
        let _ = session.ui.update(ui);
    });
    let (_, result) = session.render(pending.target(), output, |icon| pending.set_cursor(icon));
    result?;

    session.ui.start_fade_in();
    if let Some((x, y)) = pending.pointer_pos() {
        session
            .egui_input
            .on_event(OverlayEvent::PointerMoved { x, y });
    }
    let overlay = pending.show(session);
    let main_thread = thread::current().id();
    let waker = overlay.waker();
    egui_ctx.set_request_repaint_callback(move |_| {
        if thread::current().id() != main_thread {
            waker.request_redraw();
        }
    });
    overlay.request_redraw();
    Ok(overlay)
}

struct SessionHandler<F, C> {
    renderer: OverlayRenderer<NativeGpu>,
    egui_ctx: egui::Context,
    egui_input: EguiInput,
    ui: OverlayUi,
    on_finish: Option<F>,
    on_copy_text: C,
}

impl<F: FnOnce(CaptureEvent), C: FnMut(String)> SessionHandler<F, C> {
    fn finish(&mut self, ctx: &OverlayControl<'_>, event: CaptureEvent) {
        ctx.close();
        if let Some(on_finish) = self.on_finish.take() {
            on_finish(event);
        }
    }

    fn render(
        &mut self,
        target: &RenderTarget,
        output: egui::FullOutput,
        set_cursor: impl FnOnce(CursorIcon),
    ) -> (Duration, Result<()>) {
        let repaint_delay = output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map_or(Duration::MAX, |o| o.repaint_delay);
        set_cursor(output.platform_output.cursor_icon.into());
        let frame = EguiFrame {
            screen_size: self.egui_input.logical_size(),
            pixels_per_point: output.pixels_per_point,
            primitives: self
                .egui_ctx
                .tessellate(output.shapes, output.pixels_per_point),
            textures_delta: output.textures_delta,
        };
        let result = self.renderer.render(target, frame);
        (repaint_delay, result)
    }
}

impl<F: FnOnce(CaptureEvent), C: FnMut(String)> OverlayHandler for SessionHandler<F, C> {
    fn on_event(&mut self, ctx: &OverlayControl<'_>, event: OverlayEvent) {
        if self.on_finish.is_none() {
            return;
        }
        if !self.egui_input.on_event(event) {
            let cancelled = self.ui.cancel();
            self.finish(ctx, cancelled);
            return;
        }
        ctx.request_redraw();
    }

    fn on_redraw(&mut self, ctx: &OverlayControl<'_>, target: &RenderTarget) {
        if self.on_finish.is_none() {
            return;
        }
        let mut finished = None;
        let mut output = self.egui_ctx.run_ui(self.egui_input.take(), |ui| {
            finished = self.ui.update(ui);
        });
        for command in mem::take(&mut output.platform_output.commands) {
            if let egui::OutputCommand::CopyText(text) = command {
                (self.on_copy_text)(text);
            }
        }
        if let Some(event) = finished {
            output.drop_without_applying_deltas();
            self.finish(ctx, event);
            return;
        }
        let (delay, result) = self.render(target, output, |icon| ctx.set_cursor(icon));
        if let Err(err) = result {
            error!("overlay render failed: {err:#}");
        }
        if delay.is_zero() {
            ctx.request_redraw();
        } else if delay < Duration::MAX {
            ctx.request_redraw_after(delay);
        }
    }
}
