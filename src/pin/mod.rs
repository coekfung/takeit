#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

use std::sync::Arc;

use anyhow::Result;

use crate::capture::{MonitorGeometry, PixelRect};
use crate::export::CroppedImage;

#[cfg(target_os = "macos")]
use macos::PlatformPin;
#[cfg(target_os = "windows")]
use windows::PlatformPin;

pub(crate) const FOCUS_BORDER_RGB: (u8, u8, u8) = (14, 165, 233);
pub(crate) const FOCUS_BORDER_WIDTH: f64 = 2.0;
pub(crate) const RESIZE_MARGIN: f64 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinEvent {
    Copy,
    Save,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(isize)]
pub(crate) enum MenuCommand {
    Copy = 1,
    Save = 2,
    ResetSize = 3,
    Close = 4,
}

impl MenuCommand {
    pub(crate) fn from_tag(tag: isize) -> Option<Self> {
        match tag {
            1 => Some(Self::Copy),
            2 => Some(Self::Save),
            3 => Some(Self::ResetSize),
            4 => Some(Self::Close),
            _ => None,
        }
    }
}

pub struct Pin {
    _window: PlatformPin,
    image: CroppedImage,
}

impl Pin {
    pub fn open(
        image: CroppedImage,
        monitor: MonitorGeometry,
        region: PixelRect,
        on_event: Arc<dyn Fn(PinEvent) + Send + Sync>,
    ) -> Result<Self> {
        let window = PlatformPin::new(&image, monitor, region, on_event)?;
        Ok(Self {
            _window: window,
            image,
        })
    }

