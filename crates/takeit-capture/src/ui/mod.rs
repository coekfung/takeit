mod hud;
mod loupe;
mod ocr;
mod selection;

use egui::emath::easing::quadratic_in_out;
use egui::{CursorIcon, Event, Key, Modifiers, Rect, TextureId, Ui};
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

pub(crate) struct OverlayUi {
    captured: CapturedMonitor,
    screenshot_tex: TextureId,
    phase: Phase,
    selection: SelectionState,
    ocr: OcrOverlay,
}

impl OverlayUi {
    pub(crate) fn new(captured: CapturedMonitor, screenshot_tex: TextureId) -> Self {
        Self {
            captured,
            screenshot_tex,
            phase: Phase::Hidden,
            selection: SelectionState::default(),
            ocr: OcrOverlay::default(),
        }
    }

    pub(crate) fn start_fade_in(&mut self) {
        self.phase = Phase::Active;
    }

    pub(crate) fn cancel(&mut self) -> CaptureEvent {
        self.ocr.clear();
        CaptureEvent::Cancelled
    }

    pub(crate) fn update(&mut self, ui: &mut Ui) -> Option<CaptureEvent> {
        if ui.style().interaction.interact_radius != 0.0 {
            ui.ctx()
                .all_styles_mut(|s| s.interaction.interact_radius = 0.0);
        }
        self.ocr.poll(ui);
        let bounds = ui.max_rect();

        if self.phase != Phase::Closing
            && let Some(event) = self.handle_shortcuts(ui, bounds)
        {
            return Some(event);
        }

        let opacity = ui.animate_bool_with_time_and_easing(
            ui.make_persistent_id("dim_fade"),
            self.phase == Phase::Active,
            DIM_FADE_SECS,
            quadratic_in_out,
        );

        if self.phase == Phase::Closing {
            if opacity <= 0.0 {
                return Some(self.cancel());
            }
            hud::draw_dim_mask(ui.painter(), bounds, None, opacity);
            ui.set_cursor_icon(CursorIcon::Default);
            return None;
        }

        self.draw_hud(ui, opacity)
    }

    fn handle_shortcuts(&mut self, ui: &Ui, bounds: Rect) -> Option<CaptureEvent> {
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            if self.ocr.has_selection() {
                self.ocr.clear_selection();
                ui.request_repaint();
            } else if self.ocr.is_active() {
                self.ocr.clear();
                ui.request_repaint();
            } else {
                self.begin_cancel(ui);
            }
            return None;
        }
        if self.selection.has_completed_selection() {
            if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A)) {
                self.ocr.select_all();
            }
            if consume_copy_event(ui) {
                self.copy_selected_text(ui);
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter))
                && !self.copy_selected_text(ui)
            {
                return Some(self.finish_crop(bounds, |image, _| CaptureEvent::Copy(image)));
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
        None
    }

    fn copy_selected_text(&mut self, ui: &Ui) -> bool {
        let Some(text) = self.ocr.selected_text() else {
            return false;
        };
        ui.copy_text(text);
        self.ocr.trigger_copy_flash(ui);
        true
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
    ) -> CaptureEvent {
        self.ocr.clear();
        self.selection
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
            .unwrap_or(CaptureEvent::Cancelled)
    }
}

fn consume_copy_event(ui: &Ui) -> bool {
    ui.input_mut(|i| {
        if let Some(pos) = i.events.iter().position(|e| matches!(e, Event::Copy)) {
            i.events.remove(pos);
            true
        } else {
            false
        }
    })
}

#[cfg(test)]
mod tests {
    use egui::{OutputCommand, PointerButton, Pos2, RawInput, ViewportId, pos2, vec2};
    use takeit_ocr::{NormRect, OcrDocument, OcrLine};

    use super::ocr::OcrStatus;
    use super::*;

    struct FrameOut {
        event: Option<CaptureEvent>,
        cursor: CursorIcon,
        copied: Vec<String>,
        repaint_now: bool,
    }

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

    fn key_event(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn primary_button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    fn click_events(pos: Pos2) -> Vec<Event> {
        vec![primary_button(pos, true), primary_button(pos, false)]
    }

    fn run_frame(
        ctx: &egui::Context,
        overlay: &mut OverlayUi,
        time: f64,
        events: Vec<Event>,
    ) -> FrameOut {
        let mut event = None;
        let out = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ui| {
                event = overlay.update(ui);
            },
        );
        let cursor = out.platform_output.cursor_icon;
        let copied = out
            .platform_output
            .commands
            .iter()
            .filter_map(|cmd| match cmd {
                OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            })
            .collect();
        let repaint_now = out.viewport_output[&ViewportId::ROOT]
            .repaint_delay
            .is_zero();
        out.drop_without_applying_deltas();
        FrameOut {
            event,
            cursor,
            copied,
            repaint_now,
        }
    }

