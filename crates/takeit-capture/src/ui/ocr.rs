use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use egui::emath::RectTransform;
use egui::{Color32, CornerRadius, Pos2, Rect, Ui, Vec2, pos2, vec2};
use takeit_ocr::{NormRect, OcrDocument, TextSelection};
use tracing::{trace, warn};

use crate::PixelRect;
use crate::monitor::CapturedMonitor;

const HIT_PAD_X_PT: f32 = 3.0;
const HIT_PAD_Y_PT: f32 = 2.0;
const COPY_FLASH_SECS: f64 = 0.18;
const COPIED_PILL_SECS: f64 = 0.65;
const EMPTY_PILL_SECS: f64 = 1.2;
const OCR_POLL_INTERVAL: Duration = Duration::from_millis(50);

const SELECTION_RGB: (u8, u8, u8) = (14, 165, 233);
const LINE_TINT_ALPHA: u8 = 28;
const SELECTION_BASE_ALPHA: f32 = 96.0;
const SELECTION_FLASH_ALPHA: f32 = 168.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OcrStatus {
    None,
    Pending,
    Ready,
    Copied,
    NoText,
}

#[derive(Default)]
pub(super) struct OcrOverlay {
    active_region: Option<PixelRect>,
    pending_rx: Option<Receiver<OcrDocument>>,
    doc: Option<OcrDocument>,
    selection: Option<TextSelection>,
    selecting: bool,
    copied_at: Option<f64>,
    empty_pill_until: Option<f64>,
}

