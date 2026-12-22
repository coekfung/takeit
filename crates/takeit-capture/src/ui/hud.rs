use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align2, Area, Color32, CornerRadius, CursorIcon, FontId, Frame, Id, Margin, Mesh, Order,
    PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};

use crate::{CaptureEvent, PinRequest, PixelRect};

use super::ocr::OcrStatus;
use super::selection::{Handle, from_pixel_rect, to_pixel_pos};
use super::{OverlayUi, Phase, loupe};

const MAX_DIM_ALPHA: f32 = 96.0;
const ACCENT: Color32 = Color32::from_rgb(3, 105, 161);
const BORDER_WIDTH: f32 = 1.5;
const HANDLE_RADIUS: f32 = 3.5;

pub(super) const HUD_BG: Color32 = Color32::from_rgba_unmultiplied_const(26, 26, 28, 232);
const HUD_BORDER: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 42);
pub(super) const ICON_COLOR: Color32 = Color32::from_rgb(244, 244, 245);
const CANCEL_HOVER_BG: Color32 = Color32::from_rgba_unmultiplied_const(239, 68, 68, 72);
const CANCEL_HOVER_ICON: Color32 = Color32::from_rgb(252, 165, 165);
const BTN_HOVER_BG: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 34);
const BTN_ACTIVE_BG: Color32 = Color32::from_rgba_unmultiplied_const(14, 165, 233, 64);
const PILL_SEP_COLOR: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 96);
const OCR_PENDING_COLOR: Color32 = Color32::from_rgb(161, 161, 170);
const OCR_READY_COLOR: Color32 = Color32::from_rgb(56, 189, 248);
const OCR_COPIED_COLOR: Color32 = Color32::from_rgb(74, 222, 128);

const BTN_SIZE: Vec2 = vec2(34.0, 28.0);
const TOOLBAR_MARGIN: f32 = 8.0;
const TOOLBAR_DEFAULT_HEIGHT: f32 = 36.0;

impl<F: FnMut(CaptureEvent)> OverlayUi<F> {
    pub(super) fn draw_hud(&mut self, ui: &mut Ui, dim_opacity: f32) {
        let bounds = ui.max_rect();
        let canvas = ui.interact(
            bounds,
            ui.make_persistent_id("canvas"),
            Sense::click_and_drag(),
        );

        if self.phase == Phase::Active
            && self.selection.rect().is_none()
            && canvas.clicked_by(PointerButton::Primary)
            && let Some(pos) = ui
                .input(|i| i.pointer.press_origin())
                .or_else(|| canvas.interact_pointer_pos())
            && let Some((win_rect, _)) = self.window_at(pos, bounds)
        {
            self.selection.select(win_rect);
        }
        if canvas.clicked_by(PointerButton::Primary)
            && let Some(pos) = canvas.interact_pointer_pos()
        {
            match self.selection.rect() {
                Some(sel_rect) if !self.selection.is_on_handle(pos) => {
                    let clicks = if canvas.triple_clicked() {
                        3
                    } else if canvas.double_clicked() {
                        2
                    } else {
                        1
                    };
                    self.ocr.click(pos, sel_rect, clicks);
                }
                _ => self.ocr.clear_selection(),
            }
        }
        if canvas.drag_started_by(PointerButton::Primary)
            && !self.selection.is_dragging()
            && !self.ocr.is_selecting()
            && let Some(pos) = ui.input(|i| i.pointer.press_origin())
        {
            let started_text = self.selection.rect().is_some_and(|sel_rect| {
                !self.selection.is_on_handle(pos) && self.ocr.begin_drag(pos, sel_rect)
            });
            if !started_text {
                self.ocr.clear_selection();
                self.selection.begin_drag(pos, bounds);
            }
        }
        if canvas.dragged_by(PointerButton::Primary)
            && let Some(pos) = canvas.interact_pointer_pos()
        {
            if self.ocr.is_selecting() {
                if let Some(sel_rect) = self.selection.rect() {
                    self.ocr.update_drag(pos, sel_rect);
                }
            } else if self.selection.is_dragging() {
                self.selection.update_drag(pos, bounds);
            }
        }
        if canvas.drag_stopped() {
            if self.ocr.is_selecting() {
                if let (Some(pos), Some(sel_rect)) =
                    (canvas.interact_pointer_pos(), self.selection.rect())
                {
                    self.ocr.update_drag(pos, sel_rect);
                }
                self.ocr.end_drag();
            } else if self.selection.is_dragging() {
                if let Some(pos) = canvas.interact_pointer_pos() {
                    self.selection.update_drag(pos, bounds);
                }
                self.selection.end_drag();
            }
        }

        let rect = self.selection.rect();
        if rect.is_some() {
            if !self.selection.is_dragging()
                && let Some(px) = self.selection.pixel_rect(
                    bounds,
                    self.captured.pixel_width,
                    self.captured.pixel_height,
                )
            {
                self.ocr.invalidate_if_changed(px);
            }
        } else {
            self.ocr.clear();
        }

        if canvas.hovered() || canvas.dragged() || ui.input(|i| i.pointer.hover_pos().is_none()) {
            let hover_pos = canvas.hover_pos();
            let cursor = if self.ocr.is_selecting() {
                CursorIcon::Text
            } else if let (Some(sel_rect), Some(pos)) = (rect, hover_pos)
                && !self.selection.is_dragging()
                && !self.selection.is_on_handle(pos)
                && self.ocr.hit_test(pos, sel_rect)
            {
                CursorIcon::Text
            } else {
                self.selection.cursor_for(hover_pos)
            };
            ui.set_cursor_icon(cursor);
        }

        let hovered_window = if rect.is_none() && self.phase == Phase::Active {
            canvas
                .hover_pos()
                .and_then(|pos| self.window_at(pos, bounds))
        } else {
            None
        };
        draw_dim_mask(
            ui.painter(),
            bounds,
            rect.or_else(|| hovered_window.map(|(r, _)| r)),
            dim_opacity,
        );
        if let Some(sel_rect) = rect {
            let ocr_status = if !self.selection.is_dragging() {
                self.ocr.draw(ui, sel_rect);
                self.ocr.status(ui)
            } else {
                OcrStatus::None
            };
            let painter = ui.painter();
            draw_selection_chrome(painter, sel_rect);
            if let Some(px) = self.selection.pixel_rect(
                bounds,
                self.captured.pixel_width,
                self.captured.pixel_height,
            ) {
                draw_size_pill(painter, bounds, sel_rect, px.width, px.height, ocr_status);
            }
            if !self.selection.is_dragging() {
                let toolbar_id = ui.make_persistent_id("overlay_toolbar");
                self.show_toolbar(ui, toolbar_id, sel_rect, bounds);
            }
        } else if let Some((win_rect, win_px)) = hovered_window {
            let painter = ui.painter();
            painter.rect_stroke(
                win_rect,
                0.0,
                Stroke::new(BORDER_WIDTH, ACCENT),
                StrokeKind::Inside,
            );
            draw_size_pill(
                painter,
                bounds,
                win_rect,
                win_px.width,
                win_px.height,
                OcrStatus::None,
            );
        }
        if self.phase == Phase::Active
            && self.selection.show_loupe()
            && let Some(pos) = canvas.interact_pointer_pos().or_else(|| canvas.hover_pos())
        {
            loupe::draw(
                ui,
                bounds,
                pos,
                (self.captured.pixel_width, self.captured.pixel_height),
                self.screenshot_tex,
            );
        }
    }

