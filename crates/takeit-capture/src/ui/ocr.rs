use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use egui::{Color32, CornerRadius, Pos2, Rect, Ui, vec2};
use takeit_ocr::{NormRect, OcrDocument, TextSelection};
use tracing::{trace, warn};

use crate::PixelRect;
use crate::monitor::CapturedMonitor;

const HIT_PAD_X_PT: f32 = 3.0;
const HIT_PAD_Y_PT: f32 = 2.0;
const COPY_FLASH_SECS: f64 = 0.18;
const COPIED_PILL_SECS: f64 = 0.65;
const NOTICE_PILL_SECS: f64 = 1.2;

const SELECTION_RGB: (u8, u8, u8) = (14, 165, 233);
const LINE_TINT_ALPHA: u8 = 28;
const LINE_HOVER_TINT_ALPHA: u8 = 52;
const SELECTION_BASE_ALPHA: f32 = 96.0;
const SELECTION_FLASH_ALPHA: f32 = 168.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OcrStatus {
    None,
    Pending,
    Ready,
    Copied,
    NoText,
    Failed,
}

#[derive(Default)]
pub(super) enum OcrOverlay {
    #[default]
    Idle,
    Pending {
        region: PixelRect,
        rx: Receiver<Option<OcrDocument>>,
    },
    Ready {
        region: PixelRect,
        doc: OcrDocument,
        selection: Option<TextSelection>,
        selecting: bool,
        copied_at: Option<f64>,
    },
    Notice {
        region: PixelRect,
        failed: bool,
        until: f64,
    },
}

impl OcrOverlay {
    fn region(&self) -> Option<PixelRect> {
        match *self {
            Self::Idle => None,
            Self::Pending { region, .. }
            | Self::Ready { region, .. }
            | Self::Notice { region, .. } => Some(region),
        }
    }

    pub(super) fn poll(&mut self, ui: &Ui) {
        let now = ui.input(|i| i.time);
        if let Self::Pending { region, rx } = self {
            let region = *region;
            match rx.try_recv() {
                Ok(Some(doc)) => {
                    *self = if doc.is_empty() {
                        Self::Notice {
                            region,
                            failed: false,
                            until: now + NOTICE_PILL_SECS,
                        }
                    } else {
                        Self::Ready {
                            region,
                            doc,
                            selection: None,
                            selecting: false,
                            copied_at: None,
                        }
                    };
                }
                Ok(None) => {
                    *self = Self::Notice {
                        region,
                        failed: true,
                        until: now + NOTICE_PILL_SECS,
                    };
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    warn!("OCR worker thread disconnected");
                    *self = Self::Notice {
                        region,
                        failed: true,
                        until: now + NOTICE_PILL_SECS,
                    };
                }
            }
        }

        match self {
            Self::Ready { copied_at, .. } => {
                if let Some(at) = *copied_at {
                    let remaining = COPIED_PILL_SECS - (now - at);
                    if remaining > 0.0 {
                        ui.request_repaint_after(Duration::from_secs_f64(remaining));
                    } else {
                        *copied_at = None;
                    }
                }
            }
            Self::Notice { until, .. } => {
                let remaining = *until - now;
                if remaining > 0.0 {
                    ui.request_repaint_after(Duration::from_secs_f64(remaining));
                } else {
                    *self = Self::Idle;
                }
            }
            _ => {}
        }
    }