    fn run_drag(ctx: &egui::Context, overlay: &mut OverlayUi, time: f64, from: Pos2, to: Pos2) {
        for (i, ev) in [
            primary_button(from, true),
            Event::PointerMoved(to),
            primary_button(to, false),
        ]
        .into_iter()
        .enumerate()
        {
            run_frame(ctx, overlay, time + i as f64 * 0.01, vec![ev]);
        }
    }

    fn hello_doc() -> OcrDocument {
        // Place "Hello" across x=[0.1..0.6], y=[0.2..0.4].
        // Inside a 400x200 selection at (100,100), that maps to x=[140..340], y=[140..180].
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
        OcrDocument {
            lines: vec![OcrLine {
                text: "Hello".to_string(),
                rect: line_rect,
                char_rects,
            }],
        }
    }

    #[test]
    fn fade_in_interrupts_smoothly_on_escape_until_cancel() {
        let ctx = egui::Context::default();
        let mut overlay = OverlayUi::new(test_monitor(800, 600, Vec::new()), TextureId::User(0));

        // Initial hidden frame starts transparent.
        assert!(run_frame(&ctx, &mut overlay, 0.0, vec![]).event.is_none());

        // Fade in halfway and verify repaint stays requested.
        overlay.start_fade_in();
        let frame = run_frame(&ctx, &mut overlay, 0.05, vec![]);
        assert!(frame.event.is_none());
        assert!(frame.repaint_now);

        // Escape mid-fade-in starts fade-out instead of cancelling immediately.
        let frame = run_frame(
            &ctx,
            &mut overlay,
            0.06,
            vec![key_event(Key::Escape, Modifiers::NONE)],
        );
        assert!(frame.event.is_none());
        assert!(frame.repaint_now);

        // Once the remaining fade-out finishes, Cancelled fires.
        let frame = run_frame(&ctx, &mut overlay, 0.11, vec![]);
        assert!(matches!(frame.event, Some(CaptureEvent::Cancelled)));
    }

    #[test]
    fn clicking_hovered_window_locks_selection_for_copy() {
        let ctx = egui::Context::default();
        let win = PixelRect {
            x: 100,
            y: 120,
            width: 240,
            height: 180,
        };
        let mut overlay = OverlayUi::new(test_monitor(800, 600, vec![win]), TextureId::User(0));
        overlay.start_fade_in();

        let click_pos = pos2(150.0, 160.0);
        run_frame(
            &ctx,
            &mut overlay,
            0.0,
            vec![Event::PointerMoved(click_pos)],
        );
        assert!(!overlay.selection.has_completed_selection());

        run_frame(&ctx, &mut overlay, 0.02, click_events(click_pos));
        assert!(overlay.selection.has_completed_selection());

        let frame = run_frame(
            &ctx,
            &mut overlay,
            0.05,
            vec![key_event(Key::Enter, Modifiers::NONE)],
        );
        match frame.event {
            Some(CaptureEvent::Copy(img)) => {
                assert_eq!((img.width, img.height), (win.width, win.height));
            }
            _ => panic!("expected CaptureEvent::Copy matching hovered window"),
        }
    }

