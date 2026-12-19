mod monitor;
mod overlay;
mod render;
mod ui;

use std::sync::mpsc::Receiver;

use anyhow::{Context, Result};
use egui::{CursorIcon, Event};
use tracing::{error, trace};

use crate::export::{self, CroppedImage};
use ui::{CompleteKind, OverlayUi, UiAction, UiEffects};

pub use monitor::{CapturedMonitor, MonitorGeometry, PixelRect, capture_current};
pub use overlay::{NativeOverlay, OverlayBackend};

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
    /// Render the undimmed screenshot before showing the window to avoid a blank first frame.
    pub fn open(captured: Receiver<Result<CapturedMonitor>>, mut backend: B) -> Result<Self> {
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

    pub fn handle_input(&mut self, event: Event) -> Option<CaptureOutcome> {
        let effects = self.ui.handle_input(event);
        self.apply_effects(effects)
    }

    pub fn render(&mut self) -> Option<CaptureOutcome> {
        // Clear the flag before rendering so animations can request another frame.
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
