use std::collections::VecDeque;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, anyhow, bail};
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::run_options::RunOptions;
use ort::value::TensorRef;

use crate::{NormRect, OcrLine};

const DET_MAX_SIDE: u32 = 1280;
const DET_BORDER_PAD: usize = 16;
const DET_THRESH: f32 = 0.3;
const DET_BOX_THRESH: f32 = 0.5;
const DET_UNCLIP_RATIO: f32 = 1.5;
const DET_MIN_BOX_PX: usize = 3;
const DET_MAX_CANDIDATES: usize = 1000;
const DET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const DET_STD: [f32; 3] = [0.229, 0.224, 0.225];

const REC_HEIGHT: usize = 48;
const REC_MIN_WIDTH: usize = 320;
const REC_MAX_WIDTH: usize = 2048;
const REC_BATCH_SIZE: usize = 6;
const REC_SCORE_THRESH: f32 = 0.5;

const DET_CANDIDATES: &[&str] = &[
    "det.onnx",
    "ch_PP-OCRv5_det_mobile.onnx",
    "ch_PP-OCRv5_mobile_det.onnx",
    "ch_PP-OCRv4_mobile_det.onnx",
];
const REC_CANDIDATES: &[&str] = &[
    "rec.onnx",
    "ch_PP-OCRv5_rec_mobile.onnx",
    "ch_PP-OCRv5_rec_mobile_infer.onnx",
    "ch_PP-OCRv4_rec_infer.onnx",
];
const DICT_CANDIDATES: &[&str] = &["dict.txt", "ppocrv5_dict.txt", "ppocr_keys_v1.txt"];

/// ONNX Runtime PP-OCR (det + rec) backend.
struct OrtOcr {
    det: Mutex<Session>,
    rec: Mutex<Session>,
    dict: Vec<String>,
}

