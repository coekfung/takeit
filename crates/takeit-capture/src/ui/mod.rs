mod hud;
mod loupe;
mod ocr;
mod selection;

use egui::emath::easing::quadratic_in_out;
use egui::{CursorIcon, Key, Modifiers, Rect, TextureId, Ui};
use tracing::error;

use crate::monitor::CapturedMonitor;
use crate::{CaptureEvent, CapturedImage, PixelRect};
use ocr::OcrOverlay;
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
    ocr: OcrOverlay,
    on_event: Option<F>,
}

impl<F: FnMut(CaptureEvent)> OverlayUi<F> {
    pub(crate) fn new(captured: CapturedMonitor, screenshot_tex: TextureId, on_event: F) -> Self {
        Self {
            captured,
            screenshot_tex,
            phase: Phase::Hidden,
            selection: SelectionState::default(),
            ocr: OcrOverlay::default(),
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
        self.ocr.clear();
        if let Some(mut on_event) = self.on_event.take() {
            on_event(CaptureEvent::Cancelled);
        }
    }

    fn emit(&mut self, event: CaptureEvent) {
        if let Some(on_event) = self.on_event.as_mut() {
            on_event(event);
        }
    }

    pub(crate) fn update(&mut self, ui: &mut Ui) {
        if self.is_finished() {
            return;
        }
        self.ocr.poll(ui);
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
        if self.selection.has_completed_selection() {
            if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A)) {
                self.ocr.select_all();
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::C))
                && let Some(text) = self.ocr.selected_text()
            {
                self.emit(CaptureEvent::CopyText(text));
                self.ocr.trigger_copy_flash(ui.input(|i| i.time));
                ui.request_repaint();
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
                self.finish_crop(bounds, |image, _| CaptureEvent::Copy(image));
                return true;
            }
        }
        if ui.input(|i| i.pointer.secondary_pressed()) {
            if self.selection.rect().is_some() {
                self.selection = SelectionState::default();
                self.ocr.clear();
            } else {
                self.begin_cancel(ui);
            }
        }
        false
    }

    fn begin_cancel(&mut self, ui: &Ui) {
        self.phase = Phase::Closing;
        self.selection = SelectionState::default();
        self.ocr.clear();
        ui.set_cursor_icon(CursorIcon::Default);
        ui.request_repaint();
    }

    fn finish_crop(
        &mut self,
        bounds: Rect,
        build: impl FnOnce(CapturedImage, PixelRect) -> CaptureEvent,
    ) {
        self.ocr.clear();
        let Some(mut on_event) = self.on_event.take() else {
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

    #[test]
    fn dragging_over_ocr_text_copies_without_closing_until_escape() {
        use takeit_ocr::{NormRect, OcrDocument, OcrLine};

        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel();
        let win = PixelRect {
            x: 100,
            y: 100,
            width: 400,
            height: 200,
        };
        let mut overlay = OverlayUi::new(
            test_monitor(800, 600, vec![win]),
            TextureId::User(0),
            move |ev| {
                let _ = tx.send(ev);
            },
        );
        overlay.start_fade_in();
        overlay
            .selection
            .select(Rect::from_min_max(pos2(100.0, 100.0), pos2(500.0, 300.0)));

        // Place "Hello" across x=[0.1..0.6], y=[0.2..0.4] -> logical x=[140..340], y=[140..180].
        let line_rect = NormRect {
            x: 0.1,
            y: 0.2,
            width: 0.5,
            height: 0.2,
        };
        let char_rects = (0..5)
            .map(|i| NormRect {
                x: 0.1 + 0.1 * i as f32,
                y: 0.2,
                width: 0.1,
                height: 0.2,
            })
            .collect();
        overlay.ocr.set_doc_for_test(
            win,
            OcrDocument {
                lines: vec![OcrLine {
                    text: "Hello".to_string(),
                    rect: line_rect,
                    char_rects,
                }],
            },
        );

        // Warm up frame so egui registers the canvas layer, then hover over text -> I-beam cursor.
        ctx.run_ui(frame_input(0.0, vec![]), |ui| overlay.update(ui))
            .drop_without_applying_deltas();
        let out = ctx.run_ui(
            frame_input(0.01, vec![Event::PointerMoved(pos2(150.0, 160.0))]),
            |ui| overlay.update(ui),
        );
        let cursor = out.platform_output.cursor_icon;
        out.drop_without_applying_deltas();
        assert_eq!(cursor, CursorIcon::Text);

        // Drag across "ell" (x=185 -> x=305).
        ctx.run_ui(
            frame_input(
                0.02,
                vec![Event::PointerButton {
                    pos: pos2(185.0, 160.0),
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                }],
            ),
            |ui| overlay.update(ui),
        )
        .drop_without_applying_deltas();
        ctx.run_ui(
            frame_input(0.03, vec![Event::PointerMoved(pos2(305.0, 160.0))]),
            |ui| overlay.update(ui),
        )
        .drop_without_applying_deltas();
        ctx.run_ui(
            frame_input(
                0.04,
                vec![Event::PointerButton {
                    pos: pos2(305.0, 160.0),
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                }],
            ),
            |ui| overlay.update(ui),
        )
        .drop_without_applying_deltas();

        // Cmd/Ctrl+C copies text and keeps overlay active.
        let copy = Event::Key {
            key: Key::C,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        };
        ctx.run_ui(frame_input(0.05, vec![copy]), |ui| overlay.update(ui))
            .drop_without_applying_deltas();
        assert!(!overlay.is_finished());
        match rx.try_recv() {
            Ok(CaptureEvent::CopyText(text)) => assert_eq!(text, "ell"),
            _ => panic!("expected CaptureEvent::CopyText"),
        }

        // Cmd/Ctrl+A selects full text, Cmd/Ctrl+C copies all.
        let select_all = Event::Key {
            key: Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        };
        let copy_all = Event::Key {
            key: Key::C,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        };
        ctx.run_ui(frame_input(0.08, vec![select_all, copy_all]), |ui| {
            overlay.update(ui)
        })
        .drop_without_applying_deltas();
        assert!(!overlay.is_finished());
        match rx.try_recv() {
            Ok(CaptureEvent::CopyText(text)) => assert_eq!(text, "Hello"),
            _ => panic!("expected full text copy after Cmd/Ctrl+A"),
        }

        // Clicking empty area clears text selection without moving selection or dropping OCR doc.
        ctx.run_ui(
            frame_input(
                0.12,
                vec![
                    Event::PointerButton {
                        pos: pos2(450.0, 260.0),
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers: Modifiers::NONE,
                    },
                    Event::PointerButton {
                        pos: pos2(450.0, 260.0),
                        button: PointerButton::Primary,
                        pressed: false,
                        modifiers: Modifiers::NONE,
                    },
                ],
            ),
            |ui| overlay.update(ui),
        )
        .drop_without_applying_deltas();
        assert_eq!(overlay.ocr.selected_text(), None);
        assert_eq!(
            overlay.selection.rect(),
            Some(Rect::from_min_max(pos2(100.0, 100.0), pos2(500.0, 300.0)))
        );

        // Double-clicking text selects the word.
        for time in [0.14, 0.16] {
            ctx.run_ui(
                frame_input(
                    time,
                    vec![
                        Event::PointerButton {
                            pos: pos2(185.0, 160.0),
                            button: PointerButton::Primary,
                            pressed: true,
                            modifiers: Modifiers::NONE,
                        },
                        Event::PointerButton {
                            pos: pos2(185.0, 160.0),
                            button: PointerButton::Primary,
                            pressed: false,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                ),
                |ui| overlay.update(ui),
            )
            .drop_without_applying_deltas();
        }
        assert_eq!(overlay.ocr.selected_text().as_deref(), Some("Hello"));

        // Escape fades out and emits Cancelled.
        let escape = Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        ctx.run_ui(frame_input(0.20, vec![escape]), |ui| overlay.update(ui))
            .drop_without_applying_deltas();
        ctx.run_ui(frame_input(0.35, vec![]), |ui| overlay.update(ui))
            .drop_without_applying_deltas();
        assert!(matches!(rx.try_recv(), Ok(CaptureEvent::Cancelled)));
    }
}