    pub fn image(&self) -> &CroppedImage {
        &self.image
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResizeEdge {
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Top-left origin rectangle (`left < right`, `top < bottom`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PinRect {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl PinRect {
    pub(crate) fn width(self) -> f64 {
        self.right - self.left
    }

    pub(crate) fn height(self) -> f64 {
        self.bottom - self.top
    }

    pub(crate) fn center_x(self) -> f64 {
        (self.left + self.right) * 0.5
    }

    pub(crate) fn center_y(self) -> f64 {
        (self.top + self.bottom) * 0.5
    }
}

pub(crate) fn hit_test_edge(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    margin: f64,
) -> Option<ResizeEdge> {
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let m = margin.min(width / 4.0).min(height / 4.0);
    let left = x <= m;
    let right = x >= width - m;
    let top = y <= m;
    let bottom = y >= height - m;

    match (left, right, top, bottom) {
        (true, _, true, _) => Some(ResizeEdge::TopLeft),
        (_, true, true, _) => Some(ResizeEdge::TopRight),
        (true, _, _, true) => Some(ResizeEdge::BottomLeft),
        (_, true, _, true) => Some(ResizeEdge::BottomRight),
        (true, _, _, _) => Some(ResizeEdge::Left),
        (_, true, _, _) => Some(ResizeEdge::Right),
        (_, _, true, _) => Some(ResizeEdge::Top),
        (_, _, _, true) => Some(ResizeEdge::Bottom),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn candidate_size_from_delta(
    start: PinRect,
    edge: ResizeEdge,
    dx: f64,
    dy: f64,
) -> (f64, f64) {
    let w = start.width();
    let h = start.height();
    match edge {
        ResizeEdge::Left => (w - dx, h),
        ResizeEdge::Right => (w + dx, h),
        ResizeEdge::Top => (w, h - dy),
        ResizeEdge::Bottom => (w, h + dy),
        ResizeEdge::TopLeft => (w - dx, h - dy),
        ResizeEdge::TopRight => (w + dx, h - dy),
        ResizeEdge::BottomLeft => (w - dx, h + dy),
        ResizeEdge::BottomRight => (w + dx, h + dy),
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn candidate_size_from_rect(
    start: PinRect,
    edge: ResizeEdge,
    proposed: PinRect,
) -> (f64, f64) {
    match edge {
        ResizeEdge::Left => (start.right - proposed.left, start.height()),
        ResizeEdge::Right => (proposed.right - start.left, start.height()),
        ResizeEdge::Top => (start.width(), start.bottom - proposed.top),
        ResizeEdge::Bottom => (start.width(), proposed.bottom - start.top),
        ResizeEdge::TopLeft => (start.right - proposed.left, start.bottom - proposed.top),
        ResizeEdge::TopRight => (proposed.right - start.left, start.bottom - proposed.top),
        ResizeEdge::BottomLeft => (start.right - proposed.left, proposed.bottom - start.top),
        ResizeEdge::BottomRight => (proposed.right - start.left, proposed.bottom - start.top),
    }
}

pub(crate) fn resize_proportional(
    start: PinRect,
    edge: ResizeEdge,
    cand_w: f64,
    cand_h: f64,
    base_w: f64,
    base_h: f64,
) -> PinRect {
    let aspect = base_w / base_h;
    let (min_w, min_h) = min_size_for(base_w, base_h);

    let (w, h) = match edge {
        ResizeEdge::Left | ResizeEdge::Right => {
            let w = cand_w.max(min_w);
            (w, w / aspect)
        }
        ResizeEdge::Top | ResizeEdge::Bottom => {
            let h = cand_h.max(min_h);
            (h * aspect, h)
        }
        ResizeEdge::TopLeft
        | ResizeEdge::TopRight
        | ResizeEdge::BottomLeft
        | ResizeEdge::BottomRight => {
            let h = ((cand_w * aspect + cand_h) / (aspect * aspect + 1.0)).max(min_h);
            (h * aspect, h)
        }
    };

    match edge {
        ResizeEdge::Left => {
            let top = start.center_y() - h * 0.5;
            PinRect {
                left: start.right - w,
                top,
                right: start.right,
                bottom: top + h,
            }
        }
        ResizeEdge::Right => {
            let top = start.center_y() - h * 0.5;
            PinRect {
                left: start.left,
                top,
                right: start.left + w,
                bottom: top + h,
            }
        }
        ResizeEdge::Top => {
            let left = start.center_x() - w * 0.5;
            PinRect {
                left,
                top: start.bottom - h,
                right: left + w,
                bottom: start.bottom,
            }
        }
        ResizeEdge::Bottom => {
            let left = start.center_x() - w * 0.5;
            PinRect {
                left,
                top: start.top,
                right: left + w,
                bottom: start.top + h,
            }
        }
        ResizeEdge::TopLeft => PinRect {
            left: start.right - w,
            top: start.bottom - h,
            right: start.right,
            bottom: start.bottom,
        },
        ResizeEdge::TopRight => PinRect {
            left: start.left,
            top: start.bottom - h,
            right: start.left + w,
            bottom: start.bottom,
        },
        ResizeEdge::BottomLeft => PinRect {
            left: start.right - w,
            top: start.top,
            right: start.right,
            bottom: start.top + h,
        },
        ResizeEdge::BottomRight => PinRect {
            left: start.left,
            top: start.top,
            right: start.left + w,
            bottom: start.top + h,
        },
    }
}

pub(crate) fn reset_size_centered(current: PinRect, target_w: f64, target_h: f64) -> PinRect {
    let left = current.center_x() - target_w * 0.5;
    let top = current.center_y() - target_h * 0.5;
    PinRect {
        left,
        top,
        right: left + target_w,
        bottom: top + target_h,
    }
}

fn min_size_for(base_w: f64, base_h: f64) -> (f64, f64) {
    let aspect = base_w / base_h;
    let min_h_from_small = 24.0_f64.min(base_h);
    let min_w_from_small = 24.0_f64.min(base_w);
    let min_h_from_large = if aspect >= 1.0 {
        48.0_f64.min(base_w) / aspect
    } else {
        48.0_f64.min(base_h)
    };
    let min_h = min_h_from_small
        .max(min_w_from_small / aspect)
        .max(min_h_from_large);
    (min_h * aspect, min_h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_detects_edges_corners_and_body() {
        assert_eq!(
            hit_test_edge(2.0, 2.0, 200.0, 100.0, 8.0),
            Some(ResizeEdge::TopLeft)
        );
        assert_eq!(
            hit_test_edge(196.0, 96.0, 200.0, 100.0, 8.0),
            Some(ResizeEdge::BottomRight)
        );
        assert_eq!(
            hit_test_edge(100.0, 4.0, 200.0, 100.0, 8.0),
            Some(ResizeEdge::Top)
        );
        assert_eq!(
            hit_test_edge(4.0, 50.0, 200.0, 100.0, 8.0),
            Some(ResizeEdge::Left)
        );
        assert_eq!(hit_test_edge(100.0, 50.0, 200.0, 100.0, 8.0), None);
        // Tiny window shrinks the hit margin so the center stays draggable.
        assert_eq!(hit_test_edge(10.0, 10.0, 20.0, 20.0, 8.0), None);
    }

    #[test]
    fn proportional_resize_preserves_aspect_and_anchor() {
        let start = PinRect {
            left: 100.0,
            top: 50.0,
            right: 300.0,
            bottom: 150.0,
        };
        let next = resize_proportional(start, ResizeEdge::BottomRight, 400.0, 200.0, 200.0, 100.0);
        assert_eq!(next.left, 100.0);
        assert_eq!(next.top, 50.0);
        assert!((next.width() - 400.0).abs() < 1e-6);
        assert!((next.height() - 200.0).abs() < 1e-6);

        let top_left = resize_proportional(start, ResizeEdge::TopLeft, 100.0, 50.0, 200.0, 100.0);
        assert_eq!(top_left.right, 300.0);
        assert_eq!(top_left.bottom, 150.0);
        assert!((top_left.width() / top_left.height() - 2.0).abs() < 1e-6);

        let right = resize_proportional(start, ResizeEdge::Right, 100.0, 100.0, 200.0, 100.0);
        assert_eq!(right.left, 100.0);
        assert!((right.center_y() - start.center_y()).abs() < 1e-6);
        assert!((right.width() - 100.0).abs() < 1e-6);
        assert!((right.height() - 50.0).abs() < 1e-6);
    }

    #[test]
    fn proportional_resize_clamps_minimum_without_inflating_tiny_captures() {
        let start = PinRect {
            left: 0.0,
            top: 0.0,
            right: 200.0,
            bottom: 100.0,
        };
        let clamped = resize_proportional(start, ResizeEdge::BottomRight, 5.0, 5.0, 200.0, 100.0);
        assert!((clamped.width() - 48.0).abs() < 1e-6);
        assert!((clamped.height() - 24.0).abs() < 1e-6);

        let tiny = PinRect {
            left: 0.0,
            top: 0.0,
            right: 20.0,
            bottom: 20.0,
        };
        let tiny_clamped = resize_proportional(tiny, ResizeEdge::BottomRight, 5.0, 5.0, 20.0, 20.0);
        assert!((tiny_clamped.width() - 20.0).abs() < 1e-6);
        assert!((tiny_clamped.height() - 20.0).abs() < 1e-6);
    }

    #[test]
    fn reset_size_preserves_center() {
        let current = PinRect {
            left: 100.0,
            top: 100.0,
            right: 500.0,
            bottom: 300.0,
        };
        let reset = reset_size_centered(current, 200.0, 100.0);
        assert!((reset.center_x() - current.center_x()).abs() < 1e-6);
        assert!((reset.center_y() - current.center_y()).abs() < 1e-6);
        assert!((reset.width() - 200.0).abs() < 1e-6);
        assert!((reset.height() - 100.0).abs() < 1e-6);
    }
}
