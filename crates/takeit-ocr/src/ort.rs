use std::collections::VecDeque;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::TensorRef;

use crate::{NormRect, OcrBackend, OcrLine};

const DET_MAX_SIDE: u32 = 1280;
const DET_THRESH: f32 = 0.3;
const DET_BOX_THRESH: f32 = 0.5;
const DET_UNCLIP_RATIO: f32 = 1.5;
const DET_MIN_BOX_PX: usize = 3;
const DET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const DET_STD: [f32; 3] = [0.229, 0.224, 0.225];

const REC_HEIGHT: usize = 48;
const REC_MAX_WIDTH: usize = 2048;
const REC_BATCH_SIZE: usize = 6;
const REC_SCORE_THRESH: f32 = 0.5;

const DET_CANDIDATES: &[&str] = &[
    "det.onnx",
    "ch_PP-OCRv5_mobile_det.onnx",
    "ch_PP-OCRv4_mobile_det.onnx",
];
const REC_CANDIDATES: &[&str] = &[
    "rec.onnx",
    "ch_PP-OCRv5_rec_mobile_infer.onnx",
    "ch_PP-OCRv4_rec_infer.onnx",
];
const DICT_CANDIDATES: &[&str] = &["dict.txt", "ppocrv5_dict.txt", "ppocr_keys_v1.txt"];

/// ONNX Runtime PP-OCR (det + rec) backend.
pub struct OrtOcr {
    det: Mutex<Session>,
    rec: Mutex<Session>,
    dict: Vec<String>,
}

impl OrtOcr {
    /// Load PP-OCR `det` and `rec` ONNX models (plus dictionary) from `dir`.
    pub fn from_dir(dir: &Path) -> Result<Self> {
        let det_path = find_file(dir, DET_CANDIDATES)
            .with_context(|| format!("missing PP-OCR det model in {}", dir.display()))?;
        let rec_path = find_file(dir, REC_CANDIDATES)
            .with_context(|| format!("missing PP-OCR rec model in {}", dir.display()))?;

        let det = build_session(&det_path)?;
        let rec = build_session(&rec_path)?;
        let dict = load_dict(&rec, dir)?;

        Ok(Self {
            det: Mutex::new(det),
            rec: Mutex::new(rec),
            dict,
        })
    }

    /// Load PP-OCR models from `TAKEIT_OCR_MODEL_DIR`, app bundle/exe `models/`, or user data dir.
    pub fn load_default() -> Result<Self> {
        let candidates = default_model_dirs();
        for dir in &candidates {
            if find_file(dir, DET_CANDIDATES).is_some() && find_file(dir, REC_CANDIDATES).is_some()
            {
                return Self::from_dir(dir);
            }
        }
        let searched: Vec<String> = candidates.iter().map(|p| p.display().to_string()).collect();
        bail!(
            "PP-OCR models not found (searched: {})",
            searched.join(", ")
        )
    }
}

impl OcrBackend for OrtOcr {
    fn recognize_lines(&self, width: u32, height: u32, rgba: &[u8]) -> Result<Vec<OcrLine>> {
        let boxes = self.detect(width, height, rgba)?;
        if boxes.is_empty() {
            return Ok(Vec::new());
        }
        self.recognize_boxes(width, height, rgba, &boxes)
    }
}

