mod document;
#[cfg(any(target_os = "windows", feature = "ort"))]
mod ort;
#[cfg(target_os = "macos")]
mod vision;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
compile_error!("takeit-ocr currently supports macOS and Windows");

use anyhow::{Context, Result, bail};

pub use document::{NormRect, OcrDocument, OcrLine, TextCursor, TextSelection};
#[cfg(any(target_os = "windows", feature = "ort"))]
pub use ort::OrtOcr;
#[cfg(target_os = "macos")]
pub use vision::VisionOcr;

/// Pluggable OCR recognition backend returning raw lines in normalized coordinates.
pub trait OcrBackend: Send + Sync {
    fn recognize_lines(&self, width: u32, height: u32, rgba: &[u8]) -> Result<Vec<OcrLine>>;

    /// Validate an RGBA8 buffer, run recognition, and sort lines into reading order.
    fn recognize(&self, width: u32, height: u32, rgba: &[u8]) -> Result<OcrDocument> {
        if width == 0 || height == 0 {
            return Ok(OcrDocument::default());
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .context("OCR image dimensions overflow")?;
        if rgba.len() != expected {
            bail!(
                "OCR RGBA buffer size {} does not match {}x{}",
                rgba.len(),
                width,
                height
            );
        }

        let mut lines = self.recognize_lines(width, height, rgba)?;
        document::sort_lines_reading_order(&mut lines);
        Ok(OcrDocument { lines })
    }
}

/// Run OCR using the default backend for the current build
/// (`VisionOcr` on macOS, `OrtOcr` on Windows or when the `ort` feature is enabled).
pub fn recognize(width: u32, height: u32, rgba: &[u8]) -> Result<OcrDocument> {
    #[cfg(any(target_os = "windows", feature = "ort"))]
    {
        let backend = ort::cached_default()?;
        backend.recognize(width, height, rgba)
    }
    #[cfg(all(target_os = "macos", not(feature = "ort")))]
    {
        VisionOcr.recognize(width, height, rgba)
    }
}
