mod metal;
mod window;

use std::sync::Arc;

use anyhow::{Context, Result};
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
    on_event: Arc<dyn Fn(SurfaceId, OverlayEvent) + Send + Sync>,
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
    type Resources = ();

    fn new(
        _: &mut Self::Resources,
        on_event: Arc<dyn Fn(SurfaceId, OverlayEvent) + Send + Sync>,
    ) -> Result<Self> {
        let mtm = MainThreadMarker::new().context("overlay must open on the main thread")?;
        let renderer = MetalRenderer::new()?;
        trace!("Metal renderer initialized");
        Ok(Self {
            mtm,
            renderer,
            on_event,
            surfaces: Vec::new(),
        })
    }

    fn add_surface(&mut self, monitor: &CapturedMonitor) -> Result<()> {
        let id = SurfaceId(self.surfaces.len());
        let geom = monitor.geometry;
        let screenshot =
            self.renderer
                .upload_screenshot(geom.pixel_width, geom.pixel_height, &monitor.rgba)?;
        trace!(id = geom.id, "screenshot uploaded");
        let window = MacWindow::new(
            self.mtm,
            id,
            geom,
            self.renderer.device(),
            Arc::clone(&self.on_event),
        )?;
        self.surfaces.push(MacSurface {
            geometry: geom,
            window,
            screenshot,
        });
        trace!(id = geom.id, "macOS overlay surface added");
        Ok(())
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
