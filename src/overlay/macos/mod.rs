mod metal;
mod window;

use anyhow::{Context, Result};
use egui::CursorIcon;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::NSApplication;
use objc2_foundation::MainThreadMarker;
use objc2_metal::MTLTexture;
use tracing::trace;

use crate::AppEvent;
use crate::capture::{CapturedMonitor, MonitorGeometry};
use crate::overlay::macos::metal::MetalRenderer;
use crate::overlay::macos::window::OverlayWindow;
use crate::overlay::{OverlayBackend, OverlayFrame};
use crate::platform::AppProxy;

struct MacSurface {
    geometry: MonitorGeometry,
    window: Retained<OverlayWindow>,
    screenshot: Retained<ProtocolObject<dyn MTLTexture>>,
}

impl Drop for MacSurface {
    fn drop(&mut self) {
        self.window.close_overlay();
    }
}

pub struct MacOverlay {
    mtm: MainThreadMarker,
    renderer: MetalRenderer,
    proxy: AppProxy<AppEvent>,
    surface: Option<MacSurface>,
}

impl OverlayBackend for MacOverlay {
    type Resources = ();

    fn new(_: &mut Self::Resources, proxy: AppProxy<AppEvent>) -> Result<Self> {
        let mtm = MainThreadMarker::new().context("overlay must open on the main thread")?;
        let renderer = MetalRenderer::new()?;
        trace!("Metal renderer initialized");
        Ok(Self {
            mtm,
            renderer,
            proxy,
            surface: None,
        })
    }

    fn attach(&mut self, monitor: &CapturedMonitor) -> Result<()> {
        let geom = monitor.geometry;
        let screenshot =
            self.renderer
                .upload_screenshot(geom.pixel_width, geom.pixel_height, &monitor.rgba)?;
        trace!(id = geom.id, "screenshot uploaded");
        let window =
            OverlayWindow::new(self.mtm, geom, self.renderer.device(), self.proxy.clone())?;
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
        // Closing a focused pin may have hidden the app.
        NSApplication::sharedApplication(self.mtm).unhideWithoutActivation();
        surface.window.orderFrontRegardless();
        surface.window.makeKeyAndOrderFront(None);
    }

    fn request_redraw(&self) {
        if let Some(surface) = &self.surface {
            surface.window.view().request_redraw();
        }
    }

    fn set_cursor(&mut self, cursor: CursorIcon) {
        if let Some(surface) = &self.surface {
            surface.window.view().set_cursor(cursor);
        }
    }

    fn render(&mut self, mut frame: OverlayFrame) -> Result<()> {
        let Some(surface) = &self.surface else {
            frame.textures_delta.clear();
            return Ok(());
        };
        self.renderer.render(
            surface.window.layer(),
            &surface.screenshot,
            surface.geometry,
            frame,
        )
    }
}
