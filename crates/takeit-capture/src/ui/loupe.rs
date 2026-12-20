use egui::{
    Color32, FontId, Mesh, Pos2, Rect, Stroke, StrokeKind, TextureId, Ui, Vec2, pos2, vec2,
};

use super::hud::{HUD_BG, ICON_COLOR};

const GRID_COLS: u32 = 19;
const GRID_ROWS: u32 = 13;
const HALF_COLS: i32 = (GRID_COLS / 2) as i32;
const HALF_ROWS: i32 = (GRID_ROWS / 2) as i32;
const CELL_PT: f32 = 8.0;
const PREVIEW_SIZE: Vec2 = vec2(GRID_COLS as f32 * CELL_PT, GRID_ROWS as f32 * CELL_PT);

const FOOTER_PAD_Y: f32 = 5.0;
const FONT_SIZE: f32 = 11.5;
const CURSOR_OFFSET: f32 = 16.0;
const EDGE_MARGIN: f32 = 8.0;

const OOB_BG: Color32 = Color32::from_rgb(20, 20, 22);
const CARD_BORDER: Color32 = Color32::from_rgba_unmultiplied_const(24, 24, 26, 220);
const CROSSHAIR_FILL: Color32 = Color32::from_rgba_unmultiplied_const(56, 165, 232, 120);

pub(super) fn draw(
    ui: &Ui,
    bounds: Rect,
    cursor: Pos2,
    tex_size: (u32, u32),
    screenshot_tex: TextureId,
) {
    let (tex_w, tex_h) = tex_size;
    let cursor = pos2(
        cursor.x.clamp(bounds.min.x, bounds.max.x),
        cursor.y.clamp(bounds.min.y, bounds.max.y),
    );
    let Some((px, py)) = to_pixel_pos(cursor, bounds, tex_w, tex_h) else {
        return;
    };

    let painter = ui.painter();
    let pos_galley = painter.layout_no_wrap(
        format!("({px}, {py})"),
        FontId::monospace(FONT_SIZE),
        ICON_COLOR,
    );

    let pos_size = pos_galley.size();
    let footer_h = FOOTER_PAD_Y * 2.0 + pos_size.y;
    let card_size = vec2(PREVIEW_SIZE.x, PREVIEW_SIZE.y + footer_h);

    let ppp = ui.pixels_per_point().max(1.0);
    let raw_min = place_card(cursor, card_size, bounds);
    let snap = |v: f32| (v * ppp).round() / ppp;
    let card_min = pos2(snap(raw_min.x), snap(raw_min.y));
    let card_rect = Rect::from_min_size(card_min, card_size);
    let preview_rect = Rect::from_min_size(card_min, PREVIEW_SIZE);
    let footer_rect = Rect::from_min_size(
        pos2(card_min.x, preview_rect.max.y),
        vec2(PREVIEW_SIZE.x, footer_h),
    );

    draw_preview(painter, preview_rect, px, py, tex_w, tex_h, screenshot_tex);

    let mut footer_bg = Mesh::default();
    footer_bg.add_colored_rect(footer_rect, HUD_BG);
    painter.add(footer_bg);

    let pos_x = footer_rect.center().x - pos_size.x * 0.5;
    let pos_y = footer_rect.min.y + FOOTER_PAD_Y;
    painter.galley(pos2(pos_x, pos_y), pos_galley, ICON_COLOR);

    painter.rect_stroke(
        card_rect,
        0.0,
        Stroke::new(1.0, CARD_BORDER),
        StrokeKind::Outside,
    );
}

fn draw_preview(
    painter: &egui::Painter,
    preview_rect: Rect,
    px: u32,
    py: u32,
    tex_w: u32,
    tex_h: u32,
    screenshot_tex: TextureId,
) {
    let mut bg = Mesh::default();
    bg.add_colored_rect(preview_rect, OOB_BG);
    if let Some((dest, uv)) = sample_window(preview_rect, px, py, tex_w, tex_h) {
        // Opaque black backing keeps premultiplied blending exact for every sampled pixel.
        bg.add_colored_rect(dest, Color32::BLACK);
        painter.add(bg);
        painter.image(screenshot_tex, dest, uv, Color32::WHITE);
    } else {
        painter.add(bg);
    }

    let center_rect = Rect::from_min_size(
        preview_rect.min + vec2(HALF_COLS as f32 * CELL_PT, HALF_ROWS as f32 * CELL_PT),
        Vec2::splat(CELL_PT),
    );
    let arms = [
        Rect::from_min_max(
            pos2(preview_rect.min.x, center_rect.min.y),
            pos2(center_rect.min.x, center_rect.max.y),
        ),
        Rect::from_min_max(
            pos2(center_rect.max.x, center_rect.min.y),
            pos2(preview_rect.max.x, center_rect.max.y),
        ),
        Rect::from_min_max(
            pos2(center_rect.min.x, preview_rect.min.y),
            pos2(center_rect.max.x, center_rect.min.y),
        ),
        Rect::from_min_max(
            pos2(center_rect.min.x, center_rect.max.y),
            pos2(center_rect.max.x, preview_rect.max.y),
        ),
    ];
    let mut arm_mesh = Mesh::default();
    for arm in arms {
        arm_mesh.add_colored_rect(arm, CROSSHAIR_FILL);
    }
    painter.add(arm_mesh);
}