impl OrtOcr {
    fn detect(&self, width: u32, height: u32, rgba: &[u8]) -> Result<Vec<NormRect>> {
        let (det_w, det_h) = det_dimensions(width, height);
        let input = preprocess_det(width as usize, height as usize, rgba, det_w, det_h);

        let mut det = self.det.lock().expect("OCR det session mutex poisoned");
        let tensor = TensorRef::from_array_view(([1, 3, det_h, det_w], input.as_slice()))
            .map_err(|e| anyhow!("failed to build det input tensor: {e}"))?;
        let outputs = det
            .run(ort::inputs![tensor])
            .map_err(|e| anyhow!("det inference failed: {e}"))?;
        let (shape, prob) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| anyhow!("failed to extract det output: {e}"))?;
        if shape.len() != 4 || shape[2] as usize != det_h || shape[3] as usize != det_w {
            bail!("unexpected det output shape: {shape:?}");
        }
        Ok(extract_boxes(prob, det_w, det_h))
    }

    fn recognize_boxes(
        &self,
        width: u32,
        height: u32,
        rgba: &[u8],
        boxes: &[NormRect],
    ) -> Result<Vec<OcrLine>> {
        let img_w = width as usize;
        let img_h = height as usize;

        struct Crop {
            rect: NormRect,
            x0: usize,
            y0: usize,
            w: usize,
            h: usize,
            resized_w: usize,
        }

        let mut crops = Vec::with_capacity(boxes.len());
        for &rect in boxes {
            let x0 = ((rect.x * img_w as f32).floor() as usize).min(img_w.saturating_sub(1));
            let y0 = ((rect.y * img_h as f32).floor() as usize).min(img_h.saturating_sub(1));
            let x1 = ((rect.right() * img_w as f32).ceil() as usize).clamp(x0 + 1, img_w);
            let y1 = ((rect.bottom() * img_h as f32).ceil() as usize).clamp(y0 + 1, img_h);
            let w = x1 - x0;
            let h = y1 - y0;
            let resized_w =
                ((REC_HEIGHT as f32 * w as f32 / h as f32).ceil() as usize).clamp(1, REC_MAX_WIDTH);
            crops.push(Crop {
                rect,
                x0,
                y0,
                w,
                h,
                resized_w,
            });
        }
        // Sort by target width to minimize right-side padding within each batch.
        crops.sort_by_key(|c| c.resized_w);

        let mut rec = self.rec.lock().expect("OCR rec session mutex poisoned");
        let mut lines = Vec::with_capacity(crops.len());

        for chunk in crops.chunks(REC_BATCH_SIZE) {
            let batch = chunk.len();
            let batch_w = chunk.iter().map(|c| c.resized_w).max().unwrap_or(1);
            let plane = REC_HEIGHT * batch_w;
            let sample_stride = 3 * plane;
            let mut input = vec![0.0f32; batch * sample_stride];

            for (b, crop) in chunk.iter().enumerate() {
                preprocess_rec_crop(
                    rgba,
                    img_w,
                    crop.x0,
                    crop.y0,
                    crop.w,
                    crop.h,
                    crop.resized_w,
                    batch_w,
                    &mut input[b * sample_stride..(b + 1) * sample_stride],
                );
            }

            let tensor =
                TensorRef::from_array_view(([batch, 3, REC_HEIGHT, batch_w], input.as_slice()))
                    .map_err(|e| anyhow!("failed to build rec input tensor: {e}"))?;
            let outputs = rec
                .run(ort::inputs![tensor])
                .map_err(|e| anyhow!("rec inference failed: {e}"))?;
            let (shape, logits) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| anyhow!("failed to extract rec output: {e}"))?;
            if shape.len() != 3 || shape[0] as usize != batch {
                bail!("unexpected rec output shape: {shape:?}");
            }
            let steps = shape[1] as usize;
            let classes = shape[2] as usize;

            for (b, crop) in chunk.iter().enumerate() {
                let sample = &logits[b * steps * classes..(b + 1) * steps * classes];
                let valid_steps =
                    ((crop.resized_w as f32 / batch_w as f32) * steps as f32).ceil() as usize;
                let valid_steps = valid_steps.clamp(1, steps);
                if let Some(line) =
                    decode_ctc_line(sample, valid_steps, classes, &self.dict, crop.rect)
                {
                    lines.push(line);
                }
            }
        }
        Ok(lines)
    }
}

pub(crate) fn cached_default() -> Result<Arc<OrtOcr>> {
    static CACHE: Mutex<Option<Arc<OrtOcr>>> = Mutex::new(None);
    let mut guard = CACHE.lock().expect("OCR backend cache mutex poisoned");
    if let Some(backend) = guard.as_ref() {
        return Ok(Arc::clone(backend));
    }
    let backend = Arc::new(OrtOcr::load_default()?);
    *guard = Some(Arc::clone(&backend));
    Ok(backend)
}

fn build_session(path: &Path) -> Result<Session> {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(4))
        .unwrap_or(2);
    Session::builder()
        .map_err(|e| anyhow!("failed to create ONNX session builder: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| anyhow!("failed to set ONNX optimization level: {e}"))?
        .with_intra_threads(threads)
        .map_err(|e| anyhow!("failed to set ONNX thread count: {e}"))?
        .commit_from_file(path)
        .map_err(|e| anyhow!("failed to load ONNX model {}: {e}", path.display()))
}

fn load_dict(rec: &Session, dir: &Path) -> Result<Vec<String>> {
    if let Ok(meta) = rec.metadata()
        && let Some(raw) = meta.custom("character")
    {
        let dict = parse_dict(&raw);
        if !dict.is_empty() {
            return Ok(dict);
        }
    }
    let path = find_file(dir, DICT_CANDIDATES)
        .with_context(|| format!("missing PP-OCR dictionary in {}", dir.display()))?;
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("failed to read dictionary {}", path.display()))?;
    let dict = parse_dict(&raw);
    if dict.is_empty() {
        bail!("PP-OCR dictionary {} is empty", path.display());
    }
    Ok(dict)
}

