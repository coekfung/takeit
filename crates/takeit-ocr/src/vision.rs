use anyhow::{Context, Result, anyhow};
use objc2::AnyThread;
use objc2::rc::autoreleasepool;
use objc2_core_foundation::{CFData, CFRetained, CGRect};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo,
};
use objc2_foundation::{NSArray, NSDictionary, NSRange};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRecognizedText, VNRequest,
    VNRequestTextRecognitionLevel,
};

use crate::document::interpolate_char_rects;
use crate::{NormRect, OcrBackend, OcrLine};

/// macOS Vision.framework OCR backend.
#[derive(Debug, Default, Clone, Copy)]
pub struct VisionOcr;

impl OcrBackend for VisionOcr {
    fn recognize_lines(&self, width: u32, height: u32, rgba: &[u8]) -> Result<Vec<OcrLine>> {
        autoreleasepool(|_| recognize_in_pool(width, height, rgba))
    }
}

fn recognize_in_pool(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<OcrLine>> {
    let cg_image = build_cg_image(width, height, rgba)?;

    let request = VNRecognizeTextRequest::new();
    request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
    request.setUsesLanguageCorrection(true);
    request.setAutomaticallyDetectsLanguage(true);

    let options = NSDictionary::new();
    let handler = unsafe {
        VNImageRequestHandler::initWithCGImage_options(
            VNImageRequestHandler::alloc(),
            &cg_image,
            &options,
        )
    };
    let req_ref: &VNRequest = request.as_ref();
    let requests = NSArray::from_slice(&[req_ref]);
    handler
        .performRequests_error(&requests)
        .map_err(|err| anyhow!("Vision OCR failed: {err}"))?;

    let Some(results) = request.results() else {
        return Ok(Vec::new());
    };

    let mut lines = Vec::with_capacity(results.count());
    for i in 0..results.count() {
        let obs = results.objectAtIndex(i);
        let candidates = obs.topCandidates(1);
        if candidates.count() == 0 {
            continue;
        }
        let candidate = candidates.objectAtIndex(0);
        let text = candidate.string().to_string();
        if text.is_empty() {
            continue;
        }
        let line_rect = vision_rect_to_norm(unsafe { obs.boundingBox() });
        let char_rects = extract_char_rects(&candidate, &text, line_rect);
        lines.push(OcrLine {
            text,
            rect: line_rect,
            char_rects,
        });
    }
    Ok(lines)
}

fn extract_char_rects(
    candidate: &VNRecognizedText,
    text: &str,
    line_rect: NormRect,
) -> Vec<NormRect> {
    let count = text.chars().count();
    let fallback = interpolate_char_rects(line_rect, count);
    let mut rects = Vec::with_capacity(count);
    let mut has_exact = Vec::with_capacity(count);
    let mut utf16_offset = 0;

    for (idx, ch) in text.chars().enumerate() {
        let len16 = ch.len_utf16();
        let exact =
            unsafe { candidate.boundingBoxForRange_error(NSRange::new(utf16_offset, len16)) }
                .ok()
                .map(|box_obs| vision_rect_to_norm(unsafe { box_obs.boundingBox() }))
                .filter(|r| r.width > 0.0 && r.height > 0.0);
        has_exact.push(exact.is_some());
        rects.push(exact.unwrap_or(fallback[idx]));
        utf16_offset += len16;
    }
    subdivide_shared_char_rects(&mut rects);
    for i in 1..rects.len().saturating_sub(1) {
        if !has_exact[i] && has_exact[i - 1] && has_exact[i + 1] {
            let left = rects[i - 1].right();
            let right = rects[i + 1].x;
            if right >= left {
                rects[i] = NormRect::from_edges(left, line_rect.y, right, line_rect.bottom());
            }
        }
    }
    rects
}

/// Subdivide consecutive characters that share an identical word-level bounding box
/// (Vision `boundingBoxForRange` on Latin tokens) into per-character slices.
fn subdivide_shared_char_rects(rects: &mut [NormRect]) {
    let mut i = 0;
    while i < rects.len() {
        let base = rects[i];
        let mut end = i + 1;
        while end < rects.len()
            && (rects[end].x - base.x).abs() < 1e-4
            && (rects[end].width - base.width).abs() < 1e-4
        {
            end += 1;
        }
        let len = end - i;
        if len > 1 {
            let step = base.width / len as f32;
            for (k, r) in rects[i..end].iter_mut().enumerate() {
                r.x = base.x + step * k as f32;
                r.width = step;
            }
        }
        i = end;
    }
}

fn vision_rect_to_norm(r: CGRect) -> NormRect {
    let left = r.origin.x as f32;
    let top = (1.0 - r.origin.y - r.size.height) as f32;
    let right = (r.origin.x + r.size.width) as f32;
    let bottom = (1.0 - r.origin.y) as f32;
    NormRect::from_edges(left, top, right, bottom)
}

fn build_cg_image(width: u32, height: u32, rgba: &[u8]) -> Result<CFRetained<CGImage>> {
    let data = CFData::from_bytes(rgba);
    let provider =
        CGDataProvider::with_cf_data(Some(&data)).context("failed to create CGDataProvider")?;
    let color_space =
        CGColorSpace::new_device_rgb().context("failed to create device RGB color space")?;
    let bitmap_info =
        CGBitmapInfo(CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::NoneSkipLast.0);
    let bytes_per_row = width as usize * 4;
    unsafe {
        CGImage::new(
            width as usize,
            height as usize,
            8,
            32,
            bytes_per_row,
            Some(&color_space),
            bitmap_info,
            Some(&provider),
            std::ptr::null(),
            true,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
    .context("failed to create CGImage for OCR")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subdivide_shared_char_rects_splits_word_level_runs() {
        let word_a = NormRect {
            x: 0.0,
            y: 0.1,
            width: 0.3,
            height: 0.1,
        };
        let space = NormRect {
            x: 0.3,
            y: 0.1,
            width: 0.05,
            height: 0.1,
        };
        let word_b = NormRect {
            x: 0.35,
            y: 0.1,
            width: 0.2,
            height: 0.1,
        };
        let mut rects = vec![word_a, word_a, word_a, space, word_b, word_b];
        subdivide_shared_char_rects(&mut rects);

        assert!((rects[0].x - 0.0).abs() < 1e-5);
        assert!((rects[0].width - 0.1).abs() < 1e-5);
        assert!((rects[2].x - 0.2).abs() < 1e-5);
        assert!((rects[3].x - 0.3).abs() < 1e-5);
        assert!((rects[3].width - 0.05).abs() < 1e-5);
        assert!((rects[4].x - 0.35).abs() < 1e-5);
        assert!((rects[5].x - 0.45).abs() < 1e-5);
    }
}