fn to_pixel_pos(
    pos: Pos2,
    bounds: Rect,
    pixel_width: u32,
    pixel_height: u32,
) -> Option<(u32, u32)> {
    if bounds.width() <= 0.0 || bounds.height() <= 0.0 || pixel_width == 0 || pixel_height == 0 {
        return None;
    }
    let scale_x = pixel_width as f32 / bounds.width();
    let scale_y = pixel_height as f32 / bounds.height();
    let px = ((pos.x - bounds.min.x) * scale_x)
        .floor()
        .clamp(0.0, (pixel_width - 1) as f32) as u32;
    let py = ((pos.y - bounds.min.y) * scale_y)
        .floor()
        .clamp(0.0, (pixel_height - 1) as f32) as u32;
    Some((px, py))
}

fn sample_window(
    preview_rect: Rect,
    px: u32,
    py: u32,
    tex_w: u32,
    tex_h: u32,
) -> Option<(Rect, Rect)> {
    if tex_w == 0 || tex_h == 0 {
        return None;
    }
    let src_x0 = px as i32 - HALF_COLS;
    let src_y0 = py as i32 - HALF_ROWS;
    let src_x1 = src_x0 + GRID_COLS as i32;
    let src_y1 = src_y0 + GRID_ROWS as i32;

    let vis_x0 = src_x0.clamp(0, tex_w as i32);
    let vis_y0 = src_y0.clamp(0, tex_h as i32);
    let vis_x1 = src_x1.clamp(0, tex_w as i32);
    let vis_y1 = src_y1.clamp(0, tex_h as i32);
    if vis_x1 <= vis_x0 || vis_y1 <= vis_y0 {
        return None;
    }

    let dest = Rect::from_min_max(
        pos2(
            preview_rect.min.x + (vis_x0 - src_x0) as f32 * CELL_PT,
            preview_rect.min.y + (vis_y0 - src_y0) as f32 * CELL_PT,
        ),
        pos2(
            preview_rect.min.x + (vis_x1 - src_x0) as f32 * CELL_PT,
            preview_rect.min.y + (vis_y1 - src_y0) as f32 * CELL_PT,
        ),
    );
    let uv = Rect::from_min_max(
        pos2(vis_x0 as f32 / tex_w as f32, vis_y0 as f32 / tex_h as f32),
        pos2(vis_x1 as f32 / tex_w as f32, vis_y1 as f32 / tex_h as f32),
    );
    Some((dest, uv))
}

fn place_card(cursor: Pos2, size: Vec2, bounds: Rect) -> Pos2 {
    let min_x = bounds.min.x + EDGE_MARGIN;
    let min_y = bounds.min.y + EDGE_MARGIN;
    let max_x = (bounds.max.x - EDGE_MARGIN - size.x).max(min_x);
    let max_y = (bounds.max.y - EDGE_MARGIN - size.y).max(min_y);

    let x = if cursor.x + CURSOR_OFFSET + size.x <= bounds.max.x - EDGE_MARGIN {
        cursor.x + CURSOR_OFFSET
    } else {
        cursor.x - CURSOR_OFFSET - size.x
    };
    let y = if cursor.y + CURSOR_OFFSET + size.y <= bounds.max.y - EDGE_MARGIN {
        cursor.y + CURSOR_OFFSET
    } else {
        cursor.y - CURSOR_OFFSET - size.y
    };
    pos2(x.clamp(min_x, max_x), y.clamp(min_y, max_y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_logical_cursor_to_retina_pixel_index() {
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(1470.0, 956.0));
        assert_eq!(
            to_pixel_pos(pos2(0.0, 0.0), bounds, 2940, 1912),
            Some((0, 0))
        );
        assert_eq!(
            to_pixel_pos(pos2(100.25, 50.75), bounds, 2940, 1912),
            Some((200, 101))
        );
        assert_eq!(
            to_pixel_pos(pos2(1470.0, 956.0), bounds, 2940, 1912),
            Some((2939, 1911))
        );
    }

    #[test]
    fn sample_window_clips_screen_corners_without_smearing() {
        let preview = Rect::from_min_size(pos2(10.0, 20.0), PREVIEW_SIZE);

        let (dest, uv) = sample_window(preview, 0, 0, 100, 80).unwrap();
        assert_eq!(
            dest,
            Rect::from_min_max(
                pos2(
                    10.0 + HALF_COLS as f32 * CELL_PT,
                    20.0 + HALF_ROWS as f32 * CELL_PT
                ),
                preview.max,
            )
        );
        assert_eq!(
            uv,
            Rect::from_min_max(
                pos2(0.0, 0.0),
                pos2(
                    (HALF_COLS + 1) as f32 / 100.0,
                    (HALF_ROWS + 1) as f32 / 80.0
                ),
            )
        );

        let (dest, uv) = sample_window(preview, 99, 79, 100, 80).unwrap();
        assert_eq!(
            dest,
            Rect::from_min_max(
                preview.min,
                pos2(
                    10.0 + (HALF_COLS + 1) as f32 * CELL_PT,
                    20.0 + (HALF_ROWS + 1) as f32 * CELL_PT,
                ),
            )
        );
        assert_eq!(
            uv,
            Rect::from_min_max(
                pos2(
                    (99 - HALF_COLS) as f32 / 100.0,
                    (79 - HALF_ROWS) as f32 / 80.0
                ),
                pos2(1.0, 1.0),
            )
        );
    }

    #[test]
    fn place_card_flips_away_from_right_and_bottom_edges() {
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let size = vec2(152.0, 144.0);

        assert_eq!(
            place_card(pos2(100.0, 100.0), size, bounds),
            pos2(116.0, 116.0)
        );
        assert_eq!(
            place_card(pos2(750.0, 100.0), size, bounds),
            pos2(750.0 - CURSOR_OFFSET - 152.0, 116.0)
        );
        assert_eq!(
            place_card(pos2(750.0, 560.0), size, bounds),
            pos2(750.0 - CURSOR_OFFSET - 152.0, 560.0 - CURSOR_OFFSET - 144.0)
        );
    }
}
