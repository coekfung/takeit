use egui::{
    Align2, Area, Color32, CornerRadius, CursorIcon, Event, FontId, Frame, Id, Margin, Order,
    PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind, TextureId, Ui, Vec2, pos2, vec2,
};

use crate::overlay::selection::{Handle, SelectionState};

const DIM_ALPHA: u8 = 96;
const ACCENT: Color32 = Color32::from_rgb(3, 105, 161);
const BORDER_WIDTH: f32 = 1.5;
const HANDLE_RADIUS: f32 = 3.5;

const HUD_BG: Color32 = Color32::from_rgba_unmultiplied_const(26, 26, 28, 232);
const HUD_BORDER: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 42);
const ICON_COLOR: Color32 = Color32::from_rgb(244, 244, 245);
const CANCEL_HOVER_BG: Color32 = Color32::from_rgba_unmultiplied_const(239, 68, 68, 72);
const CANCEL_HOVER_ICON: Color32 = Color32::from_rgb(252, 165, 165);
const BTN_HOVER_BG: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 34);

const BTN_SIZE: Vec2 = vec2(34.0, 28.0);
const TOOLBAR_MARGIN: f32 = 8.0;
const TOOLBAR_DEFAULT_HEIGHT: f32 = 36.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarAction {
    Copy,
    Save,
    Cancel,
}

pub fn draw_overlay(
    ui: &mut Ui,
    texture_id: TextureId,
    pixel_size: (u32, u32),
    dim_opacity: f32,
    selection: Option<&mut SelectionState>,
) -> Option<ToolbarAction> {
    let bounds = ui.max_rect();
    let painter = ui.painter();
    let dim_alpha = (f32::from(DIM_ALPHA) * dim_opacity.clamp(0.0, 1.0)).round() as u8;

    painter.image(
        texture_id,
        bounds,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );

    let Some(selection) = selection else {
        ui.ctx().set_cursor_icon(CursorIcon::Default);
        if dim_alpha > 0 {
            painter.rect_filled(bounds, 0.0, Color32::from_black_alpha(dim_alpha));
        }
        return None;
    };

    let toolbar_id = ui.make_persistent_id("overlay_toolbar");
    let toolbar_rect = selection
        .has_completed_selection()
        .then(|| ui.ctx().memory(|m| m.area_rect(toolbar_id)))
        .flatten();
    let hover_pos = ui.input(|input| {
        for event in &input.events {
            match *event {
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    ..
                } if !toolbar_rect.is_some_and(|r| r.contains(pos)) => {
                    selection.begin_drag(pos, bounds);
                }
                Event::PointerMoved(pos) => selection.update_drag(pos, bounds),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    ..
                } if selection.is_dragging() => {
                    selection.update_drag(pos, bounds);
                    selection.end_drag();
                }
                _ => {}
            }
        }
        input.pointer.hover_pos()
    });
    ui.ctx().set_cursor_icon(selection.cursor_for(hover_pos));

    if let Some(sel_rect) = selection.rect() {
        draw_dim_around(painter, bounds, sel_rect, dim_alpha);
        draw_selection_chrome(painter, sel_rect);
        if let Some(px) = selection.pixel_rect(bounds, pixel_size.0, pixel_size.1) {
            draw_size_pill(painter, bounds, sel_rect, px.width, px.height);
        }
        if !selection.is_dragging() {
            return show_toolbar(ui.ctx(), toolbar_id, sel_rect, bounds);
        }
    } else if dim_alpha > 0 {
        painter.rect_filled(bounds, 0.0, Color32::from_black_alpha(dim_alpha));
    }

    None
}