impl OcrOverlay {
    pub(super) fn poll(&mut self, ui: &Ui) {
        let Some(rx) = &self.pending_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(doc) => {
                self.pending_rx = None;
                if doc.is_empty() {
                    self.active_region = None;
                    self.doc = None;
                    self.empty_pill_until = Some(ui.input(|i| i.time) + EMPTY_PILL_SECS);
                } else {
                    self.doc = Some(doc);
                    self.empty_pill_until = None;
                }
            }
            Err(TryRecvError::Empty) => {
                ui.request_repaint_after(OCR_POLL_INTERVAL);
            }
            Err(TryRecvError::Disconnected) => {
                self.pending_rx = None;
                self.active_region = None;
            }
        }
    }

    pub(super) fn is_active(&self) -> bool {
        self.pending_rx.is_some() || self.doc.is_some()
    }

    pub(super) fn status(&mut self, ui: &Ui) -> OcrStatus {
        let now = ui.input(|i| i.time);
        if let Some(at) = self.copied_at {
            let remaining = COPIED_PILL_SECS - (now - at);
            if remaining > 0.0 {
                ui.request_repaint_after(Duration::from_secs_f64(remaining));
                return OcrStatus::Copied;
            }
            self.copied_at = None;
        }
        if self.pending_rx.is_some() {
            return OcrStatus::Pending;
        }
        if self.doc.is_some() {
            return OcrStatus::Ready;
        }
        if let Some(until) = self.empty_pill_until {
            let remaining = until - now;
            if remaining > 0.0 {
                ui.request_repaint_after(Duration::from_secs_f64(remaining));
                return OcrStatus::NoText;
            }
            self.empty_pill_until = None;
        }
        OcrStatus::None
    }

    pub(super) fn clear(&mut self) {
        self.active_region = None;
        self.pending_rx = None;
        self.doc = None;
        self.selection = None;
        self.selecting = false;
        self.copied_at = None;
        self.empty_pill_until = None;
    }

    pub(super) fn clear_selection(&mut self) {
        self.selection = None;
        self.selecting = false;
        self.copied_at = None;
    }

    pub(super) fn is_selecting(&self) -> bool {
        self.selecting
    }

    pub(super) fn invalidate_if_changed(&mut self, region: PixelRect) {
        if self.active_region.is_some_and(|active| active != region) {
            self.clear();
        }
    }

    pub(super) fn toggle(&mut self, ui: &Ui, region: PixelRect, captured: &CapturedMonitor) {
        if self.is_active() && self.active_region == Some(region) {
            self.clear();
            ui.request_repaint();
            return;
        }
        self.clear();

        let image = match captured.crop(region) {
            Ok(image) => image,
            Err(err) => {
                warn!("failed to crop selection for OCR: {err:#}");
                return;
            }
        };
        let (tx, rx) = mpsc::channel();
        self.active_region = Some(region);
        self.pending_rx = Some(rx);
        ui.request_repaint();
        thread::spawn(move || {
            let t0 = Instant::now();
            let doc = match takeit_ocr::recognize(image.width, image.height, &image.rgba) {
                Ok(doc) => {
                    trace!(
                        width = image.width,
                        height = image.height,
                        lines = doc.lines.len(),
                        elapsed_ms = t0.elapsed().as_millis(),
                        "OCR completed"
                    );
                    doc
                }
                Err(err) => {
                    warn!("OCR recognition failed: {err:#}");
                    OcrDocument::default()
                }
            };
            let _ = tx.send(doc);
        });
    }

    pub(super) fn hit_test(&self, pos: Pos2, sel_rect: Rect) -> bool {
        let Some(doc) = &self.doc else {
            return false;
        };
        let Some((nx, ny, pad_x, pad_y)) = to_norm(pos, sel_rect) else {
            return false;
        };
        doc.hit_test(nx, ny, pad_x, pad_y)
    }

    /// Double-click selects a word, triple-click a line, and a single click clears the selection.
    pub(super) fn click(&mut self, pos: Pos2, sel_rect: Rect, clicks: u8) {
        self.selection = self.doc.as_ref().zip(to_norm(pos, sel_rect)).and_then(
            |(doc, (nx, ny, pad_x, pad_y))| match clicks {
                2 => doc.word_selection_at(nx, ny, pad_x, pad_y),
                3 => doc.line_selection_at(nx, ny, pad_x, pad_y),
                _ => None,
            },
        );
        self.selecting = false;
        self.copied_at = None;
    }

    pub(super) fn begin_drag(&mut self, pos: Pos2, sel_rect: Rect) -> bool {
        let Some(doc) = &self.doc else {
            return false;
        };
        let Some((nx, ny, pad_x, pad_y)) = to_norm(pos, sel_rect) else {
            return false;
        };
        if !doc.hit_test(nx, ny, pad_x, pad_y) {
            return false;
        }
        let Some(cursor) = doc.cursor_at(nx, ny) else {
            return false;
        };
        self.selection = Some(TextSelection::new(cursor, cursor));
        self.selecting = true;
        self.copied_at = None;
        true
    }

    pub(super) fn update_drag(&mut self, pos: Pos2, sel_rect: Rect) {
        if !self.selecting {
            return;
        }
        let Some(doc) = &self.doc else {
            return;
        };
        let Some((nx, ny, _, _)) = to_norm(pos, sel_rect) else {
            return;
        };
        if let (Some(sel), Some(focus)) = (self.selection.as_mut(), doc.cursor_at(nx, ny)) {
            sel.focus = focus;
        }
    }

    pub(super) fn end_drag(&mut self) {
        self.selecting = false;
        if self.selection.is_some_and(TextSelection::is_empty) {
            self.selection = None;
        }
    }

    pub(super) fn select_all(&mut self) -> bool {
        let Some(doc) = &self.doc else {
            return false;
        };
        self.selection = doc.select_all();
        self.selecting = false;
        self.copied_at = None;
        self.selection.is_some()
    }

    pub(super) fn selected_text(&self) -> Option<String> {
        let doc = self.doc.as_ref()?;
        let sel = self.selection?;
        let text = doc.selected_text(sel);
        (!text.is_empty()).then_some(text)
    }

    pub(super) fn trigger_copy_flash(&mut self, now: f64) {
        self.copied_at = Some(now);
    }

    pub(super) fn draw(&mut self, ui: &Ui, sel_rect: Rect) {
        let Some(doc) = &self.doc else {
            return;
        };
        let (r, g, b) = SELECTION_RGB;
        let tint = Color32::from_rgba_unmultiplied(r, g, b, LINE_TINT_ALPHA);
        let painter = ui.painter();
        for line in &doc.lines {
            painter.rect_filled(from_norm(line.rect, sel_rect), CornerRadius::same(2), tint);
        }

        let Some(sel) = self.selection else {
            return;
        };
        if sel.is_empty() {
            return;
        }

        let now = ui.input(|i| i.time);
        let alpha = match self.copied_at {
            Some(at) if now - at < COPY_FLASH_SECS => {
                let t = (1.0 - (now - at) / COPY_FLASH_SECS) as f32;
                ui.request_repaint();
                SELECTION_BASE_ALPHA + (SELECTION_FLASH_ALPHA - SELECTION_BASE_ALPHA) * t
            }
            _ => SELECTION_BASE_ALPHA,
        };
        let fill = Color32::from_rgba_unmultiplied(r, g, b, alpha.round() as u8);
        for rect in doc.selection_rects(sel) {
            painter.rect_filled(from_norm(rect, sel_rect), CornerRadius::same(2), fill);
        }
    }

    #[cfg(test)]
    pub(super) fn set_doc_for_test(&mut self, region: PixelRect, doc: OcrDocument) {
        self.clear();
        self.active_region = Some(region);
        self.doc = (!doc.is_empty()).then_some(doc);
    }
}

fn norm_to_screen(sel_rect: Rect) -> RectTransform {
    RectTransform::from_to(Rect::from_min_size(Pos2::ZERO, Vec2::splat(1.0)), sel_rect)
}

fn to_norm(pos: Pos2, sel_rect: Rect) -> Option<(f32, f32, f32, f32)> {
    if sel_rect.width() <= 0.0 || sel_rect.height() <= 0.0 {
        return None;
    }
    let from_screen = norm_to_screen(sel_rect).inverse();
    let p = from_screen.transform_pos(pos);
    let pad = vec2(HIT_PAD_X_PT, HIT_PAD_Y_PT) * from_screen.scale();
    Some((p.x, p.y, pad.x, pad.y))
}

fn from_norm(r: NormRect, sel_rect: Rect) -> Rect {
    norm_to_screen(sel_rect)
        .transform_rect(Rect::from_min_size(pos2(r.x, r.y), vec2(r.width, r.height)))
}