    #[test]
    fn dragging_over_ocr_text_copies_via_event_copy_and_staged_escape() {
        let ctx = egui::Context::default();
        let win = PixelRect {
            x: 100,
            y: 100,
            width: 400,
            height: 200,
        };
        let sel_rect = Rect::from_min_max(pos2(100.0, 100.0), pos2(500.0, 300.0));
        // Toolbar sits below sel.max with RIGHT_TOP pivot at (500, 308); Copy is the rightmost 34x28 button.
        let copy_btn_pos = pos2(479.0, 326.0);
        let mut overlay = OverlayUi::new(test_monitor(800, 600, vec![win]), TextureId::User(0));
        overlay.start_fade_in();
        overlay.selection.select(sel_rect);
        overlay.ocr.set_doc_for_test(win, hello_doc());

        // Warm up frame so egui registers layers, then hover over text -> I-beam, whitespace -> Default.
        run_frame(&ctx, &mut overlay, 0.0, vec![]);
        assert_eq!(
            run_frame(
                &ctx,
                &mut overlay,
                0.01,
                vec![Event::PointerMoved(pos2(150.0, 160.0))],
            )
            .cursor,
            CursorIcon::Text
        );
        assert_eq!(
            run_frame(
                &ctx,
                &mut overlay,
                0.015,
                vec![Event::PointerMoved(pos2(450.0, 260.0))],
            )
            .cursor,
            CursorIcon::Default
        );

        // Drag across "ell" (x=185 -> x=305), then Event::Copy emits CopyText and keeps overlay open.
        run_drag(
            &ctx,
            &mut overlay,
            0.02,
            pos2(185.0, 160.0),
            pos2(305.0, 160.0),
        );
        let frame = run_frame(&ctx, &mut overlay, 0.05, vec![Event::Copy]);
        assert!(frame.event.is_none());
        assert_eq!(frame.copied, vec!["ell"]);
        assert_eq!(overlay.ocr.status(), OcrStatus::Copied);

        // Cmd/Ctrl+A selects full text; Event::Copy, Enter, and toolbar Copy copy text while keeping overlay open.
        let frame = run_frame(
            &ctx,
            &mut overlay,
            0.08,
            vec![key_event(Key::A, Modifiers::COMMAND), Event::Copy],
        );
        assert!(frame.event.is_none());
        assert_eq!(frame.copied, vec!["Hello"]);

        let frame = run_frame(
            &ctx,
            &mut overlay,
            0.09,
            vec![key_event(Key::Enter, Modifiers::NONE)],
        );
        assert!(frame.event.is_none());
        assert_eq!(frame.copied, vec!["Hello"]);
        assert_eq!(overlay.ocr.status(), OcrStatus::Copied);

        assert_eq!(
            run_frame(
                &ctx,
                &mut overlay,
                0.10,
                vec![Event::PointerMoved(copy_btn_pos)],
            )
            .cursor,
            CursorIcon::PointingHand
        );
        let frame = run_frame(&ctx, &mut overlay, 0.11, click_events(copy_btn_pos));
        assert!(frame.event.is_none());
        assert_eq!(frame.copied, vec!["Hello"]);
        assert_eq!(overlay.ocr.selected_text().as_deref(), Some("Hello"));

        // Clicking whitespace clears text selection without moving crop or dropping OCR doc.
        run_frame(&ctx, &mut overlay, 0.12, click_events(pos2(450.0, 260.0)));
        assert_eq!(overlay.ocr.selected_text(), None);
        assert!(overlay.ocr.is_ready());
        assert_eq!(overlay.selection.rect(), Some(sel_rect));

        // Double-clicking text selects the word.
        for time in [0.14, 0.16] {
            run_frame(&ctx, &mut overlay, time, click_events(pos2(185.0, 160.0)));
        }
        assert_eq!(overlay.ocr.selected_text().as_deref(), Some("Hello"));

        // Staged Esc (1/3): clears text selection, keeps OCR mode active.
        let frame = run_frame(
            &ctx,
            &mut overlay,
            0.20,
            vec![key_event(Key::Escape, Modifiers::NONE)],
        );
        assert!(frame.event.is_none());
        assert_eq!(overlay.ocr.selected_text(), None);
        assert!(overlay.ocr.is_ready());
        assert_eq!(overlay.phase, Phase::Active);

        // Staged Esc (2/3): exits OCR mode, keeps crop selection and overlay active.
        let frame = run_frame(
            &ctx,
            &mut overlay,
            0.22,
            vec![key_event(Key::Escape, Modifiers::NONE)],
        );
        assert!(frame.event.is_none());
        assert!(!overlay.ocr.is_active());
        assert_eq!(overlay.selection.rect(), Some(sel_rect));
        assert_eq!(overlay.phase, Phase::Active);

        // With OCR active and no text selected, toolbar Copy and Enter copy the cropped image.
        overlay.ocr.set_doc_for_test(win, hello_doc());
        assert_eq!(
            run_frame(
                &ctx,
                &mut overlay,
                0.23,
                vec![Event::PointerMoved(copy_btn_pos)],
            )
            .cursor,
            CursorIcon::PointingHand
        );
        let frame = run_frame(&ctx, &mut overlay, 0.24, click_events(copy_btn_pos));
        assert!(frame.copied.is_empty());
        assert!(matches!(
            frame.event,
            Some(CaptureEvent::Copy(img)) if (img.width, img.height) == (400, 200)
        ));

        overlay.ocr.set_doc_for_test(win, hello_doc());
        let frame = run_frame(
            &ctx,
            &mut overlay,
            0.25,
            vec![key_event(Key::Enter, Modifiers::NONE)],
        );
        assert!(frame.copied.is_empty());
        assert!(matches!(
            frame.event,
            Some(CaptureEvent::Copy(img)) if (img.width, img.height) == (400, 200)
        ));

        // Staged Esc (3/3): cancels and closes overlay after fade-out.
        let frame = run_frame(
            &ctx,
            &mut overlay,
            0.26,
            vec![key_event(Key::Escape, Modifiers::NONE)],
        );
        assert!(frame.event.is_none());
        assert_eq!(overlay.phase, Phase::Closing);

        let frame = run_frame(&ctx, &mut overlay, 0.42, vec![]);
        assert!(matches!(frame.event, Some(CaptureEvent::Cancelled)));
    }

