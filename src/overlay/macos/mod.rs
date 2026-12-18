mod metal;
mod window;

use std::sync::Arc;

use anyhow::{Context, Result};
use egui::CursorIcon;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::NSApplication;
use objc2_foundation::MainThreadMarker;
use objc2_metal::MTLTexture;
use tracing::trace;

use crate::capture::{CapturedMonitor, MonitorGeometry};
use crate::overlay::macos::metal::MetalRenderer;
use crate::overlay::macos::window::MacWindow;
use crate::overlay::{OverlayBackend, OverlayEvent, OverlayFrame};

struct MacSurface {
    geometry: MonitorGeometry,
    window: MacWindow,
    screenshot: Retained<ProtocolObject<dyn MTLTexture>>,
}

pub struct MacOverlay {
    mtm: MainThreadMarker,
    renderer: MetalRenderer,
    on_event: Arc<dyn Fn(OverlayEvent) + Send + Sync>,
    surface: Option<MacSurface>,
}

impl Drop for MacOverlay {
    fn drop(&mut self) {
        if let Some(surface) = &self.surface {
            surface.window.close();
        }
        NSApplication::sharedApplication(self.mtm).hide(None);
    }
}

impl OverlayBackend for MacOverlay {
    type Resources = ();

    fn new(
        _: &mut Self::Resources,
        on_event: Arc<dyn Fn(OverlayEvent) + Send + Sync>,
    ) -> Result<Self> {
        let mtm = MainThreadMarker::new().context("overlay must open on the main thread")?;
        let renderer = MetalRenderer::new()?;
        trace!("Metal renderer initialized");
        Ok(Self {
            mtm,
            renderer,
            on_event,
            surface: None,
        })
    }

    fn attach(&mut self, monitor: &CapturedMonitor) -> Result<()> {
        let geom = monitor.geometry;
        let screenshot =
            self.renderer
                .upload_screenshot(geom.pixel_width, geom.pixel_height, &monitor.rgba)?;
        trace!(id = geom.id, "screenshot uploaded");
        let window = MacWindow::new(
            self.mtm,
            geom,
            self.renderer.device(),
            Arc::clone(&self.on_event),
        )?;
        self.surface = Some(MacSurface {
            geometry: geom,
            window,
            screenshot,
        });
        trace!(id = geom.id, "macOS overlay surface attached");
        Ok(())
    }

    fn present(&self) {
        let Some(surface) = &self.surface else {
            return;
        };
        let app = NSApplication::sharedApplication(self.mtm);
        app.unhideWithoutActivation();
        // Cooperative `NSApplication::activate` can be ignored when stealing focus from another
        // app via a global hotkey.
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);

        surface.window.window.orderFrontRegardless();
        surface.window.focus();
    }

    fn request_redraw(&self) {
        if let Some(surface) = &self.surface {
            surface.window.view.request_redraw();
        }
    }

    fn set_cursor(&mut self, cursor: CursorIcon) {
        if let Some(surface) = &self.surface {
            surface.window.view.set_cursor(cursor);
        }
    }

    fn render(&mut self, mut frame: OverlayFrame) -> Result<()> {
        let Some(surface) = &self.surface else {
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
