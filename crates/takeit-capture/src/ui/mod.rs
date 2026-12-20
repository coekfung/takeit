mod hud;
mod loupe;
mod selection;

use egui::emath::easing::quadratic_in_out;
use egui::{CursorIcon, Key, Modifiers, Rect, TextureId, Ui};
use tracing::error;

use crate::monitor::CapturedMonitor;
use crate::{CaptureEvent, CapturedImage, PixelRect};
use selection::SelectionState;

const DIM_FADE_SECS: f32 = 0.1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Hidden,
    Active,
    Closing,
}

pub(crate) struct OverlayUi<F> {
    captured: CapturedMonitor,
    screenshot_tex: TextureId,
    phase: Phase,
    selection: SelectionState,
    on_event: Option<F>,
}

impl<F: FnOnce(CaptureEvent)> OverlayUi<F> {
    pub(crate) fn new(captured: CapturedMonitor, screenshot_tex: TextureId, on_event: F) -> Self {
        Self {
            captured,
            screenshot_tex,
            phase: Phase::Hidden,
            selection: SelectionState::default(),
            on_event: Some(on_event),
        }
    }

    pub(crate) fn start_fade_in(&mut self) {
        self.phase = Phase::Active;
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.on_event.is_none()
    }

    pub(crate) fn cancel(&mut self) {
        if let Some(on_event) = self.on_event.take() {
            on_event(CaptureEvent::Cancelled);
        }
    }

    pub(crate) fn update(&mut self, ui: &mut Ui) {
        if self.is_finished() {
            return;
        }
        let bounds = ui.max_rect();

        if self.phase != Phase::Closing && self.handle_shortcuts(ui, bounds) {
            return;
        }

        let opacity = ui.animate_bool_with_time_and_easing(
            ui.make_persistent_id("dim_fade"),
            self.phase == Phase::Active,
            DIM_FADE_SECS,
            quadratic_in_out,
        );

        if self.phase == Phase::Closing {
            if opacity <= 0.0 {
                self.cancel();
                return;
            }
            hud::draw_dim_mask(ui.painter(), bounds, None, opacity);
            ui.set_cursor_icon(CursorIcon::Default);
            return;
        }

        self.draw_hud(ui, opacity);
    }

    fn handle_shortcuts(&mut self, ui: &Ui, bounds: Rect) -> bool {
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.begin_cancel(ui);
            return false;
        }
        if self.selection.has_completed_selection()
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter))
        {
            self.finish_crop(bounds, |image, _| CaptureEvent::Copy(image));
            return true;
        }
        if ui.input(|i| i.pointer.secondary_pressed()) {
            if self.selection.rect().is_some() {
                self.selection = SelectionState::default();
            } else {
                self.begin_cancel(ui);
            }
        }
        false
    }

    fn begin_cancel(&mut self, ui: &Ui) {
        self.phase = Phase::Closing;
        self.selection = SelectionState::default();
        ui.set_cursor_icon(CursorIcon::Default);
        ui.request_repaint();
    }

    fn finish_crop(
        &mut self,
        bounds: Rect,
        build: impl FnOnce(CapturedImage, PixelRect) -> CaptureEvent,
    ) {
        let Some(on_event) = self.on_event.take() else {
            return;
        };
        let event = self
            .selection
            .pixel_rect(
                bounds,
                self.captured.pixel_width,
                self.captured.pixel_height,
            )
            .and_then(|region| match self.captured.crop(region) {
                Ok(image) => Some(build(image, region)),
                Err(err) => {
                    error!("failed to crop screenshot: {err:#}");
                    None
                }
            })
            .unwrap_or(CaptureEvent::Cancelled);
        on_event(event);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use egui::{Event, PointerButton, Pos2, RawInput, ViewportId, pos2, vec2};

    use super::*;

    fn test_monitor(
        pixel_width: u32,
        pixel_height: u32,
        windows: Vec<PixelRect>,
    ) -> CapturedMonitor {
        CapturedMonitor {
            display_id: 1,
            pixel_width,
            pixel_height,
            rgba: vec![0; (pixel_width * pixel_height * 4) as usize],
            windows,
        }
    }

    fn frame_input(time: f64, events: Vec<Event>) -> RawInput {
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
            time: Some(time),
            events,
            ..Default::default()
        }
    }

    #[test]
    fn fade_in_interrupts_smoothly_on_escape_until_cancel() {
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel();
        let mut overlay = OverlayUi::new(
            test_monitor(800, 600, Vec::new()),
            TextureId::User(0),
            move |ev| {
                let _ = tx.send(ev);
            },
        );

        // Initial hidden frame starts transparent.
        ctx.run_ui(frame_input(0.0, vec![]), |ui| overlay.update(ui))
            .drop_without_applying_deltas();
        assert!(!overlay.is_finished());

        // Fade in halfway and verify repaint stays requested.
        overlay.start_fade_in();
        let out = ctx.run_ui(frame_input(0.05, vec![]), |ui| overlay.update(ui));
        assert!(!overlay.is_finished());
        assert!(
            out.viewport_output[&ViewportId::ROOT]
                .repaint_delay
                .is_zero()
        );
        out.drop_without_applying_deltas();

        // Escape mid-fade-in starts fade-out instead of cancelling immediately.
        let escape = Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let out = ctx.run_ui(frame_input(0.06, vec![escape]), |ui| overlay.update(ui));
        assert!(!overlay.is_finished());
        assert!(
            out.viewport_output[&ViewportId::ROOT]
                .repaint_delay
                .is_zero()
        );
        out.drop_without_applying_deltas();

        // Once the remaining fade-out finishes, Cancelled fires.
        ctx.run_ui(frame_input(0.11, vec![]), |ui| overlay.update(ui))
            .drop_without_applying_deltas();
        assert!(matches!(rx.try_recv(), Ok(CaptureEvent::Cancelled)));
    }

    #[test]
    fn clicking_hovered_window_locks_selection_for_copy() {
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel();
        let win = PixelRect {
            x: 100,
            y: 120,
            width: 240,
            height: 180,
        };
        let mut overlay = OverlayUi::new(
            test_monitor(800, 600, vec![win]),
            TextureId::User(0),
            move |ev| {
                let _ = tx.send(ev);
            },
        );
        overlay.start_fade_in();

        let click_pos = pos2(150.0, 160.0);
        ctx.run_ui(
            frame_input(0.0, vec![Event::PointerMoved(click_pos)]),
            |ui| {
                overlay.update(ui);
            },
        )
        .drop_without_applying_deltas();
        assert!(!overlay.selection.has_completed_selection());

        ctx.run_ui(
            frame_input(
                0.02,
                vec![
                    Event::PointerButton {
                        pos: click_pos,
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers: Modifiers::NONE,
                    },
                    Event::PointerButton {
                        pos: click_pos,
                        button: PointerButton::Primary,
                        pressed: false,
                        modifiers: Modifiers::NONE,
                    },
                ],
            ),
            |ui| overlay.update(ui),
        )
        .drop_without_applying_deltas();
        assert!(overlay.selection.has_completed_selection());

        let enter = Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        ctx.run_ui(frame_input(0.05, vec![enter]), |ui| overlay.update(ui))
            .drop_without_applying_deltas();
        match rx.try_recv() {
            Ok(CaptureEvent::Copy(img)) => {
                assert_eq!((img.width, img.height), (win.width, win.height));
            }
            _ => panic!("expected CaptureEvent::Copy matching hovered window"),
        }
    }
}