    pub(super) fn is_active(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    pub(super) fn is_enabled(&self) -> bool {
        matches!(self, Self::Pending { .. } | Self::Ready { .. })
    }

    pub(super) fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    pub(super) fn is_selecting(&self) -> bool {
        matches!(
            self,
            Self::Ready {
                selecting: true,
                ..
            }
        )
    }

    pub(super) fn has_selection(&self) -> bool {
        matches!(self, Self::Ready { selection: Some(sel), .. } if !sel.is_empty())
    }

    pub(super) fn status(&self) -> OcrStatus {
        match self {
            Self::Idle => OcrStatus::None,
            Self::Pending { .. } => OcrStatus::Pending,
            Self::Ready {
                copied_at: Some(_), ..
            } => OcrStatus::Copied,
            Self::Ready {
                copied_at: None, ..
            } => OcrStatus::Ready,
            Self::Notice { failed: false, .. } => OcrStatus::NoText,
            Self::Notice { failed: true, .. } => OcrStatus::Failed,
        }
    }

    pub(super) fn clear(&mut self) {
        *self = Self::Idle;
    }

    pub(super) fn clear_selection(&mut self) {
        self.set_selection(|_| None);
    }

    pub(super) fn invalidate_if_changed(&mut self, region: PixelRect) {
        if self.region().is_some_and(|active| active != region) {
            self.clear();
        }
    }

    pub(super) fn toggle(&mut self, ui: &Ui, region: PixelRect, captured: &CapturedMonitor) {
        if self.is_enabled() && self.region() == Some(region) {
            self.clear();
            ui.request_repaint();
            return;
        }
        self.clear();

        let image = match captured.crop(region) {
            Ok(image) => image,
            Err(err) => {
                warn!("failed to crop selection for OCR: {err:#}");
                let now = ui.input(|i| i.time);
                *self = Self::Notice {
                    region,
                    failed: true,
                    until: now + NOTICE_PILL_SECS,
                };
                ui.request_repaint();
                return;
            }
        };
        let (tx, rx) = mpsc::channel();
        *self = Self::Pending { region, rx };
        ui.request_repaint();

        let ctx = ui.ctx().clone();
        thread::spawn(move || {
            let t0 = Instant::now();
            let result = takeit_ocr::recognize(image.width, image.height, &image.rgba)
                .inspect(|doc| {
                    trace!(
                        width = image.width,
                        height = image.height,
                        lines = doc.lines.len(),
                        elapsed_ms = t0.elapsed().as_millis(),
                        "OCR completed"
                    );
                })
                .inspect_err(|err| warn!("OCR recognition failed: {err:#}"))
                .ok();
            if tx.send(result).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    pub(super) fn hovered_line(&self, pos: Pos2, sel_rect: Rect) -> Option<usize> {
        let Self::Ready { doc, .. } = self else {
            return None;
        };
        let (nx, ny, pad_x, pad_y) = to_norm(pos, sel_rect)?;
        doc.line_index_at(nx, ny, pad_x, pad_y)
    }

    pub(super) fn select_word_at(&mut self, pos: Pos2, sel_rect: Rect) {
        self.set_selection(|doc| {
            let (nx, ny, pad_x, pad_y) = to_norm(pos, sel_rect)?;
            doc.word_selection_at(nx, ny, pad_x, pad_y)
        });
    }

    pub(super) fn select_line_at(&mut self, pos: Pos2, sel_rect: Rect) {
        self.set_selection(|doc| {
            let (nx, ny, pad_x, pad_y) = to_norm(pos, sel_rect)?;
            doc.line_selection_at(nx, ny, pad_x, pad_y)
        });
    }

    pub(super) fn select_all(&mut self) {
        self.set_selection(OcrDocument::select_all);
    }

    fn set_selection(&mut self, pick: impl FnOnce(&OcrDocument) -> Option<TextSelection>) {
        if let Self::Ready {
            doc,
            selection,
            selecting,
            copied_at,
            ..
        } = self
        {
            *selection = pick(doc);
            *selecting = false;
            *copied_at = None;
        }
    }

    pub(super) fn begin_drag(&mut self, pos: Pos2, sel_rect: Rect) {
        let Self::Ready {
            doc,
            selection,
            selecting,
            copied_at,
            ..
        } = self
        else {
            return;
        };
        let Some((nx, ny, _, _)) = to_norm(pos, sel_rect) else {
            return;
        };
        let Some(cursor) = doc.cursor_at(nx, ny) else {
            return;
        };
        *selection = Some(TextSelection::new(cursor, cursor));
        *selecting = true;
        *copied_at = None;
    }

    pub(super) fn update_drag(&mut self, pos: Pos2, sel_rect: Rect) {
        let Self::Ready {
            doc,
            selection,
            selecting: true,
            ..
        } = self
        else {
            return;
        };
        let Some((nx, ny, _, _)) = to_norm(pos, sel_rect) else {
            return;
        };
        if let (Some(sel), Some(focus)) = (selection.as_mut(), doc.cursor_at(nx, ny)) {
            sel.focus = focus;
        }
    }

    pub(super) fn end_drag(&mut self) {
        if let Self::Ready {
            selection,
            selecting,
            ..
        } = self
        {
            *selecting = false;
            if selection.is_some_and(TextSelection::is_empty) {
                *selection = None;
            }
        }
    }

    pub(super) fn selected_text(&self) -> Option<String> {
        let Self::Ready {
            doc,
            selection: Some(sel),
            ..
        } = self
        else {
            return None;
        };
        let text = doc.selected_text(*sel);
        (!text.is_empty()).then_some(text)
    }

    pub(super) fn trigger_copy_flash(&mut self, ui: &Ui) {
        if let Self::Ready { copied_at, .. } = self {
            *copied_at = Some(ui.input(|i| i.time));
            ui.request_repaint();
        }
    }

    pub(super) fn draw(&self, ui: &Ui, sel_rect: Rect, hovered_line: Option<usize>) {
        let Self::Ready {
            doc,
            selection,
            copied_at,
            ..
        } = self
        else {
            return;
        };
        let (r, g, b) = SELECTION_RGB;
        let painter = ui.painter();
        for (idx, line) in doc.lines.iter().enumerate() {
            let alpha = if hovered_line == Some(idx) {
                LINE_HOVER_TINT_ALPHA
            } else {
                LINE_TINT_ALPHA
            };
            let tint = Color32::from_rgba_unmultiplied(r, g, b, alpha);
            painter.rect_filled(from_norm(line.rect, sel_rect), CornerRadius::same(2), tint);
        }

        let Some(sel) = *selection else {
            return;
        };
        if sel.is_empty() {
            return;
        }

        let now = ui.input(|i| i.time);
        let alpha = match *copied_at {
            Some(at) if now - at < COPY_FLASH_SECS => {
                let t = (1.0 - (now - at).max(0.0) / COPY_FLASH_SECS) as f32;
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
        *self = if doc.is_empty() {
            Self::Idle
        } else {
            Self::Ready {
                region,
                doc,
                selection: None,
                selecting: false,
                copied_at: None,
            }
        };
    }
}

fn to_norm(pos: Pos2, sel_rect: Rect) -> Option<(f32, f32, f32, f32)> {
    let w = sel_rect.width();
    let h = sel_rect.height();
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    Some((
        (pos.x - sel_rect.min.x) / w,
        (pos.y - sel_rect.min.y) / h,
        HIT_PAD_X_PT / w,
        HIT_PAD_Y_PT / h,
    ))
}

fn from_norm(r: NormRect, sel_rect: Rect) -> Rect {
    let w = sel_rect.width();
    let h = sel_rect.height();
    Rect::from_min_size(
        sel_rect.min + vec2(r.x * w, r.y * h),
        vec2(r.width * w, r.height * h),
    )
}