    fn window_at(&self, pos: Pos2, bounds: Rect) -> Option<(Rect, PixelRect)> {
        let (px, py) = to_pixel_pos(
            pos,
            bounds,
            self.captured.pixel_width,
            self.captured.pixel_height,
        )?;
        let win_px = self.captured.window_at(px, py)?;
        let win_rect = from_pixel_rect(
            win_px,
            bounds,
            self.captured.pixel_width,
            self.captured.pixel_height,
        )?;
        Some((win_rect, win_px))
    }

    fn show_toolbar(&mut self, ui: &Ui, id: Id, sel: Rect, bounds: Rect) {
        let toolbar_h = ui
            .memory(|m| m.area_rect(id))
            .map_or(TOOLBAR_DEFAULT_HEIGHT, |r| r.height());
        let (anchor, pivot) =
            if sel.max.y + TOOLBAR_MARGIN + toolbar_h <= bounds.max.y - TOOLBAR_MARGIN {
                (
                    pos2(sel.max.x, sel.max.y + TOOLBAR_MARGIN),
                    Align2::RIGHT_TOP,
                )
            } else if sel.min.y - TOOLBAR_MARGIN - toolbar_h >= bounds.min.y + TOOLBAR_MARGIN {
                (
                    pos2(sel.max.x, sel.min.y - TOOLBAR_MARGIN),
                    Align2::RIGHT_BOTTOM,
                )
            } else {
                (
                    pos2(sel.max.x - TOOLBAR_MARGIN, sel.max.y - TOOLBAR_MARGIN),
                    Align2::RIGHT_BOTTOM,
                )
            };

        Area::new(id)
            .fixed_pos(anchor)
            .pivot(pivot)
            .constrain_to(bounds.shrink(TOOLBAR_MARGIN))
            .order(Order::Foreground)
            .interactable(true)
            .sense(Sense::click_and_drag())
            .show(ui, |ui| {
                Frame::new()
                    .fill(HUD_BG)
                    .stroke(Stroke::new(1.0, HUD_BORDER))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(4))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
                        ui.horizontal(|ui| {
                            if icon_button(ui, true, false, draw_cancel_icon).clicked() {
                                self.begin_cancel(ui);
                            }
                            if icon_button(ui, false, self.ocr.is_active(), draw_ocr_icon).clicked()
                                && let Some(region) = self.selection.pixel_rect(
                                    bounds,
                                    self.captured.pixel_width,
                                    self.captured.pixel_height,
                                )
                            {
                                self.ocr.toggle(ui, region, &self.captured);
                            }
                            if icon_button(ui, false, false, draw_pin_icon).clicked() {
                                let display_id = self.captured.display_id;
                                let source_size =
                                    (self.captured.pixel_width, self.captured.pixel_height);
                                self.finish_crop(bounds, |image, region| {
                                    CaptureEvent::Pin(PinRequest {
                                        image,
                                        display_id,
                                        source_size,
                                        region,
                                    })
                                });
                            }
                            if icon_button(ui, false, false, draw_save_icon).clicked() {
                                self.finish_crop(bounds, |image, _| CaptureEvent::Save(image));
                            }
                            if icon_button(ui, false, false, draw_copy_icon).clicked() {
                                self.finish_crop(bounds, |image, _| CaptureEvent::Copy(image));
                            }
                        });
                    });
            });
    }
}

