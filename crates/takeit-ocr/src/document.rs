use unicode_segmentation::UnicodeSegmentation;

/// Top-left normalized bounding box in `[0.0, 1.0]` relative to the recognized image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl NormRect {
    pub fn from_edges(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        let x = left.clamp(0.0, 1.0);
        let y = top.clamp(0.0, 1.0);
        let max_x = right.clamp(x, 1.0);
        let max_y = bottom.clamp(y, 1.0);
        Self {
            x,
            y,
            width: max_x - x,
            height: max_y - y,
        }
    }

    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn center_x(self) -> f32 {
        self.x + self.width * 0.5
    }

    pub fn center_y(self) -> f32 {
        self.y + self.height * 0.5
    }

    pub fn contains_padded(self, nx: f32, ny: f32, pad_x: f32, pad_y: f32) -> bool {
        nx >= self.x - pad_x
            && nx <= self.right() + pad_x
            && ny >= self.y - pad_y
            && ny <= self.bottom() + pad_y
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OcrLine {
    pub text: String,
    pub rect: NormRect,
    /// One bounding box per Unicode scalar value in `text`.
    pub char_rects: Vec<NormRect>,
}

impl OcrLine {
    pub fn char_count(&self) -> usize {
        self.char_rects.len()
    }

    fn slice_chars(&self, start: usize, end: usize) -> &str {
        if start >= end {
            return "";
        }
        let mut iter = self.text.char_indices();
        let byte_start = iter.nth(start).map_or(self.text.len(), |(idx, _)| idx);
        let byte_end = if end >= self.char_rects.len() {
            self.text.len()
        } else {
            self.text
                .char_indices()
                .nth(end)
                .map_or(self.text.len(), |(idx, _)| idx)
        };
        &self.text[byte_start..byte_end]
    }
}

/// Caret slot between characters (`col` in `0..=line.char_count()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextCursor {
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextSelection {
    pub anchor: TextCursor,
    pub focus: TextCursor,
}

impl TextSelection {
    pub fn new(anchor: TextCursor, focus: TextCursor) -> Self {
        Self { anchor, focus }
    }

    pub fn is_empty(self) -> bool {
        self.anchor == self.focus
    }

    pub fn ordered(self) -> (TextCursor, TextCursor) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct OcrDocument {
    pub lines: Vec<OcrLine>,
}

impl OcrDocument {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn hit_test(&self, nx: f32, ny: f32, pad_x: f32, pad_y: f32) -> bool {
        self.line_index_at(nx, ny, pad_x, pad_y).is_some()
    }

    /// Find the closest caret slot to `(nx, ny)` in reading order for drag selection.
    pub fn cursor_at(&self, nx: f32, ny: f32) -> Option<TextCursor> {
        if self.lines.is_empty() {
            return None;
        }
        let line_idx = self.nearest_line(nx, ny)?;
        let col = col_at_x(&self.lines[line_idx], nx);
        Some(TextCursor {
            line: line_idx,
            col,
        })
    }

    pub fn word_selection_at(
        &self,
        nx: f32,
        ny: f32,
        pad_x: f32,
        pad_y: f32,
    ) -> Option<TextSelection> {
        let line_idx = self.line_index_at(nx, ny, pad_x, pad_y)?;
        let line = &self.lines[line_idx];
        let char_count = line.text.chars().count();
        if char_count == 0 {
            return None;
        }
        let mut idx = line
            .char_rects
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                (a.center_x() - nx)
                    .abs()
                    .total_cmp(&(b.center_x() - nx).abs())
            })
            .map(|(i, _)| i)?;
        if idx >= char_count {
            idx = char_count - 1;
        }
        let (byte_idx, _) = line.text.char_indices().nth(idx)?;
        let (seg_start, seg) = line
            .text
            .split_word_bound_indices()
            .find(|(start, seg)| byte_idx < start + seg.len())?;
        let start = line.text[..seg_start].chars().count();
        let end = start + seg.chars().count();
        Some(TextSelection::new(
            TextCursor {
                line: line_idx,
                col: start,
            },
            TextCursor {
                line: line_idx,
                col: end,
            },
        ))
    }

    pub fn line_selection_at(
        &self,
        nx: f32,
        ny: f32,
        pad_x: f32,
        pad_y: f32,
    ) -> Option<TextSelection> {
        let line_idx = self.line_index_at(nx, ny, pad_x, pad_y)?;
        let len = self.lines[line_idx].char_count();
        if len == 0 {
            return None;
        }
        Some(TextSelection::new(
            TextCursor {
                line: line_idx,
                col: 0,
            },
            TextCursor {
                line: line_idx,
                col: len,
            },
        ))
    }

    pub fn select_all(&self) -> Option<TextSelection> {
        let last_line = self.lines.len().checked_sub(1)?;
        let last_col = self.lines[last_line].char_count();
        Some(TextSelection::new(
            TextCursor { line: 0, col: 0 },
            TextCursor {
                line: last_line,
                col: last_col,
            },
        ))
    }

    pub fn selected_text(&self, sel: TextSelection) -> String {
        if sel.is_empty() || self.lines.is_empty() {
            return String::new();
        }
        let (start, end) = sel.ordered();
        let last_line = end.line.min(self.lines.len() - 1);
        let mut out = String::new();
        for (idx, line) in self
            .lines
            .iter()
            .enumerate()
            .take(last_line + 1)
            .skip(start.line)
        {
            let from = if idx == start.line {
                start.col.min(line.char_count())
            } else {
                0
            };
            let to = if idx == end.line {
                end.col.min(line.char_count())
            } else {
                line.char_count()
            };
            if from < to {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(line.slice_chars(from, to));
            }
        }
        out
    }

    /// Merged highlight rectangles (one per selected line) aligned to each line's vertical bounds.
    pub fn selection_rects(&self, sel: TextSelection) -> Vec<NormRect> {
        if sel.is_empty() || self.lines.is_empty() {
            return Vec::new();
        }
        let (start, end) = sel.ordered();
        let last_line = end.line.min(self.lines.len() - 1);
        let mut rects = Vec::with_capacity(last_line - start.line + 1);
        for (idx, line) in self
            .lines
            .iter()
            .enumerate()
            .take(last_line + 1)
            .skip(start.line)
        {
            let from = if idx == start.line {
                start.col.min(line.char_count())
            } else {
                0
            };
            let to = if idx == end.line {
                end.col.min(line.char_count())
            } else {
                line.char_count()
            };
            if from < to {
                let mut left = f32::INFINITY;
                let mut right = f32::NEG_INFINITY;
                for r in &line.char_rects[from..to] {
                    left = left.min(r.x);
                    right = right.max(r.right());
                }
                if right > left {
                    rects.push(NormRect::from_edges(
                        left,
                        line.rect.y,
                        right,
                        line.rect.bottom(),
                    ));
                }
            }
        }
        rects
    }

    fn line_index_at(&self, nx: f32, ny: f32, pad_x: f32, pad_y: f32) -> Option<usize> {
        self.lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.rect.contains_padded(nx, ny, pad_x, pad_y))
            .min_by(|(_, a), (_, b)| {
                let da = (a.rect.center_y() - ny).abs();
                let db = (b.rect.center_y() - ny).abs();
                da.total_cmp(&db)
            })
            .map(|(i, _)| i)
    }

    fn nearest_line(&self, nx: f32, ny: f32) -> Option<usize> {
        let mut best: Option<(usize, f32, f32)> = None;
        for (idx, line) in self.lines.iter().enumerate() {
            let dy = if ny < line.rect.y {
                line.rect.y - ny
            } else if ny > line.rect.bottom() {
                ny - line.rect.bottom()
            } else {
                0.0
            };
            let dx = if nx < line.rect.x {
                line.rect.x - nx
            } else if nx > line.rect.right() {
                nx - line.rect.right()
            } else {
                0.0
            };
            let replace = match best {
                None => true,
                Some((_, best_dy, best_dx)) => {
                    dy < best_dy - 1e-4 || ((dy - best_dy).abs() <= 1e-4 && dx < best_dx)
                }
            };
            if replace {
                best = Some((idx, dy, dx));
            }
        }
        best.map(|(idx, _, _)| idx)
    }
}

