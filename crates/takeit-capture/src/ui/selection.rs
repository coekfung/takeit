use egui::{CursorIcon, Pos2, Rect, Vec2, pos2};

use crate::PixelRect;

const CORNER_HIT_RADIUS: f32 = 7.0;
const EDGE_HIT_MARGIN: f32 = 5.0;
const MIN_SELECTION_PT: f32 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Handle {
    NorthWest,
    North,
    NorthEast,
    East,
    SouthEast,
    South,
    SouthWest,
    West,
}

impl Handle {
    pub(super) const ALL: [Self; 8] = [
        Self::NorthWest,
        Self::North,
        Self::NorthEast,
        Self::East,
        Self::SouthEast,
        Self::South,
        Self::SouthWest,
        Self::West,
    ];

    pub(super) fn position(self, rect: Rect) -> Pos2 {
        let center = rect.center();
        match self {
            Self::NorthWest => rect.left_top(),
            Self::North => pos2(center.x, rect.min.y),
            Self::NorthEast => rect.right_top(),
            Self::East => pos2(rect.max.x, center.y),
            Self::SouthEast => rect.right_bottom(),
            Self::South => pos2(center.x, rect.max.y),
            Self::SouthWest => rect.left_bottom(),
            Self::West => pos2(rect.min.x, center.y),
        }
    }

