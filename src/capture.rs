use anyhow::Result;
use tracing::error;

use crate::export::CroppedImage;
use crate::geometry::{MonitorGeometry, PixelRect};
use crate::ui::{CompleteKind, UiAction};

pub enum CaptureOutcome {
    Cancel,
    Copy(CroppedImage),
    Save(CroppedImage),
    Pin {
        image: CroppedImage,
        monitor: MonitorGeometry,
        region: PixelRect,
    },
}

pub(crate) fn finish_action(
    action: UiAction,
    monitor: MonitorGeometry,
    crop: impl FnOnce(PixelRect) -> Result<CroppedImage>,
) -> CaptureOutcome {
    match action {
        UiAction::Cancel => CaptureOutcome::Cancel,
        UiAction::Complete { kind, region } => match crop(region) {
            Ok(image) => match kind {
                CompleteKind::Copy => CaptureOutcome::Copy(image),
                CompleteKind::Save => CaptureOutcome::Save(image),
                CompleteKind::Pin => CaptureOutcome::Pin {
                    image,
                    monitor,
                    region,
                },
            },
            Err(err) => {
                error!("failed to crop screenshot: {err:#}");
                CaptureOutcome::Cancel
            }
        },
    }
}