pub(super) fn draw_dim_mask(
    painter: &egui::Painter,
    bounds: Rect,
    selection: Option<Rect>,
    opacity: f32,
) {
    let alpha = (opacity * MAX_DIM_ALPHA).round() as u8;
    if alpha == 0 {
        return;
    }

    // Unfeathered quads avoid seams where the translucent rectangles meet.
    let color = Color32::from_black_alpha(alpha);
    let mut mesh = Mesh::default();
    for rect in bounds.subtract(selection.as_slice()) {
        mesh.add_colored_rect(rect, color);
    }
    painter.add(mesh);
}

fn icon_button(
    ui: &mut Ui,
    destructive: bool,
    active: bool,
    draw_icon: fn(&egui::Painter, Pos2, Color32),
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(BTN_SIZE, Sense::click());
    let hovered = response.hovered();
    let icon_color = if hovered && destructive {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(5), CANCEL_HOVER_BG);
        CANCEL_HOVER_ICON
    } else if active {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(5), BTN_ACTIVE_BG);
        OCR_READY_COLOR
    } else {
        if hovered {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(5), BTN_HOVER_BG);
        }
        ICON_COLOR
    };
    draw_icon(ui.painter(), rect.center(), icon_color);
    response.on_hover_cursor(CursorIcon::PointingHand)
}

fn draw_selection_chrome(painter: &egui::Painter, sel: Rect) {
    painter.rect_stroke(
        sel,
        0.0,
        Stroke::new(BORDER_WIDTH, ACCENT),
        StrokeKind::Inside,
    );

    if sel.width() >= 12.0 && sel.height() >= 12.0 {
        for handle in Handle::ALL {
            let center = handle.position(sel);
            painter.circle(
                center,
                HANDLE_RADIUS,
                Color32::WHITE,
                Stroke::new(1.5, ACCENT),
            );
        }
    }
}

fn draw_size_pill(
    painter: &egui::Painter,
    bounds: Rect,
    sel: Rect,
    width: u32,
    height: u32,
    ocr_status: OcrStatus,
) {
    let font_id = FontId::monospace(12.0);
    let mut job = LayoutJob::default();
    job.append(
        &format!("{width} × {height}"),
        0.0,
        TextFormat::simple(font_id.clone(), Color32::WHITE),
    );
    if let Some((label, color)) = match ocr_status {
        OcrStatus::None => None,
        OcrStatus::Pending => Some(("OCR...", OCR_PENDING_COLOR)),
        OcrStatus::Ready => Some(("OCR", OCR_READY_COLOR)),
        OcrStatus::Copied => Some(("Copied", OCR_COPIED_COLOR)),
        OcrStatus::NoText => Some(("No text", OCR_PENDING_COLOR)),
    } {
        job.append(
            " | ",
            0.0,
            TextFormat::simple(font_id.clone(), PILL_SEP_COLOR),
        );
        job.append(label, 0.0, TextFormat::simple(font_id, color));
    }
    let galley = painter.layout_job(job);
    let pad = vec2(7.0, 3.0);
    let size = galley.size() + pad * 2.0;

    let mut x = sel.min.x;
    let y = if sel.min.y - size.y - 6.0 >= bounds.min.y + 4.0 {
        sel.min.y - size.y - 6.0
    } else {
        x = sel.min.x + 6.0;
        (sel.min.y + 6.0).min(bounds.max.y - size.y - 4.0)
    };
    x = x.clamp(
        bounds.min.x + 4.0,
        (bounds.max.x - size.x - 4.0).max(bounds.min.x + 4.0),
    );

    let rect = Rect::from_min_size(pos2(x, y), size);
    painter.rect(
        rect,
        CornerRadius::same(5),
        HUD_BG,
        Stroke::new(1.0, HUD_BORDER),
        StrokeKind::Inside,
    );
    painter.galley(rect.min + pad, galley, Color32::WHITE);
}

