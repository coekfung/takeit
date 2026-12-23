mod document;
#[cfg(any(target_os = "windows", feature = "ort"))]
mod ort;
#[cfg(all(target_os = "macos", not(feature = "ort")))]
mod vision;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
compile_error!("takeit-ocr currently supports macOS and Windows");

use anyhow::{Context, Result, bail};

pub use document::{NormRect, OcrDocument, OcrLine, TextCursor, TextSelection};

/// Run OCR using the default backend for the current build
/// (`vision` on macOS, `ort` on Windows or when the `ort` feature is enabled).
pub fn recognize(width: u32, height: u32, rgba: &[u8]) -> Result<OcrDocument> {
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

    #[cfg(any(target_os = "windows", feature = "ort"))]
    use ort as backend;
    #[cfg(all(target_os = "macos", not(feature = "ort")))]
    use vision as backend;

    let mut lines = backend::recognize_lines(width, height, rgba)?;
    document::sort_lines_reading_order(&mut lines);
    Ok(OcrDocument { lines })
}