fn show_toolbar(ctx: &egui::Context, id: Id, sel: Rect, bounds: Rect) -> Option<ToolbarAction> {
    let toolbar_h = ctx
        .memory(|m| m.area_rect(id))
        .map_or(TOOLBAR_DEFAULT_HEIGHT, |r| r.height());
    let (anchor, pivot) = if sel.max.y + TOOLBAR_MARGIN + toolbar_h <= bounds.max.y - TOOLBAR_MARGIN
    {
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

    let mut action = None;
    let mut any_button_hovered = false;
    let area = Area::new(id)
        .fixed_pos(anchor)
        .pivot(pivot)
        .constrain_to(bounds.shrink(TOOLBAR_MARGIN))
        .order(Order::Foreground)
        .interactable(true)
        .show(ctx, |ui| {
            Frame::new()
                .fill(HUD_BG)
                .stroke(Stroke::new(1.0, HUD_BORDER))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(4))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
                    ui.horizontal(|ui| {
                        let copy = icon_button(ui, false, draw_copy_icon);
                        if copy.clicked() {
                            action = Some(ToolbarAction::Copy);
                        }
                        let save = icon_button(ui, false, draw_save_icon);
                        if save.clicked() {
                            action = Some(ToolbarAction::Save);
                        }
                        toolbar_divider(ui);
                        let cancel = icon_button(ui, true, draw_cancel_icon);
                        if cancel.clicked() {
                            action = Some(ToolbarAction::Cancel);
                        }
                        any_button_hovered = copy.hovered() || save.hovered() || cancel.hovered();
                    });
                });
        });

    if !any_button_hovered && area.response.contains_pointer() {
        ctx.set_cursor_icon(CursorIcon::Default);
    }

    action
}

fn icon_button(
    ui: &mut Ui,
    destructive: bool,
    draw_icon: fn(&egui::Painter, Pos2, Color32),
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(BTN_SIZE, Sense::click());
    let hovered = response.hovered();
    let icon_color = if hovered && destructive {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(5), CANCEL_HOVER_BG);
        CANCEL_HOVER_ICON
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

fn toolbar_divider(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(7.0, BTN_SIZE.y), Sense::hover());
    ui.painter().line_segment(
        [
            pos2(rect.center().x, rect.min.y + 4.0),
            pos2(rect.center().x, rect.max.y - 4.0),
        ],
        Stroke::new(1.0, HUD_BORDER),
    );
}

fn draw_dim_around(painter: &egui::Painter, bounds: Rect, sel: Rect, dim_alpha: u8) {
    if dim_alpha == 0 {
        return;
    }
    let dim = Color32::from_black_alpha(dim_alpha);
    if sel.min.y > bounds.min.y {
        painter.rect_filled(
            Rect::from_min_max(bounds.min, pos2(bounds.max.x, sel.min.y)),
            0.0,
            dim,
        );
    }
    if sel.max.y < bounds.max.y {
        painter.rect_filled(
            Rect::from_min_max(pos2(bounds.min.x, sel.max.y), bounds.max),
            0.0,
            dim,
        );
    }
    if sel.min.x > bounds.min.x {
        painter.rect_filled(
            Rect::from_min_max(pos2(bounds.min.x, sel.min.y), pos2(sel.min.x, sel.max.y)),
            0.0,
            dim,
        );
    }
    if sel.max.x < bounds.max.x {
        painter.rect_filled(
            Rect::from_min_max(pos2(sel.max.x, sel.min.y), pos2(bounds.max.x, sel.max.y)),
            0.0,
            dim,
        );
    }
}

fn draw_selection_chrome(painter: &egui::Painter, sel: Rect) {
    painter.rect_stroke(
        sel,
        0.0,
        Stroke::new(BORDER_WIDTH, ACCENT),
        StrokeKind::Outside,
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

fn draw_size_pill(painter: &egui::Painter, bounds: Rect, sel: Rect, width: u32, height: u32) {
    let galley = painter.layout_no_wrap(
        format!("{width} × {height}"),
        FontId::monospace(12.0),
        Color32::WHITE,
    );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_in_one_frame_uses_press_and_release_positions() {
        let start = pos2(10.0, 20.0);
        let end = pos2(110.0, 120.0);
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let input = egui::RawInput {
            events: vec![
                button(start, true),
                Event::PointerMoved(pos2(50.0, 60.0)),
                button(end, false),
            ],
            ..Default::default()
        };
        let mut state = SelectionState::default();
        egui::Context::default()
            .run_ui(input, |ui| {
                draw_overlay(ui, TextureId::User(1), (800, 600), 1.0, Some(&mut state));
            })
            .drop_without_applying_deltas();

        assert!(state.has_completed_selection());
        assert_eq!(state.rect(), Some(Rect::from_two_pos(start, end)));
    }
}
