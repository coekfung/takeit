mod metal;
mod window;

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use egui::CursorIcon;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSApplication, NSEvent};
use objc2_foundation::MainThreadMarker;
use objc2_metal::MTLTexture;
use tracing::trace;

use crate::capture::{CapturedMonitor, MonitorGeometry};
use crate::overlay::macos::metal::MetalRenderer;
use crate::overlay::macos::window::MacWindow;
use crate::overlay::{OverlayBackend, OverlayEvent, OverlayFrame, SurfaceId};

struct MacSurface {
    geometry: MonitorGeometry,
    window: MacWindow,
    screenshot: Retained<ProtocolObject<dyn MTLTexture>>,
}

pub struct MacOverlay {
    mtm: MainThreadMarker,
    renderer: MetalRenderer,
    surfaces: Vec<MacSurface>,
}

impl Drop for MacOverlay {
    fn drop(&mut self) {
        for surface in &self.surfaces {
            surface.window.close();
        }
        NSApplication::sharedApplication(self.mtm).hide(None);
    }
}

impl OverlayBackend for MacOverlay {
    fn open(
        monitors: &[CapturedMonitor],
        on_event: Arc<dyn Fn(SurfaceId, OverlayEvent) + Send + Sync>,
    ) -> Result<Self> {
        if monitors.is_empty() {
            bail!("no monitors to display overlay");
        }
        let mtm = MainThreadMarker::new().context("overlay must open on the main thread")?;
        let renderer = MetalRenderer::new()?;

        let mut surfaces = Vec::with_capacity(monitors.len());
        for (idx, monitor) in monitors.iter().enumerate() {
            let geom = monitor.geometry;
            let screenshot =
                renderer.upload_screenshot(geom.pixel_width, geom.pixel_height, &monitor.rgba)?;
            let window = MacWindow::new(
                mtm,
                SurfaceId(idx),
                geom,
                renderer.device(),
                Arc::clone(&on_event),
            )?;
            surfaces.push(MacSurface {
                geometry: geom,
                window,
                screenshot,
            });
        }

        trace!("macOS Metal overlay initialized");
        Ok(Self {
            mtm,
            renderer,
            surfaces,
        })
    }

    fn present(&self) {
        let app = NSApplication::sharedApplication(self.mtm);
        app.unhideWithoutActivation();
        // Cooperative `NSApplication::activate` can be ignored when stealing focus from another
        // app via a global hotkey.
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);

        for surface in &self.surfaces {
            surface.window.window.orderFrontRegardless();
        }

        let cursor = NSEvent::mouseLocation();
        let target = self
            .surfaces
            .iter()
            .find(|s| s.window.window.contains_screen_point(cursor))
            .or_else(|| self.surfaces.first());

        if let Some(surface) = target {
            surface.window.focus(true);
        }
    }

    fn request_redraw(&self, id: SurfaceId) {
        if let Some(surface) = self.surfaces.get(id.0) {
            surface.window.view.emit(OverlayEvent::RedrawRequested);
        }
    }

    fn focus(&self, id: SurfaceId, force: bool) {
        if let Some(surface) = self.surfaces.get(id.0) {
            surface.window.focus(force);
        }
    }

    fn set_cursor(&mut self, id: SurfaceId, cursor: CursorIcon) {
        if let Some(surface) = self.surfaces.get(id.0) {
            surface.window.view.set_cursor(cursor);
        }
    }

    fn reset_cursors(&mut self) {
        for surface in &self.surfaces {
            surface.window.view.set_cursor(CursorIcon::Default);
        }
    }

    fn render(&mut self, id: SurfaceId, mut frame: OverlayFrame) -> Result<()> {
        let Some(surface) = self.surfaces.get(id.0) else {
            frame.textures_delta.clear();
            return Ok(());
        };
        self.renderer.render(
            &surface.window.layer,
            &surface.screenshot,
            surface.geometry,
            frame,
        )
    }
}