    #[test]
    fn zero_deadzone_handle_drag_and_interior_ocr_drag_lock() {
        let ctx = egui::Context::default();
        let win = PixelRect {
            x: 100,
            y: 100,
            width: 400,
            height: 200,
        };
        let sel_rect = Rect::from_min_max(pos2(100.0, 100.0), pos2(500.0, 300.0));
        let mut overlay = OverlayUi::new(test_monitor(800, 600, vec![win]), TextureId::User(0));
        overlay.start_fade_in();
        overlay.selection.select(sel_rect);

        // Narrow 4pt-wide characters ("ab" spanning x=[140..148], y=[140..160]) to test <6pt drag.
        let narrow_doc = OcrDocument {
            lines: vec![OcrLine {
                text: "ab".to_string(),
                rect: NormRect {
                    x: 0.1,
                    y: 0.2,
                    width: 0.02,
                    height: 0.1,
                },
                char_rects: vec![
                    NormRect {
                        x: 0.1,
                        y: 0.2,
                        width: 0.01,
                        height: 0.1,
                    },
                    NormRect {
                        x: 0.11,
                        y: 0.2,
                        width: 0.01,
                        height: 0.1,
                    },
                ],
            }],
        };
        overlay.ocr.set_doc_for_test(win, narrow_doc);

        run_frame(&ctx, &mut overlay, 0.0, vec![]);

        // Dragging inside OCR whitespace stays locked to ocr_surface and never moves the crop box.
        run_drag(
            &ctx,
            &mut overlay,
            0.01,
            pos2(420.0, 250.0),
            pos2(460.0, 260.0),
        );
        assert_eq!(overlay.selection.rect(), Some(sel_rect));

        // 3pt (<6pt) drag across narrow char 'a' (x=141 -> x=144) still selects it with 0pt deadzone.
        run_drag(
            &ctx,
            &mut overlay,
            0.04,
            pos2(141.0, 150.0),
            pos2(144.0, 150.0),
        );
        assert_eq!(overlay.ocr.selected_text().as_deref(), Some("a"));

        // Handle layer overrides ocr_surface at border and resizes with 0pt deadzone (2pt nudge).
        assert_eq!(
            run_frame(
                &ctx,
                &mut overlay,
                0.07,
                vec![Event::PointerMoved(pos2(500.0, 200.0))],
            )
            .cursor,
            CursorIcon::ResizeHorizontal
        );
        run_frame(
            &ctx,
            &mut overlay,
            0.08,
            vec![primary_button(pos2(500.0, 200.0), true)],
        );
        assert!(overlay.selection.show_loupe());
        run_frame(
            &ctx,
            &mut overlay,
            0.09,
            vec![Event::PointerMoved(pos2(502.0, 200.0))],
        );
        run_frame(
            &ctx,
            &mut overlay,
            0.10,
            vec![primary_button(pos2(502.0, 200.0), false)],
        );
        assert_eq!(
            overlay.selection.rect(),
            Some(Rect::from_min_max(pos2(100.0, 100.0), pos2(502.0, 300.0)))
        );
        assert!(!overlay.ocr.is_active());

        // With OCR inactive, selection_body replaces ocr_surface with 0pt-deadzone move (2pt nudge).
        assert_eq!(
            run_frame(
                &ctx,
                &mut overlay,
                0.11,
                vec![Event::PointerMoved(pos2(250.0, 200.0))],
            )
            .cursor,
            CursorIcon::Grab
        );
        assert_eq!(
            run_frame(
                &ctx,
                &mut overlay,
                0.12,
                vec![primary_button(pos2(250.0, 200.0), true)],
            )
            .cursor,
            CursorIcon::Grabbing
        );
        run_frame(
            &ctx,
            &mut overlay,
            0.13,
            vec![Event::PointerMoved(pos2(252.0, 200.0))],
        );
        run_frame(
            &ctx,
            &mut overlay,
            0.14,
            vec![primary_button(pos2(252.0, 200.0), false)],
        );
        assert_eq!(
            overlay.selection.rect(),
            Some(Rect::from_min_max(pos2(102.0, 100.0), pos2(504.0, 300.0)))
        );
    }
}