fn parse_dict(raw: &str) -> Vec<String> {
    let mut lines: Vec<String> = raw
        .lines()
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
        .collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

fn find_file(dir: &Path, names: &[&str]) -> Option<PathBuf> {
    names.iter().map(|n| dir.join(n)).find(|p| p.is_file())
}

fn default_model_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(env_dir) = env::var("TAKEIT_OCR_MODEL_DIR")
        && !env_dir.is_empty()
    {
        dirs.push(PathBuf::from(env_dir));
    }
    if let Ok(exe) = env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        dirs.push(exe_dir.join("models"));
        #[cfg(target_os = "macos")]
        if let Some(contents) = exe_dir.parent() {
            dirs.push(contents.join("Resources").join("models"));
        }
    }
    if let Some(data_dir) = dirs::data_local_dir() {
        dirs.push(data_dir.join("takeit").join("models"));
    }
    dirs
}

fn det_dimensions(width: u32, height: u32) -> (usize, usize) {
    let max_side = width.max(height);
    let scale = if max_side > DET_MAX_SIDE {
        DET_MAX_SIDE as f32 / max_side as f32
    } else {
        1.0
    };
    let round32 = |v: f32| (((v / 32.0).round() as usize).max(1)) * 32;
    (
        round32(width as f32 * scale),
        round32(height as f32 * scale),
    )
}