impl OrtOcr {
    /// Load PP-OCR `det` and `rec` ONNX models (plus dictionary) from `dir`.
    fn from_dir(dir: &Path) -> Result<Self> {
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
    fn load_default() -> Result<Self> {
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

pub(crate) fn recognize_lines(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<OcrLine>> {
    let backend = cached_default()?;
    let boxes = backend.detect(width, height, rgba)?;
    if boxes.is_empty() {
        return Ok(Vec::new());
    }
    backend.recognize_boxes(width, height, rgba, &boxes)
}

impl OrtOcr {
    fn detect(&self, width: u32, height: u32, rgba: &[u8]) -> Result<Vec<NormRect>> {
        let layout = det_layout(width, height);
        let input = preprocess_det(width as usize, height as usize, rgba, layout);
        let run_options = shrink_run_options()?;

        let mut det = self.det.lock().unwrap_or_else(PoisonError::into_inner);
        let tensor =
            TensorRef::from_array_view(([1, 3, layout.det_h, layout.det_w], input.as_slice()))
                .map_err(|e| anyhow!("failed to build det input tensor: {e}"))?;
        let outputs = det
            .run_with_options(ort::inputs![tensor], &run_options)
            .map_err(|e| anyhow!("det inference failed: {e}"))?;
        let (shape, prob) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| anyhow!("failed to extract det output: {e}"))?;
        if shape.len() != 4
            || shape[0] != 1
            || shape[1] != 1
            || shape[2] != layout.det_h as i64
            || shape[3] != layout.det_w as i64
        {
            bail!("unexpected det output shape: {shape:?}");
        }
        Ok(extract_boxes(prob, layout))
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

        let run_options = shrink_run_options()?;
        let mut rec = self.rec.lock().unwrap_or_else(PoisonError::into_inner);
        let mut lines = Vec::with_capacity(crops.len());

        for chunk in crops.chunks(REC_BATCH_SIZE) {
            let batch = chunk.len();
            let batch_w = chunk
                .iter()
                .map(|c| c.resized_w)
                .max()
                .unwrap_or(REC_MIN_WIDTH)
                .max(REC_MIN_WIDTH);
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
                .run_with_options(ort::inputs![tensor], &run_options)
                .map_err(|e| anyhow!("rec inference failed: {e}"))?;
            let (shape, probs) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| anyhow!("failed to extract rec output: {e}"))?;
            if shape.len() != 3 || shape[0] != batch as i64 || shape[1] <= 0 || shape[2] <= 0 {
                bail!("unexpected rec output shape: {shape:?}");
            }
            let steps = shape[1] as usize;
            let classes = shape[2] as usize;
            if classes != self.dict.len() + 1 && classes != self.dict.len() + 2 {
                bail!(
                    "rec output class count {} does not match dictionary length {}",
                    classes,
                    self.dict.len()
                );
            }

            for (b, crop) in chunk.iter().enumerate() {
                let sample = &probs[b * steps * classes..(b + 1) * steps * classes];
                let valid_steps = (crop.resized_w as f32 / batch_w as f32) * steps as f32;
                if let Some(line) =
                    decode_ctc_line(sample, steps, valid_steps, classes, &self.dict, crop.rect)
                {
                    lines.push(line);
                }
            }
        }
        Ok(lines)
    }
}

fn cached_default() -> Result<Arc<OrtOcr>> {
    static CACHE: Mutex<Option<Arc<OrtOcr>>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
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
        .with_memory_pattern(false)
        .map_err(|e| anyhow!("failed to disable ONNX memory pattern: {e}"))?
        .with_intra_threads(threads)
        .map_err(|e| anyhow!("failed to set ONNX thread count: {e}"))?
        .commit_from_file(path)
        .map_err(|e| anyhow!("failed to load ONNX model {}: {e}", path.display()))
}

fn shrink_run_options() -> Result<RunOptions> {
    let mut opts =
        RunOptions::new().map_err(|e| anyhow!("failed to create ONNX run options: {e}"))?;
    opts.add_config_entry("memory.enable_memory_arena_shrinkage", "cpu:0")
        .map_err(|e| anyhow!("failed to configure ONNX arena shrinkage: {e}"))?;
    Ok(opts)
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
    let mut lines: Vec<String> = raw.lines().map(str::to_string).collect();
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DetLayout {
    det_w: usize,
    det_h: usize,
    pad_x: usize,
    pad_y: usize,
    content_w: usize,
    content_h: usize,
}

fn det_layout(width: u32, height: u32) -> DetLayout {
    let max_content = (DET_MAX_SIDE as usize)
        .saturating_sub(2 * DET_BORDER_PAD)
        .max(1) as u32;
    let max_side = width.max(height);
    let scale = if max_side > max_content {
        max_content as f32 / max_side as f32
    } else {
        1.0
    };
    let content_w = ((width as f32 * scale).round() as usize).max(1);
    let content_h = ((height as f32 * scale).round() as usize).max(1);
    let ceil32 = |v: usize| v.div_ceil(32).max(1) * 32;
    DetLayout {
        det_w: ceil32(content_w + 2 * DET_BORDER_PAD),
        det_h: ceil32(content_h + 2 * DET_BORDER_PAD),
        pad_x: DET_BORDER_PAD,
        pad_y: DET_BORDER_PAD,
        content_w,
        content_h,
    }
}

fn border_mean_rgb(rgba: &[u8], w: usize, h: usize) -> [f32; 3] {
    let mut sum = [0u64; 3];
    let mut count = 0u64;
    let mut add = |x: usize, y: usize| {
        let p = (y * w + x) * 4;
        sum[0] += rgba[p] as u64;
        sum[1] += rgba[p + 1] as u64;
        sum[2] += rgba[p + 2] as u64;
        count += 1;
    };
    for x in 0..w {
        add(x, 0);
        if h > 1 {
            add(x, h - 1);
        }
    }
    for y in 1..h.saturating_sub(1) {
        add(0, y);
        if w > 1 {
            add(w - 1, y);
        }
    }
    let n = count.max(1) as f32;
    [sum[0] as f32 / n, sum[1] as f32 / n, sum[2] as f32 / n]
}

fn preprocess_det(src_w: usize, src_h: usize, rgba: &[u8], layout: DetLayout) -> Vec<f32> {
    let plane = layout.det_w * layout.det_h;
    let [bg_r, bg_g, bg_b] = border_mean_rgb(rgba, src_w, src_h);
    let kb = 1.0 / (255.0 * DET_STD[0]);
    let ob = -DET_MEAN[0] / DET_STD[0];
    let kg = 1.0 / (255.0 * DET_STD[1]);
    let og = -DET_MEAN[1] / DET_STD[1];
    let kr = 1.0 / (255.0 * DET_STD[2]);
    let or = -DET_MEAN[2] / DET_STD[2];

    let mut out = vec![0.0f32; 3 * plane];
    let (plane_b, rest) = out.split_at_mut(plane);
    let (plane_g, plane_r) = rest.split_at_mut(plane);
    plane_b.fill(bg_b * kb + ob);
    plane_g.fill(bg_g * kg + og);
    plane_r.fill(bg_r * kr + or);

    if layout.content_w == src_w && layout.content_h == src_h {
        for y in 0..src_h {
            let src_row = &rgba[y * src_w * 4..(y + 1) * src_w * 4];
            let off = (layout.pad_y + y) * layout.det_w + layout.pad_x;
            let dst_b = &mut plane_b[off..off + src_w];
            let dst_g = &mut plane_g[off..off + src_w];
            let dst_r = &mut plane_r[off..off + src_w];
            for (((px, db), dg), dr) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_b)
                .zip(dst_g)
                .zip(dst_r)
            {
                *db = px[2] as f32 * kb + ob;
                *dg = px[1] as f32 * kg + og;
                *dr = px[0] as f32 * kr + or;
            }
        }
        return out;
    }

    let scale_x = src_w as f32 / layout.content_w as f32;
    let scale_y = src_h as f32 / layout.content_h as f32;

    for y in 0..layout.content_h {
        let sy = (y as f32 + 0.5) * scale_y - 0.5;
        let dy = layout.pad_y + y;
        for x in 0..layout.content_w {
            let sx = (x as f32 + 0.5) * scale_x - 0.5;
            let [r, g, b] = sample_bilinear_rgb(rgba, src_w, src_h, sx, sy);
            // PaddleOCR det uses BGR channel order with standard ImageNet mean/std.
            let idx = dy * layout.det_w + (layout.pad_x + x);
            plane_b[idx] = b * kb + ob;
            plane_g[idx] = g * kg + og;
            plane_r[idx] = r * kr + or;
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

fn extract_boxes(prob: &[f32], layout: DetLayout) -> Vec<NormRect> {
    let w = layout.det_w;
    let h = layout.det_h;
    let mut visited = vec![false; w * h];
    let mut queue = VecDeque::new();
    let mut boxes = Vec::new();
    let inv_w = 1.0 / layout.content_w as f32;
    let inv_h = 1.0 / layout.content_h as f32;
    let pad_x = layout.pad_x as f32;
    let pad_y = layout.pad_y as f32;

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

            while let Some((x, y)) = queue.pop_front() {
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
            let mut aabb_sum = 0.0f32;
            for y in min_y..=max_y {
                aabb_sum += prob[y * w + min_x..=y * w + max_x].iter().sum::<f32>();
            }
            if aabb_sum / ((bw * bh) as f32) < DET_BOX_THRESH {
                continue;
            }

            // DBNet Vatti unclip expansion for an axis-aligned rectangle.
            let bw_f = bw as f32;
            let bh_f = bh as f32;
            let expand = (bw_f * bh_f * DET_UNCLIP_RATIO) / (2.0 * (bw_f + bh_f));
            let left = (min_x as f32 - expand - pad_x) * inv_w;
            let top = (min_y as f32 - expand - pad_y) * inv_h;
            let right = ((max_x + 1) as f32 + expand - pad_x) * inv_w;
            let bottom = ((max_y + 1) as f32 + expand - pad_y) * inv_h;
            let rect = NormRect::from_edges(left, top, right, bottom);
            if rect.width > 0.0 && rect.height > 0.0 {
                boxes.push(rect);
                if boxes.len() >= DET_MAX_CANDIDATES {
                    return boxes;
                }
            }
        }
    }
    boxes
}

fn decode_ctc_line(
    probs: &[f32],
    steps: usize,
    valid_steps: f32,
    classes: usize,
    dict: &[String],
    line_rect: NormRect,
) -> Option<OcrLine> {
    if steps == 0 || classes == 0 || probs.len() < steps.saturating_mul(classes) {
        return None;
    }

    let has_trailing_space = classes == dict.len() + 2;
    let mut text = String::new();
    let mut char_mids = Vec::new();
    let mut score_sum = 0.0f32;
    let mut token_count = 0usize;
    let mut last_run_end = 0.0f32;

    let mut run_cls = 0usize;
    let mut run_start = 0usize;
    let mut run_max_val = 0.0f32;

    let mut flush_run = |cls: usize, start: usize, end: usize, val: f32| {
        if cls == 0 {
            return;
        }
        let token = if cls <= dict.len() {
            Some(dict[cls - 1].as_str())
        } else if has_trailing_space && cls == dict.len() + 1 {
            Some(" ")
        } else {
            None
        };
        if let Some(tok) = token
            && !tok.is_empty()
        {
            score_sum += val;
            token_count += 1;
            let span = (end - start) as f32;
            let char_len = tok.chars().count();
            for (j, ch) in tok.chars().enumerate() {
                text.push(ch);
                char_mids.push(start as f32 + (j as f32 + 0.5) / char_len as f32 * span);
            }
            last_run_end = end as f32;
        }
    };

    for t in 0..steps {
        let row = &probs[t * classes..(t + 1) * classes];
        let best_val = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let best_cls = row.iter().position(|&v| v == best_val).unwrap_or(0);
        if best_cls == run_cls {
            if best_val > run_max_val {
                run_max_val = best_val;
            }
        } else {
            flush_run(run_cls, run_start, t, run_max_val);
            run_cls = best_cls;
            run_start = t;
            run_max_val = best_val;
        }
    }
    flush_run(run_cls, run_start, steps, run_max_val);

    if text.is_empty() || token_count == 0 || score_sum / (token_count as f32) < REC_SCORE_THRESH {
        return None;
    }

    let coord_steps = valid_steps.max(last_run_end).max(1.0);
    let char_centers: Vec<f32> = char_mids
        .iter()
        .map(|&m| (m / coord_steps).clamp(0.0, 1.0))
        .collect();

    let n = char_centers.len();
    let mut char_rects = Vec::with_capacity(n);
    for i in 0..n {
        let (u0, u1) = if n == 1 {
            (0.0, 1.0)
        } else {
            let u0 = if i == 0 {
                let half = (char_centers[1] - char_centers[0]) * 0.5;
                (char_centers[0] - half).max(0.0)
            } else {
                (char_centers[i - 1] + char_centers[i]) * 0.5
            };
            let u1 = if i + 1 == n {
                let half = (char_centers[n - 1] - char_centers[n - 2]) * 0.5;
                (char_centers[n - 1] + half).min(1.0)
            } else {
                (char_centers[i] + char_centers[i + 1]) * 0.5
            };
            (u0, u1)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn make_probs(steps: usize, classes: usize, entries: &[(usize, usize, f32)]) -> Vec<f32> {
        let mut probs = vec![0.0f32; steps * classes];
        for t in 0..steps {
            probs[t * classes] = 0.99;
        }
        for &(t, cls, val) in entries {
            probs[t * classes] = 0.01;
            probs[t * classes + cls] = val;
        }
        probs
    }

    #[test]
    fn det_layout_preserves_aspect_ratio_and_unmaps_padded_boxes() {
        let layout = det_layout(400, 24);
        assert_eq!(layout.content_w, 400);
        assert_eq!(layout.content_h, 24);
        assert_eq!(layout.pad_x, DET_BORDER_PAD);
        assert_eq!(layout.pad_y, DET_BORDER_PAD);
        assert_eq!(layout.det_w % 32, 0);
        assert_eq!(layout.det_h % 32, 0);
        assert!(layout.det_w >= layout.content_w + 2 * DET_BORDER_PAD);
        assert!(layout.det_h >= layout.content_h + 2 * DET_BORDER_PAD);

        // Place a solid 20x8 detection centered inside the content area.
        let mut prob = vec![0.0f32; layout.det_w * layout.det_h];
        let x0 = layout.pad_x + 190;
        let y0 = layout.pad_y + 8;
        for y in y0..y0 + 8 {
            for x in x0..x0 + 20 {
                prob[y * layout.det_w + x] = 0.9;
            }
        }
        let boxes = extract_boxes(&prob, layout);
        assert_eq!(boxes.len(), 1);
        assert!((boxes[0].center_x() - 0.5).abs() < 1e-4);
        assert!((boxes[0].center_y() - 0.5).abs() < 1e-4);

        // A blob located far inside right/bottom padding un-maps outside [0, 1] and is dropped.
        let mut pad_only = vec![0.0f32; layout.det_w * layout.det_h];
        for y in (layout.det_h - 4)..layout.det_h {
            for x in (layout.det_w - 4)..layout.det_w {
                pad_only[y * layout.det_w + x] = 0.9;
            }
        }
        assert!(extract_boxes(&pad_only, layout).is_empty());
    }

    #[test]
    fn extract_boxes_rejects_hollow_frames() {
        let layout = DetLayout {
            det_w: 64,
            det_h: 64,
            pad_x: 0,
            pad_y: 0,
            content_w: 64,
            content_h: 64,
        };
        let mut hollow = vec![0.0f32; 64 * 64];
        for i in 10..30 {
            hollow[10 * 64 + i] = 0.95;
            hollow[29 * 64 + i] = 0.95;
            hollow[i * 64 + 10] = 0.95;
            hollow[i * 64 + 29] = 0.95;
        }
        assert!(extract_boxes(&hollow, layout).is_empty());
    }

    #[test]
    fn decode_ctc_line_decodes_tail_uses_run_midpoint_and_avoids_margin_stretch() {
        let dict: Vec<String> = ["A", "B", "C"].iter().map(|s| (*s).to_string()).collect();
        let classes = dict.len() + 2; // blank + 3 chars + trailing space
        let rect = NormRect {
            x: 0.0,
            y: 0.2,
            width: 1.0,
            height: 0.1,
        };

        // Emit 'A' across steps 2..4 (midpoint 3.0), 'B' at 6 (midpoint 6.5),
        // and 'C' at step 10 (past valid_steps = 10.0 due to receptive-field lag).
        let probs = make_probs(
            20,
            classes,
            &[(2, 1, 0.8), (3, 1, 0.95), (6, 2, 0.9), (10, 3, 0.9)],
        );
        let line = decode_ctc_line(&probs, 20, 10.0, classes, &dict, rect).unwrap();
        assert_eq!(line.text, "ABC");
        assert_eq!(line.char_rects.len(), 3);
        // 'A' should be centered around 3.0 / 11.0, not stretched all the way to 0.0.
        assert!(line.char_rects[0].x > 0.05);
        assert!((line.char_rects[0].center_x() - 3.0 / 11.0).abs() < 1e-4);
        // Strictly monotonic non-empty char boxes inside [0, 1].
        for w in line.char_rects.windows(2) {
            assert!(w[0].width > 0.0 && w[1].width > 0.0);
            assert!(w[0].center_x() < w[1].center_x());
        }
        assert!(line.char_rects[2].right() <= 1.0 + 1e-5);

        // Trailing space class (dict.len() + 1) decodes to ' '.
        let space_probs = make_probs(12, classes, &[(2, 1, 0.9), (5, 4, 0.9), (8, 2, 0.9)]);
        let spaced = decode_ctc_line(&space_probs, 12, 12.0, classes, &dict, rect).unwrap();
        assert_eq!(spaced.text, "A B");
    }
}