fn draw_copy_icon(painter: &egui::Painter, c: Pos2, color: Color32) {
    let stroke = Stroke::new(1.5, color);
    let front = Rect::from_min_max(pos2(c.x - 2.0, c.y - 2.5), pos2(c.x + 6.0, c.y + 6.5));
    painter.rect_stroke(front, CornerRadius::same(1), stroke, StrokeKind::Middle);
    painter.line(
        vec![
            pos2(c.x - 4.0, c.y + 3.0),
            pos2(c.x - 6.0, c.y + 3.0),
            pos2(c.x - 6.0, c.y - 6.0),
            pos2(c.x + 2.0, c.y - 6.0),
            pos2(c.x + 2.0, c.y - 4.5),
        ],
        stroke,
    );
}

fn draw_save_icon(painter: &egui::Painter, c: Pos2, color: Color32) {
    let stroke = Stroke::new(1.5, color);
    painter.line_segment([pos2(c.x, c.y - 6.0), pos2(c.x, c.y + 2.5)], stroke);
    painter.line(
        vec![
            pos2(c.x - 3.5, c.y - 1.0),
            pos2(c.x, c.y + 2.5),
            pos2(c.x + 3.5, c.y - 1.0),
        ],
        stroke,
    );
    painter.line(
        vec![
            pos2(c.x - 6.0, c.y + 2.5),
            pos2(c.x - 6.0, c.y + 6.0),
            pos2(c.x + 6.0, c.y + 6.0),
            pos2(c.x + 6.0, c.y + 2.5),
        ],
        stroke,
    );
}

fn draw_pin_icon(painter: &egui::Painter, c: Pos2, color: Color32) {
    let stroke = Stroke::new(1.5, color);
    painter.line_segment(
        [pos2(c.x - 3.5, c.y - 5.5), pos2(c.x + 3.5, c.y - 5.5)],
        stroke,
    );
    painter.line(
        vec![
            pos2(c.x - 2.5, c.y - 5.5),
            pos2(c.x - 2.5, c.y - 0.5),
            pos2(c.x - 5.0, c.y + 1.5),
            pos2(c.x + 5.0, c.y + 1.5),
            pos2(c.x + 2.5, c.y - 0.5),
            pos2(c.x + 2.5, c.y - 5.5),
        ],
        stroke,
    );
    painter.line_segment([pos2(c.x, c.y + 1.5), pos2(c.x, c.y + 6.5)], stroke);
}

fn draw_ocr_icon(painter: &egui::Painter, c: Pos2, color: Color32) {
    let stroke = Stroke::new(1.5, color);
    let r = 6.0;
    let arm = 2.8;
    // Four scan corners
    painter.line(
        vec![
            pos2(c.x - r, c.y - r + arm),
            pos2(c.x - r, c.y - r),
            pos2(c.x - r + arm, c.y - r),
        ],
        stroke,
    );
    painter.line(
        vec![
            pos2(c.x + r - arm, c.y - r),
            pos2(c.x + r, c.y - r),
            pos2(c.x + r, c.y - r + arm),
        ],
        stroke,
    );
    painter.line(
        vec![
            pos2(c.x - r, c.y + r - arm),
            pos2(c.x - r, c.y + r),
            pos2(c.x - r + arm, c.y + r),
        ],
        stroke,
    );
    painter.line(
        vec![
            pos2(c.x + r - arm, c.y + r),
            pos2(c.x + r, c.y + r),
            pos2(c.x + r, c.y + r - arm),
        ],
        stroke,
    );
    // Centered 'T'
    painter.line_segment(
        [pos2(c.x - 3.0, c.y - 2.5), pos2(c.x + 3.0, c.y - 2.5)],
        stroke,
    );
    painter.line_segment([pos2(c.x, c.y - 2.5), pos2(c.x, c.y + 3.5)], stroke);
}

fn draw_cancel_icon(painter: &egui::Painter, c: Pos2, color: Color32) {
    let stroke = Stroke::new(1.6, color);
    painter.line_segment(
        [pos2(c.x - 4.5, c.y - 4.5), pos2(c.x + 4.5, c.y + 4.5)],
        stroke,
    );
    painter.line_segment(
        [pos2(c.x + 4.5, c.y - 4.5), pos2(c.x - 4.5, c.y + 4.5)],
        stroke,
    );
}
