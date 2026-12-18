use std::sync::{Arc, mpsc::Receiver};

use anyhow::{Context, Result, bail};
use tracing::{error, trace};

use crate::capture::CapturedMonitor;
use crate::export::{self, CroppedImage};
use crate::overlay::{OverlayBackend, OverlayEvent, SurfaceId};
use crate::ui::{CompleteKind, OverlayUi, UiAction, UiEffects};

pub enum CaptureOutcome {
    Cancel,
    Copy(CroppedImage),
    Save(CroppedImage),
}

pub struct CaptureSession<B: OverlayBackend> {
    monitors: Vec<CapturedMonitor>,
    backend: B,
    ui: OverlayUi,
    redraw_pending: Vec<bool>,
}

impl<B: OverlayBackend> CaptureSession<B> {
    pub fn open(
        captured: Receiver<Result<CapturedMonitor>>,
        resources: &mut B::Resources,
        on_event: Arc<dyn Fn(SurfaceId, OverlayEvent) + Send + Sync>,
    ) -> Result<Self> {
        let mut backend = B::new(resources, on_event)?;
        let mut monitors = Vec::new();
        for item in captured {
            let monitor = item.context("failed to capture screen")?;
            backend.add_surface(&monitor)?;
            monitors.push(monitor);
        }
        if monitors.is_empty() {
            bail!("no monitors to display overlay");
        }

        let count = monitors.len();
        let mut ui = OverlayUi::new(monitors.iter().map(|m| m.geometry));

        for idx in 0..count {
            let id = SurfaceId(idx);
            if let Some((frame, cursor)) = ui.render_initial(id) {
                backend.set_cursor(id, cursor);
                backend.render(id, frame)?;
            }
        }

        backend.present();
        ui.start_fade_in();
        let mut session = Self {
            monitors,
            backend,
            ui,
            redraw_pending: vec![false; count],
        };
        session.request_redraw_all();
        trace!("overlay opened");
        Ok(session)
    }

    pub fn handle_event(&mut self, id: SurfaceId, event: OverlayEvent) -> Option<CaptureOutcome> {
        if matches!(event, OverlayEvent::RedrawRequested) {
            return self.render_surface(id);
        }
        let effects = self.ui.handle_event(id, event);
        self.apply_effects(effects)
    }

    fn render_surface(&mut self, id: SurfaceId) -> Option<CaptureOutcome> {
        if let Some(pending) = self.redraw_pending.get_mut(id.0) {
            *pending = false;
        }
        let (rendered, effects) = self.ui.render(id);
        if let Some((frame, cursor)) = rendered {
            if !effects.reset_cursors {
                self.backend.set_cursor(id, cursor);
            }
            if let Err(err) = self.backend.render(id, frame) {
                error!("overlay render failed: {err:#}");
            }
        }
        self.apply_effects(effects)
    }

    fn apply_effects(&mut self, effects: UiEffects) -> Option<CaptureOutcome> {
        if let Some((focus_id, force)) = effects.focus {
            self.backend.focus(focus_id, force);
        }
        if effects.reset_cursors {
            self.backend.reset_cursors();
        }
        if let Some(action) = effects.action {
            let outcome = match action {
                UiAction::Cancel => CaptureOutcome::Cancel,
                UiAction::Complete {
                    kind,
                    surface_id,
                    region,
                } => match export::crop(&self.monitors[surface_id.0], region) {
                    Ok(image) => match kind {
                        CompleteKind::Copy => CaptureOutcome::Copy(image),
                        CompleteKind::Save => CaptureOutcome::Save(image),
                    },
                    Err(err) => {
                        error!("failed to crop screenshot: {err:#}");
                        CaptureOutcome::Cancel
                    }
                },
            };
            return Some(outcome);
        }
        if effects.redraw_all {
            self.request_redraw_all();
        } else {
            for redraw_id in effects.redraw {
                self.request_redraw(redraw_id);
            }
        }
        None
    }

    fn request_redraw(&mut self, id: SurfaceId) {
        if let Some(pending) = self.redraw_pending.get_mut(id.0)
            && !*pending
        {
            *pending = true;
            self.backend.request_redraw(id);
        }
    }

    fn request_redraw_all(&mut self) {
        for idx in 0..self.redraw_pending.len() {
            self.request_redraw(SurfaceId(idx));
        }
    }
}