    pub(super) fn cursor(self) -> CursorIcon {
        match self {
            Self::NorthWest | Self::SouthEast => CursorIcon::ResizeNwSe,
            Self::NorthEast | Self::SouthWest => CursorIcon::ResizeNeSw,
            Self::North | Self::South => CursorIcon::ResizeVertical,
            Self::East | Self::West => CursorIcon::ResizeHorizontal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitTest {
    Handle(Handle),
    Body,
    Outside,
}

#[derive(Debug, Clone, Copy)]
enum DragMode {
    Creating { anchor: Pos2 },
    Moving { offset: Vec2, size: Vec2 },
    Resizing { handle: Handle, anchor: Rect },
}

#[derive(Debug, Default)]
pub(super) struct SelectionState {
    rect: Option<Rect>,
    drag: Option<DragMode>,
}

impl SelectionState {
    pub(super) fn rect(&self) -> Option<Rect> {
        self.rect
    }

    pub(super) fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub(super) fn has_completed_selection(&self) -> bool {
        self.rect.is_some() && self.drag.is_none()
    }

    pub(super) fn is_on_handle(&self, pos: Pos2) -> bool {
        matches!(self.hit_test(pos), HitTest::Handle(_))
    }

    pub(super) fn show_loupe(&self) -> bool {
        self.rect.is_none()
            || matches!(
                self.drag,
                Some(DragMode::Creating { .. } | DragMode::Resizing { .. })
            )
    }

    fn hit_test(&self, pos: Pos2) -> HitTest {
        let Some(rect) = self.rect else {
            return HitTest::Outside;
        };

        let corners = [
            (Handle::NorthWest, rect.left_top()),
            (Handle::NorthEast, rect.right_top()),
            (Handle::SouthEast, rect.right_bottom()),
            (Handle::SouthWest, rect.left_bottom()),
        ];
        for (handle, corner) in corners {
            if (pos.x - corner.x).abs() <= CORNER_HIT_RADIUS
                && (pos.y - corner.y).abs() <= CORNER_HIT_RADIUS
            {
                return HitTest::Handle(handle);
            }
        }

        if pos.x >= rect.min.x - EDGE_HIT_MARGIN && pos.x <= rect.max.x + EDGE_HIT_MARGIN {
            if (pos.y - rect.min.y).abs() <= EDGE_HIT_MARGIN {
                return HitTest::Handle(Handle::North);
            }
            if (pos.y - rect.max.y).abs() <= EDGE_HIT_MARGIN {
                return HitTest::Handle(Handle::South);
            }
        }

        if pos.y >= rect.min.y - EDGE_HIT_MARGIN && pos.y <= rect.max.y + EDGE_HIT_MARGIN {
            if (pos.x - rect.min.x).abs() <= EDGE_HIT_MARGIN {
                return HitTest::Handle(Handle::West);
            }
            if (pos.x - rect.max.x).abs() <= EDGE_HIT_MARGIN {
                return HitTest::Handle(Handle::East);
            }
        }

        if rect.contains(pos) {
            HitTest::Body
        } else {
            HitTest::Outside
        }
    }

    pub(super) fn cursor_for(&self, pos: Option<Pos2>) -> CursorIcon {
        match self.drag {
            Some(DragMode::Creating { .. }) => CursorIcon::Crosshair,
            Some(DragMode::Moving { .. }) => CursorIcon::Grabbing,
            Some(DragMode::Resizing { handle, .. }) => handle.cursor(),
            None => match pos.map(|p| self.hit_test(p)) {
                Some(HitTest::Handle(handle)) => handle.cursor(),
                Some(HitTest::Body) => CursorIcon::Grab,
                _ => CursorIcon::Crosshair,
            },
        }
    }

    pub(super) fn select(&mut self, rect: Rect) {
        self.rect = Some(rect);
        self.drag = None;
    }

    pub(super) fn begin_drag(&mut self, pos: Pos2, bounds: Rect) {
        let pos = clamp_pos(pos, bounds);
        match (self.rect, self.hit_test(pos)) {
            (Some(anchor), HitTest::Handle(handle)) => {
                self.drag = Some(DragMode::Resizing { handle, anchor });
            }
            (Some(rect), HitTest::Body) => {
                self.drag = Some(DragMode::Moving {
                    offset: pos - rect.min,
                    size: rect.size(),
                });
            }
            _ => {
                self.rect = Some(Rect::from_two_pos(pos, pos));
                self.drag = Some(DragMode::Creating { anchor: pos });
            }
        }
    }

    pub(super) fn update_drag(&mut self, pos: Pos2, bounds: Rect) {
        let Some(mode) = self.drag else {
            return;
        };
        let pos = clamp_pos(pos, bounds);
        self.rect = Some(match mode {
            DragMode::Creating { anchor } => Rect::from_two_pos(anchor, pos),
            DragMode::Moving { offset, size } => {
                let max_min = pos2(
                    (bounds.max.x - size.x).max(bounds.min.x),
                    (bounds.max.y - size.y).max(bounds.min.y),
                );
                let min = pos2(
                    (pos.x - offset.x).clamp(bounds.min.x, max_min.x),
                    (pos.y - offset.y).clamp(bounds.min.y, max_min.y),
                );
                Rect::from_min_size(min, size)
            }
            DragMode::Resizing { handle, anchor } => resize_rect(anchor, handle, pos),
        });
    }

    pub(super) fn end_drag(&mut self) {
        self.drag = None;
        if let Some(rect) = self.rect
            && (rect.width() < MIN_SELECTION_PT || rect.height() < MIN_SELECTION_PT)
        {
            self.rect = None;
        }
    }

    pub(super) fn pixel_rect(
        &self,
        bounds: Rect,
        pixel_width: u32,
        pixel_height: u32,
    ) -> Option<PixelRect> {
        to_pixel_rect(self.rect?, bounds, pixel_width, pixel_height)
    }
}

fn clamp_pos(pos: Pos2, bounds: Rect) -> Pos2 {
    pos2(
        pos.x.clamp(bounds.min.x, bounds.max.x),
        pos.y.clamp(bounds.min.y, bounds.max.y),
    )
}

fn resize_rect(anchor: Rect, handle: Handle, pos: Pos2) -> Rect {
    match handle {
        Handle::NorthWest => Rect::from_two_pos(anchor.right_bottom(), pos),
        Handle::NorthEast => Rect::from_two_pos(anchor.left_bottom(), pos),
        Handle::SouthEast => Rect::from_two_pos(anchor.left_top(), pos),
        Handle::SouthWest => Rect::from_two_pos(anchor.right_top(), pos),
        Handle::North => Rect::from_min_max(
            pos2(anchor.min.x, pos.y.min(anchor.max.y)),
            pos2(anchor.max.x, pos.y.max(anchor.max.y)),
        ),
        Handle::South => Rect::from_min_max(
            pos2(anchor.min.x, pos.y.min(anchor.min.y)),
            pos2(anchor.max.x, pos.y.max(anchor.min.y)),
        ),
        Handle::West => Rect::from_min_max(
            pos2(pos.x.min(anchor.max.x), anchor.min.y),
            pos2(pos.x.max(anchor.max.x), anchor.max.y),
        ),
        Handle::East => Rect::from_min_max(
            pos2(pos.x.min(anchor.min.x), anchor.min.y),
            pos2(pos.x.max(anchor.min.x), anchor.max.y),
        ),
    }
}

pub(super) fn to_pixel_pos(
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

pub(super) fn from_pixel_rect(
    rect: PixelRect,
    bounds: Rect,
    pixel_width: u32,
    pixel_height: u32,
) -> Option<Rect> {
    if bounds.width() <= 0.0 || bounds.height() <= 0.0 || pixel_width == 0 || pixel_height == 0 {
        return None;
    }
    let inv_x = bounds.width() / pixel_width as f32;
    let inv_y = bounds.height() / pixel_height as f32;
    Some(Rect::from_min_max(
        pos2(
            bounds.min.x + rect.x as f32 * inv_x,
            bounds.min.y + rect.y as f32 * inv_y,
        ),
        pos2(
            bounds.min.x + (rect.x + rect.width) as f32 * inv_x,
            bounds.min.y + (rect.y + rect.height) as f32 * inv_y,
        ),
    ))
}

fn to_pixel_rect(
    rect: Rect,
    bounds: Rect,
    pixel_width: u32,
    pixel_height: u32,
) -> Option<PixelRect> {
    if bounds.width() <= 0.0 || bounds.height() <= 0.0 || pixel_width == 0 || pixel_height == 0 {
        return None;
    }

    let scale_x = pixel_width as f32 / bounds.width();
    let scale_y = pixel_height as f32 / bounds.height();
    let x0 = ((rect.min.x - bounds.min.x) * scale_x)
        .round()
        .clamp(0.0, pixel_width as f32) as u32;
    let y0 = ((rect.min.y - bounds.min.y) * scale_y)
        .round()
        .clamp(0.0, pixel_height as f32) as u32;
    let x1 = ((rect.max.x - bounds.min.x) * scale_x)
        .round()
        .clamp(0.0, pixel_width as f32) as u32;
    let y1 = ((rect.max.y - bounds.min.y) * scale_y)
        .round()
        .clamp(0.0, pixel_height as f32) as u32;

    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    Some(PixelRect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_logical_cursor_and_round_trips_pixel_rect_on_retina() {
        let bounds = Rect::from_min_size(Pos2::ZERO, Vec2::new(1470.0, 956.0));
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

        let px = PixelRect {
            x: 201,
            y: 103,
            width: 801,
            height: 499,
        };
        let logical = from_pixel_rect(px, bounds, 2940, 1912).unwrap();
        assert_eq!(to_pixel_rect(logical, bounds, 2940, 1912), Some(px));
    }

    #[test]
    fn maps_logical_selection_to_retina_pixels() {
        let bounds = Rect::from_min_size(Pos2::ZERO, Vec2::new(1470.0, 956.0));
        let sel = Rect::from_min_max(pos2(100.0, 50.0), pos2(500.5, 300.0));
        let px = to_pixel_rect(sel, bounds, 2940, 1912).unwrap();
        assert_eq!(
            px,
            PixelRect {
                x: 200,
                y: 100,
                width: 801,
                height: 500,
            }
        );
    }

    #[test]
    fn clamps_and_rejects_empty_pixel_rect() {
        let bounds = Rect::from_min_size(Pos2::ZERO, Vec2::new(1920.0, 1080.0));
        let full = Rect::from_min_max(pos2(-10.0, -5.0), pos2(2000.0, 1200.0));
        assert_eq!(
            to_pixel_rect(full, bounds, 2880, 1620),
            Some(PixelRect {
                x: 0,
                y: 0,
                width: 2880,
                height: 1620,
            })
        );
        assert_eq!(
            to_pixel_rect(
                Rect::from_two_pos(pos2(10.0, 10.0), pos2(10.0, 10.0)),
                bounds,
                2880,
                1620
            ),
            None
        );
    }

    #[test]
    fn resize_flips_across_opposite_edge_and_clamps() {
        let bounds = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 800.0));
        let mut state = SelectionState::default();
        state.begin_drag(pos2(100.0, 100.0), bounds);
        state.update_drag(pos2(300.0, 250.0), bounds);
        state.end_drag();

        // Grab East edge and drag past West edge (x=100 -> x=40).
        state.begin_drag(pos2(300.0, 175.0), bounds);
        state.update_drag(pos2(40.0, 175.0), bounds);
        state.end_drag();

        assert_eq!(
            state.rect(),
            Some(Rect::from_min_max(pos2(40.0, 100.0), pos2(100.0, 250.0)))
        );
    }

    #[test]
    fn show_loupe_tracks_aiming_and_resize_states() {
        let bounds = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 800.0));
        let mut state = SelectionState::default();
        assert!(state.show_loupe());

        state.begin_drag(pos2(100.0, 100.0), bounds);
        assert!(state.show_loupe());
        state.update_drag(pos2(300.0, 250.0), bounds);
        state.end_drag();
        assert!(!state.show_loupe());

        // Moving body hides loupe.
        state.begin_drag(pos2(200.0, 175.0), bounds);
        assert!(!state.show_loupe());
        state.end_drag();

        // Resizing handle shows loupe again.
        state.begin_drag(pos2(300.0, 250.0), bounds);
        assert!(state.show_loupe());
        state.end_drag();
        assert!(!state.show_loupe());
    }
}
