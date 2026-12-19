pub const FOCUS_BORDER_RGB: (u8, u8, u8) = (14, 165, 233);
pub const FOCUS_BORDER_WIDTH: f64 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinEvent {
    Copy,
    Save,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(isize)]
pub enum MenuCommand {
    Copy = 1,
    Save = 2,
    ResetSize = 3,
    Close = 4,
}

impl MenuCommand {
    pub fn from_tag(tag: isize) -> Option<Self> {
        match tag {
            1 => Some(Self::Copy),
            2 => Some(Self::Save),
            3 => Some(Self::ResetSize),
            4 => Some(Self::Close),
            _ => None,
        }
    }
}

pub fn min_size_for(base_w: f64, base_h: f64) -> (f64, f64) {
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
    fn min_size_preserves_aspect_without_inflating_tiny_captures() {
        let (w, h) = min_size_for(200.0, 100.0);
        assert!((w - 48.0).abs() < 1e-6);
        assert!((h - 24.0).abs() < 1e-6);

        let (tw, th) = min_size_for(20.0, 20.0);
        assert!((tw - 20.0).abs() < 1e-6);
        assert!((th - 20.0).abs() < 1e-6);
    }
}