fn preprocess_det(src_w: usize, src_h: usize, rgba: &[u8], dst_w: usize, dst_h: usize) -> Vec<f32> {
    let plane = dst_w * dst_h;
    let mut out = vec![0.0f32; 3 * plane];
    let scale_x = src_w as f32 / dst_w as f32;
    let scale_y = src_h as f32 / dst_h as f32;

    for y in 0..dst_h {
        let sy = (y as f32 + 0.5) * scale_y - 0.5;
        for x in 0..dst_w {
            let sx = (x as f32 + 0.5) * scale_x - 0.5;
            let [r, g, b] = sample_bilinear_rgb(rgba, src_w, src_h, sx, sy);
            // PaddleOCR det uses BGR channel order with standard ImageNet mean/std.
            let bgr = [b / 255.0, g / 255.0, r / 255.0];
            let idx = y * dst_w + x;
            out[idx] = (bgr[0] - DET_MEAN[0]) / DET_STD[0];
            out[plane + idx] = (bgr[1] - DET_MEAN[1]) / DET_STD[1];
            out[2 * plane + idx] = (bgr[2] - DET_MEAN[2]) / DET_STD[2];
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn preprocess_rec_crop(
    rgba: &[u8],
    img_w: usize,
    x0: usize,
    y0: usize,
    crop_w: usize,
    crop_h: usize,
    resized_w: usize,
    batch_w: usize,
    dst: &mut [f32],
) {
    let plane = REC_HEIGHT * batch_w;
    let scale_x = crop_w as f32 / resized_w as f32;
    let scale_y = crop_h as f32 / REC_HEIGHT as f32;
    let img_h = rgba.len() / (img_w * 4);

    for y in 0..REC_HEIGHT {
        let sy = y0 as f32 + (y as f32 + 0.5) * scale_y - 0.5;
        for x in 0..resized_w {
            let sx = x0 as f32 + (x as f32 + 0.5) * scale_x - 0.5;
            let [r, g, b] = sample_bilinear_rgb(rgba, img_w, img_h, sx, sy);
            let idx = y * batch_w + x;
            dst[idx] = (b / 255.0 - 0.5) / 0.5;
            dst[plane + idx] = (g / 255.0 - 0.5) / 0.5;
            dst[2 * plane + idx] = (r / 255.0 - 0.5) / 0.5;
        }
    }
}

fn sample_bilinear_rgb(rgba: &[u8], w: usize, h: usize, sx: f32, sy: f32) -> [f32; 3] {
    let x = sx.clamp(0.0, (w - 1) as f32);
    let y = sy.clamp(0.0, (h - 1) as f32);
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;

    let p00 = (y0 * w + x0) * 4;
    let p10 = (y0 * w + x1) * 4;
    let p01 = (y1 * w + x0) * 4;
    let p11 = (y1 * w + x1) * 4;

    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;

    [
        rgba[p00] as f32 * w00
            + rgba[p10] as f32 * w10
            + rgba[p01] as f32 * w01
            + rgba[p11] as f32 * w11,
        rgba[p00 + 1] as f32 * w00
            + rgba[p10 + 1] as f32 * w10
            + rgba[p01 + 1] as f32 * w01
            + rgba[p11 + 1] as f32 * w11,
        rgba[p00 + 2] as f32 * w00
            + rgba[p10 + 2] as f32 * w10
            + rgba[p01 + 2] as f32 * w01
            + rgba[p11 + 2] as f32 * w11,
    ]
}

fn extract_boxes(prob: &[f32], w: usize, h: usize) -> Vec<NormRect> {
    let mut visited = vec![false; w * h];
    let mut queue = VecDeque::new();
    let mut boxes = Vec::new();
    let inv_w = 1.0 / w as f32;
    let inv_h = 1.0 / h as f32;

    for sy in 0..h {
        for sx in 0..w {
            let start = sy * w + sx;
            if visited[start] || prob[start] <= DET_THRESH {
                continue;
            }
            visited[start] = true;
            queue.push_back((sx, sy));

            let mut min_x = sx;
            let mut max_x = sx;
            let mut min_y = sy;
            let mut max_y = sy;
            let mut sum = 0.0f32;
            let mut count = 0usize;

            while let Some((x, y)) = queue.pop_front() {
                sum += prob[y * w + x];
                count += 1;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);

                if x > 0 {
                    let n = y * w + (x - 1);
                    if !visited[n] && prob[n] > DET_THRESH {
                        visited[n] = true;
                        queue.push_back((x - 1, y));
                    }
                }
                if x + 1 < w {
                    let n = y * w + (x + 1);
                    if !visited[n] && prob[n] > DET_THRESH {
                        visited[n] = true;
                        queue.push_back((x + 1, y));
                    }
                }
                if y > 0 {
                    let n = (y - 1) * w + x;
                    if !visited[n] && prob[n] > DET_THRESH {
                        visited[n] = true;
                        queue.push_back((x, y - 1));
                    }
                }
                if y + 1 < h {
                    let n = (y + 1) * w + x;
                    if !visited[n] && prob[n] > DET_THRESH {
                        visited[n] = true;
                        queue.push_back((x, y + 1));
                    }
                }
            }

            let bw = max_x - min_x + 1;
            let bh = max_y - min_y + 1;
            if bw < DET_MIN_BOX_PX || bh < DET_MIN_BOX_PX {
                continue;
            }
            if sum / (count as f32) < DET_BOX_THRESH {
                continue;
            }

            // DBNet Vatti unclip expansion for an axis-aligned rectangle.
            let bw_f = bw as f32;
            let bh_f = bh as f32;
            let expand = (bw_f * bh_f * DET_UNCLIP_RATIO) / (2.0 * (bw_f + bh_f));
            let left = (min_x as f32 - expand) * inv_w;
            let top = (min_y as f32 - expand) * inv_h;
            let right = ((max_x + 1) as f32 + expand) * inv_w;
            let bottom = ((max_y + 1) as f32 + expand) * inv_h;
            let rect = NormRect::from_edges(left, top, right, bottom);
            if rect.width > 0.0 && rect.height > 0.0 {
                boxes.push(rect);
            }
        }
    }
    boxes
}

fn decode_ctc_line(
    logits: &[f32],
    valid_steps: usize,
    classes: usize,
    dict: &[String],
    line_rect: NormRect,
) -> Option<OcrLine> {
    let has_trailing_space = classes == dict.len() + 2;
    let mut text = String::new();
    let mut char_centers = Vec::new();
    let mut score_sum = 0.0f32;
    let mut token_count = 0usize;
    let mut prev_cls = 0usize;

    for t in 0..valid_steps {
        let row = &logits[t * classes..(t + 1) * classes];
        let mut best_cls = 0usize;
        let mut best_val = f32::NEG_INFINITY;
        for (c, &v) in row.iter().enumerate() {
            if v > best_val {
                best_val = v;
                best_cls = c;
            }
        }
        if best_cls != 0 && best_cls != prev_cls {
            let token = if best_cls <= dict.len() {
                Some(dict[best_cls - 1].as_str())
            } else if has_trailing_space && best_cls == dict.len() + 1 {
                Some(" ")
            } else {
                None
            };
            if let Some(tok) = token {
                score_sum += best_val;
                token_count += 1;
                let center = (t as f32 + 0.5) / valid_steps as f32;
                for ch in tok.chars() {
                    text.push(ch);
                    char_centers.push(center);
                }
            }
        }
        prev_cls = best_cls;
    }

    if text.is_empty() || score_sum / (token_count as f32) < REC_SCORE_THRESH {
        return None;
    }

    let n = char_centers.len();
    let mut char_rects = Vec::with_capacity(n);
    for i in 0..n {
        let u0 = if i == 0 {
            0.0
        } else {
            (char_centers[i - 1] + char_centers[i]) * 0.5
        };
        let u1 = if i + 1 == n {
            1.0
        } else {
            (char_centers[i] + char_centers[i + 1]) * 0.5
        };
        char_rects.push(NormRect::from_edges(
            line_rect.x + u0 * line_rect.width,
            line_rect.y,
            line_rect.x + u1 * line_rect.width,
            line_rect.bottom(),
        ));
    }

    Some(OcrLine {
        text,
        rect: line_rect,
        char_rects,
    })
}
