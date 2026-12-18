use std::sync::{Arc, mpsc::Receiver};

use anyhow::{Context, Result};
use egui::CursorIcon;
use tracing::{error, trace};

use crate::capture::{CapturedMonitor, MonitorGeometry, PixelRect};
use crate::export::{self, CroppedImage};
use crate::overlay::{OverlayBackend, OverlayEvent};
use crate::ui::{CompleteKind, OverlayUi, UiAction, UiEffects};

pub enum CaptureOutcome {
    Cancel,
    Copy(CroppedImage),
    Save(CroppedImage),
    Pin {
        image: CroppedImage,
        monitor: MonitorGeometry,
        region: PixelRect,
    },
}

pub struct CaptureSession<B: OverlayBackend> {
    monitor: CapturedMonitor,
    backend: B,
    ui: OverlayUi,
    redraw_pending: bool,
}

impl<B: OverlayBackend> CaptureSession<B> {
    pub fn open(
        captured: Receiver<Result<CapturedMonitor>>,
        resources: &mut B::Resources,
        on_event: Arc<dyn Fn(OverlayEvent) + Send + Sync>,
    ) -> Result<Self> {
        let mut backend = B::new(resources, on_event)?;
        let monitor = captured
            .recv()
            .context("capture thread exited without producing a monitor")?
            .context("failed to capture screen")?;
        backend.attach(&monitor)?;

        let mut ui = OverlayUi::new(monitor.geometry);
        let (frame, cursor) = ui.render_initial();
        backend.set_cursor(cursor);
        backend.render(frame)?;

        backend.present();
        ui.start_fade_in();
        let mut session = Self {
            monitor,
            backend,
            ui,
            redraw_pending: false,
        };
        session.request_redraw();
        trace!("overlay opened");
        Ok(session)
    }

    pub fn handle_event(&mut self, event: OverlayEvent) -> Option<CaptureOutcome> {
        if matches!(event, OverlayEvent::RedrawRequested) {
            return self.render();
        }
        let effects = self.ui.handle_event(event);
        self.apply_effects(effects)
    }

    fn render(&mut self) -> Option<CaptureOutcome> {
        self.redraw_pending = false;
        let (rendered, effects) = self.ui.render();
        if let Some((frame, cursor)) = rendered {
            if !effects.reset_cursor {
                self.backend.set_cursor(cursor);
            }
            if let Err(err) = self.backend.render(frame) {
                error!("overlay render failed: {err:#}");
            }
        }
        self.apply_effects(effects)
    }

    fn apply_effects(&mut self, effects: UiEffects) -> Option<CaptureOutcome> {
        if effects.reset_cursor {
            self.backend.set_cursor(CursorIcon::Default);
        }
        if let Some(action) = effects.action {
            let outcome = match action {
                UiAction::Cancel => CaptureOutcome::Cancel,
                UiAction::Complete { kind, region } => match export::crop(&self.monitor, region) {
                    Ok(image) => match kind {
                        CompleteKind::Copy => CaptureOutcome::Copy(image),
                        CompleteKind::Save => CaptureOutcome::Save(image),
                        CompleteKind::Pin => CaptureOutcome::Pin {
                            image,
                            monitor: self.monitor.geometry,
                            region,
                        },
                    },
                    Err(err) => {
                        error!("failed to crop screenshot: {err:#}");
                        CaptureOutcome::Cancel
                    }
                },
            };
            return Some(outcome);
        }
        if effects.redraw {
            self.request_redraw();
        }
        None
    }

    fn request_redraw(&mut self) {
        if !self.redraw_pending {
            self.redraw_pending = true;
            self.backend.request_redraw();
        }
    }
}
