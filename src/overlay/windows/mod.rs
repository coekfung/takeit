mod d3d11;
mod window;

use std::sync::Arc;

use anyhow::Result;
use egui::CursorIcon;
use tracing::trace;

use crate::capture::{CapturedMonitor, MonitorGeometry};
use crate::overlay::windows::d3d11::{D3d11Renderer, D3d11Target};
use crate::overlay::windows::window::WinWindow;
use crate::overlay::{OverlayBackend, OverlayEvent, OverlayFrame, SurfaceId};

struct WinSurface {
    geometry: MonitorGeometry,
    window: WinWindow,
    target: D3d11Target,
}

pub struct WinOverlay {
    renderer: D3d11Renderer,
    on_event: Arc<dyn Fn(SurfaceId, OverlayEvent) + Send + Sync>,
    surfaces: Vec<WinSurface>,
}

impl Drop for WinOverlay {
    fn drop(&mut self) {
        for surface in &self.surfaces {
            surface.window.set_visible(false);
        }
    }
}

impl OverlayBackend for WinOverlay {
    fn new(on_event: Arc<dyn Fn(SurfaceId, OverlayEvent) + Send + Sync>) -> Result<Self> {
        let renderer = D3d11Renderer::new()?;
        trace!("D3D11 renderer initialized");
        Ok(Self {
            renderer,
            on_event,
            surfaces: Vec::new(),
        })
    }

    fn add_surface(&mut self, monitor: &CapturedMonitor) -> Result<()> {
        let id = SurfaceId(self.surfaces.len());
        let geom = monitor.geometry;
        let window = WinWindow::new(id, geom, Arc::clone(&self.on_event))?;
        let target = self.renderer.create_target(
            window.hwnd(),
            geom.pixel_width,
            geom.pixel_height,
            &monitor.rgba,
        )?;
        self.surfaces.push(WinSurface {
            geometry: geom,
            window,
            target,
        });
        trace!(id = geom.id, "Windows overlay surface added");
        Ok(())
    }

    fn present(&self) {
        for surface in &self.surfaces {
            surface.window.set_visible(true);
        }
        if let Some(first) = self.surfaces.first() {
            first.window.focus(true);
        }
    }

    fn request_redraw(&self, id: SurfaceId) {
        if let Some(surface) = self.surfaces.get(id.0) {
            surface.window.request_redraw();
        }
    }

    fn focus(&self, id: SurfaceId, force: bool) {
        if let Some(surface) = self.surfaces.get(id.0) {
            surface.window.focus(force);
        }
    }

    fn set_cursor(&mut self, id: SurfaceId, cursor: CursorIcon) {
        if let Some(surface) = self.surfaces.get_mut(id.0) {
            surface.window.set_cursor(cursor);
        }
    }

    fn reset_cursors(&mut self) {
        for surface in &mut self.surfaces {
            surface.window.set_cursor(CursorIcon::Default);
        }
    }

    fn render(&mut self, id: SurfaceId, mut frame: OverlayFrame) -> Result<()> {
        let Some(surface) = self.surfaces.get(id.0) else {
            frame.textures_delta.clear();
            return Ok(());
        };
        self.renderer
            .render(&surface.target, surface.geometry, frame)
    }
}