fn col_at_x(line: &OcrLine, nx: f32) -> usize {
    for (idx, r) in line.char_rects.iter().enumerate() {
        if nx < r.center_x() {
            return idx;
        }
    }
    line.char_rects.len()
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn interpolate_char_rects(rect: NormRect, count: usize) -> Vec<NormRect> {
    if count == 0 {
        return Vec::new();
    }
    let step = rect.width / count as f32;
    (0..count)
        .map(|i| NormRect {
            x: rect.x + step * i as f32,
            y: rect.y,
            width: step,
            height: rect.height,
        })
        .collect()
}

/// Sort recognized lines top-to-bottom, ordering horizontally aligned lines left-to-right.
pub(crate) fn sort_lines_reading_order(lines: &mut [OcrLine]) {
    if lines.len() <= 1 {
        return;
    }
    lines.sort_by(|a, b| {
        a.rect
            .center_y()
            .total_cmp(&b.rect.center_y())
            .then_with(|| a.rect.x.total_cmp(&b.rect.x))
    });

    let mut band_start = 0;
    let mut band_top = lines[0].rect.y;
    let mut band_bottom = lines[0].rect.bottom();

    for i in 1..lines.len() {
        let r = lines[i].rect;
        let overlap = band_bottom.min(r.bottom()) - band_top.max(r.y);
        let min_h = (band_bottom - band_top).min(r.height).max(1e-5);
        if overlap >= min_h * 0.5 {
            band_top = band_top.min(r.y);
            band_bottom = band_bottom.max(r.bottom());
        } else {
            lines[band_start..i].sort_by(|a, b| a.rect.x.total_cmp(&b.rect.x));
            band_start = i;
            band_top = r.y;
            band_bottom = r.bottom();
        }
    }
    lines[band_start..].sort_by(|a, b| a.rect.x.total_cmp(&b.rect.x));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_line(text: &str, x: f32, y: f32, w: f32, h: f32) -> OcrLine {
        let rect = NormRect {
            x,
            y,
            width: w,
            height: h,
        };
        let char_rects = interpolate_char_rects(rect, text.chars().count());
        OcrLine {
            text: text.to_string(),
            rect,
            char_rects,
        }
    }

    #[test]
    fn reading_order_groups_visual_rows_left_to_right() {
        let mut lines = vec![
            make_line("bottom", 0.1, 0.6, 0.3, 0.1),
            make_line("right", 0.5, 0.12, 0.3, 0.1),
            make_line("left", 0.1, 0.10, 0.3, 0.1),
        ];
        sort_lines_reading_order(&mut lines);
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["left", "right", "bottom"]);
    }

    #[test]
    fn selection_extracts_multiline_text_and_rects() {
        let doc = OcrDocument {
            lines: vec![
                make_line("Hello world", 0.1, 0.1, 0.55, 0.1),
                make_line("你好世界", 0.1, 0.3, 0.4, 0.1),
            ],
        };

        let sel = TextSelection::new(
            TextCursor { line: 0, col: 6 },
            TextCursor { line: 1, col: 2 },
        );
        assert_eq!(doc.selected_text(sel), "world\n你好");
        let rects = doc.selection_rects(sel);
        assert_eq!(rects.len(), 2);
        assert!((rects[0].y - 0.1).abs() < 1e-5);
        assert!((rects[1].y - 0.3).abs() < 1e-5);

        let rev = TextSelection::new(sel.focus, sel.anchor);
        assert_eq!(doc.selected_text(rev), "world\n你好");
    }

    #[test]
    fn word_and_line_selection_handle_mixed_text() {
        let doc = OcrDocument {
            lines: vec![make_line("use OcrEngine 中文", 0.0, 0.2, 0.8, 0.1)],
        };
        let word = doc.word_selection_at(0.35, 0.25, 0.01, 0.01).unwrap();
        assert_eq!(doc.selected_text(word), "OcrEngine");
        let cjk = doc.word_selection_at(0.75, 0.25, 0.01, 0.01).unwrap();
        assert_eq!(doc.selected_text(cjk), "文");

        let line = doc.line_selection_at(0.35, 0.25, 0.01, 0.01).unwrap();
        assert_eq!(doc.selected_text(line), "use OcrEngine 中文");
    }
}
