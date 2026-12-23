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

use crate::{NormRect, OcrLine};

pub(crate) fn recognize_lines(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<OcrLine>> {
    autoreleasepool(|_| recognize_in_pool(width, height, rgba))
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
    let mut exact = Vec::with_capacity(text.chars().count());
    let mut utf16_offset = 0;

    for ch in text.chars() {
        let len16 = ch.len_utf16();
        let rect =
            unsafe { candidate.boundingBoxForRange_error(NSRange::new(utf16_offset, len16)) }
                .ok()
                .map(|box_obs| vision_rect_to_norm(unsafe { box_obs.boundingBox() }))
                .filter(|r| r.width > 0.0 && r.height > 0.0);
        exact.push(rect);
        utf16_offset += len16;
    }
    finalize_char_rects(&exact, line_rect)
}

/// Subdivide consecutive exact characters sharing a word-level bounding box, then
/// monotonically interpolate maximal unboxed runs between neighbor bounds or line edges.
fn finalize_char_rects(exact: &[Option<NormRect>], line_rect: NormRect) -> Vec<NormRect> {
    let len = exact.len();
    let mut rects: Vec<NormRect> = exact.iter().map(|r| r.unwrap_or(line_rect)).collect();

    let mut i = 0;
    while i < len {
        if exact[i].is_none() {
            i += 1;
            continue;
        }
        let base = rects[i];
        let mut end = i + 1;
        while end < len
            && exact[end].is_some()
            && (rects[end].x - base.x).abs() < 1e-4
            && (rects[end].width - base.width).abs() < 1e-4
        {
            end += 1;
        }
        let run_len = end - i;
        if run_len > 1 {
            let step = base.width / run_len as f32;
            for (k, r) in rects[i..end].iter_mut().enumerate() {
                r.x = base.x + step * k as f32;
                r.width = step;
            }
        }
        i = end;
    }

    let mut s = 0;
    while s < len {
        if exact[s].is_some() {
            s += 1;
            continue;
        }
        let mut e = s + 1;
        while e < len && exact[e].is_none() {
            e += 1;
        }
        let (left, right) = match (s > 0, e < len) {
            (true, true) => {
                let l = rects[s - 1].right();
                let r = rects[e].x;
                if r >= l {
                    (l, r)
                } else {
                    let m = (l + r) * 0.5;
                    (m, m)
                }
            }
            (false, true) => {
                let r = rects[e].x;
                (line_rect.x.min(r), r)
            }
            (true, false) => {
                let l = rects[s - 1].right();
                (l, line_rect.right().max(l))
            }
            (false, false) => (line_rect.x, line_rect.right()),
        };
        let span = NormRect::from_edges(left, line_rect.y, right, line_rect.bottom());
        let step = span.width / (e - s) as f32;
        for (k, r) in rects[s..e].iter_mut().enumerate() {
            *r = NormRect {
                x: span.x + step * k as f32,
                width: step,
                ..span
            };
        }
        s = e;
    }

    rects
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
    fn finalize_char_rects_splits_shared_runs_and_interpolates_gaps() {
        let line_rect = NormRect {
            x: 0.0,
            y: 0.1,
            width: 1.0,
            height: 0.1,
        };
        let word_a = NormRect {
            x: 0.2,
            y: 0.1,
            width: 0.3,
            height: 0.1,
        };
        let word_b = NormRect {
            x: 0.7,
            y: 0.1,
            width: 0.2,
            height: 0.1,
        };
        // Leading run (2), word_a (3), multi-char interior gap (2), word_b (2), trailing run (2).
        let exact = vec![
            None,
            None,
            Some(word_a),
            Some(word_a),
            Some(word_a),
            None,
            None,
            Some(word_b),
            Some(word_b),
            None,
            None,
        ];
        let rects = finalize_char_rects(&exact, line_rect);

        assert!((rects[0].x - 0.0).abs() < 1e-5);
        assert!((rects[1].x - 0.1).abs() < 1e-5);
        assert!((rects[2].x - 0.2).abs() < 1e-5);
        assert!((rects[2].width - 0.1).abs() < 1e-5);
        assert!((rects[4].x - 0.4).abs() < 1e-5);
        assert!((rects[5].x - 0.5).abs() < 1e-5);
        assert!((rects[5].width - 0.1).abs() < 1e-5);
        assert!((rects[6].x - 0.6).abs() < 1e-5);
        assert!((rects[7].x - 0.7).abs() < 1e-5);
        assert!((rects[8].x - 0.8).abs() < 1e-5);
        assert!((rects[9].x - 0.9).abs() < 1e-5);
        assert!((rects[10].x - 0.95).abs() < 1e-5);

        for w in rects.windows(2) {
            assert!(w[0].center_x() <= w[1].center_x());
        }

        // Overlapping neighbors around an unboxed gap stay monotonic at their midpoint.
        let left = NormRect {
            x: 0.1,
            width: 0.32,
            ..line_rect
        };
        let right = NormRect {
            x: 0.38,
            width: 0.3,
            ..line_rect
        };
        let overlap = finalize_char_rects(&[Some(left), None, None, Some(right)], line_rect);
        assert!((overlap[1].x - 0.40).abs() < 1e-5);
        assert!((overlap[2].x - 0.40).abs() < 1e-5);
        for w in overlap.windows(2) {
            assert!(w[0].center_x() <= w[1].center_x());
        }
    }
}
