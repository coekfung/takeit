mod d3d11;
mod window;

use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use anyhow::Result;
use egui::CursorIcon;
use tracing::trace;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Dxgi::IDXGIOutput;

use crate::capture::{CapturedMonitor, MonitorGeometry};
use crate::overlay::windows::d3d11::{D3d11Renderer, D3d11Target};
use crate::overlay::windows::window::WinWindow;
use crate::overlay::{OverlayBackend, OverlayEvent, OverlayFrame};

struct VsyncState {
    armed: bool,
    stopped: bool,
}

struct VsyncPacer {
    state: Arc<(Mutex<VsyncState>, Condvar)>,
}

impl VsyncPacer {
    fn new(output: Option<IDXGIOutput>, on_event: Arc<dyn Fn(OverlayEvent) + Send + Sync>) -> Self {
        let state = Arc::new((
            Mutex::new(VsyncState {
                armed: false,
                stopped: false,
            }),
            Condvar::new(),
        ));
        let worker_state = Arc::clone(&state);
        thread::spawn(move || {
            let (lock, cvar) = &*worker_state;
            loop {
                {
                    let mut st = lock.lock().expect("vsync mutex poisoned");
                    while !st.armed && !st.stopped {
                        st = cvar.wait(st).expect("vsync mutex poisoned");
                    }
                    if st.stopped {
                        return;
                    }
                }
                let waited = match &output {
                    Some(out) => unsafe { out.WaitForVBlank() }.is_ok(),
                    None => false,
                };
                if !waited {
                    let _ = unsafe { DwmFlush() };
                }
                {
                    let mut st = lock.lock().expect("vsync mutex poisoned");
                    if st.stopped {
                        return;
                    }
                    st.armed = false;
                }
                on_event(OverlayEvent::RedrawRequested);
            }
        });
        Self { state }
    }

    fn request_redraw(&self) {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().expect("vsync mutex poisoned");
        if !st.armed && !st.stopped {
            st.armed = true;
            cvar.notify_one();
        }
    }
}

impl Drop for VsyncPacer {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().expect("vsync mutex poisoned");
        st.stopped = true;
        cvar.notify_one();
    }
}

struct WinSurface {
    geometry: MonitorGeometry,
    pacer: VsyncPacer,
    target: D3d11Target,
    window: WinWindow,
}

pub struct WinOverlay {
    on_event: Arc<dyn Fn(OverlayEvent) + Send + Sync>,
    surface: Option<WinSurface>,
    // Drop the surface target before the renderer commits its removal.
    renderer: D3d11Renderer,
}

impl Drop for WinOverlay {
    fn drop(&mut self) {
        if let Some(surface) = &self.surface {
            surface.window.set_visible(false);
        }
    }
}

impl OverlayBackend for WinOverlay {
    type Resources = d3d11::DeviceCache;

    fn new(
        resources: &mut Self::Resources,
        on_event: Arc<dyn Fn(OverlayEvent) + Send + Sync>,
    ) -> Result<Self> {
        Ok(Self {
            on_event,
            surface: None,
            renderer: D3d11Renderer::new(resources)?,
        })
    }

    fn attach(&mut self, monitor: &CapturedMonitor) -> Result<()> {
        let geom = monitor.geometry;
        let window = WinWindow::new(geom, Arc::clone(&self.on_event))?;
        let target = self.renderer.create_target(
            window.hwnd(),
            geom.pixel_width,
            geom.pixel_height,
            &monitor.rgba,
        )?;
        let output = self.renderer.find_output(geom);
        let pacer = VsyncPacer::new(output, Arc::clone(&self.on_event));
        self.surface = Some(WinSurface {
            geometry: geom,
            pacer,
            target,
            window,
        });
        trace!(id = geom.id, "Windows overlay surface attached");
        Ok(())
    }

    fn present(&self) {
        if let Some(surface) = &self.surface {
            surface.window.set_visible(true);
            surface.window.focus();
        }
    }

    fn request_redraw(&self) {
        if let Some(surface) = &self.surface {
            surface.pacer.request_redraw();
        }
    }

    fn set_cursor(&mut self, cursor: CursorIcon) {
        if let Some(surface) = &mut self.surface {
            surface.window.set_cursor(cursor);
        }
    }

    fn render(&mut self, mut frame: OverlayFrame) -> Result<()> {
        let Some(surface) = &self.surface else {
            frame.textures_delta.clear();
            return Ok(());
        };
        self.renderer
            .render(&surface.target, surface.geometry, frame)
    }
}
