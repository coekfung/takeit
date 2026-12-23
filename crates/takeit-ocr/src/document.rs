use std::cmp::Ordering;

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

    pub fn line_index_at(&self, nx: f32, ny: f32, pad_x: f32, pad_y: f32) -> Option<usize> {
        best_line(
            self.lines
                .iter()
                .enumerate()
                .filter(|(_, l)| l.rect.contains_padded(nx, ny, pad_x, pad_y)),
            nx,
            ny,
        )
    }

    /// Find the closest caret slot to `(nx, ny)` in reading order for drag selection.
    pub fn cursor_at(&self, nx: f32, ny: f32) -> Option<TextCursor> {
        let line_idx = best_line(self.lines.iter().enumerate(), nx, ny)?;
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
        if start.line >= self.lines.len() {
            return String::new();
        }
        let last_line = end.line.min(self.lines.len() - 1);
        let mut out = String::new();
        let mut prev_line: Option<&OcrLine> = None;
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
                let mut chars = line.text.chars().skip(from).take(to - from).peekable();
                if let Some(&first_ch) = chars.peek() {
                    if let Some(prev) = prev_line {
                        out.push_str(line_separator(prev, &out, line, first_ch));
                    }
                    out.extend(chars);
                    prev_line = Some(line);
                }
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
        if start.line >= self.lines.len() {
            return Vec::new();
        }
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
}

fn line_distance(rect: NormRect, nx: f32, ny: f32) -> [f32; 4] {
    [
        (rect.y - ny).max(ny - rect.bottom()).max(0.0),
        (rect.x - nx).max(nx - rect.right()).max(0.0),
        (rect.center_y() - ny).abs(),
        (rect.center_x() - nx).abs(),
    ]
}

fn cmp_key(a: [f32; 4], b: [f32; 4]) -> Ordering {
    a.into_iter()
        .zip(b)
        .find_map(|(x, y)| match x.total_cmp(&y) {
            Ordering::Equal => None,
            ord => Some(ord),
        })
        .unwrap_or(Ordering::Equal)
}

fn best_line<'a>(
    candidates: impl Iterator<Item = (usize, &'a OcrLine)> + Clone,
    nx: f32,
    ny: f32,
) -> Option<usize> {
    let (best_idx, best) = candidates.clone().min_by(|(_, a), (_, b)| {
        cmp_key(line_distance(a.rect, nx, ny), line_distance(b.rect, nx, ny))
    })?;
    candidates
        .filter(|(_, line)| same_visual_row(best.rect, line.rect))
        .min_by(|(_, a), (_, b)| {
            let [dy_a, dx_a, cy_a, cx_a] = line_distance(a.rect, nx, ny);
            let [dy_b, dx_b, cy_b, cx_b] = line_distance(b.rect, nx, ny);
            cmp_key([dx_a, dy_a, cy_a, cx_a], [dx_b, dy_b, cy_b, cx_b])
        })
        .map(|(idx, _)| idx)
        .or(Some(best_idx))
}

fn same_visual_row(a: NormRect, b: NormRect) -> bool {
    let overlap = a.bottom().min(b.bottom()) - a.y.max(b.y);
    let min_h = a.height.min(b.height).max(1e-5);
    overlap >= min_h * 0.5 && (a.center_y() - b.center_y()).abs() <= min_h * 0.5
}

fn line_separator(prev: &OcrLine, prev_text: &str, next: &OcrLine, first_ch: char) -> &'static str {
    if !same_visual_row(prev.rect, next.rect) || next.rect.center_x() < prev.rect.center_x() {
        return "\n";
    }
    if prev_text
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace)
        || first_ch.is_whitespace()
    {
        ""
    } else {
        " "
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
    let mut anchor = lines[0].rect;

    for i in 1..lines.len() {
        let r = lines[i].rect;
        if !same_visual_row(anchor, r) {
            lines[band_start..i].sort_by(|a, b| a.rect.x.total_cmp(&b.rect.x));
            band_start = i;
            anchor = r;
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
        let count = text.chars().count();
        let step = w / count.max(1) as f32;
        let char_rects = (0..count)
            .map(|i| NormRect {
                x: x + step * i as f32,
                width: step,
                ..rect
            })
            .collect();
        OcrLine {
            text: text.to_string(),
            rect,
            char_rects,
        }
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

        let oob = TextSelection::new(
            TextCursor { line: 3, col: 0 },
            TextCursor { line: 4, col: 2 },
        );
        assert!(doc.selection_rects(oob).is_empty());
        assert!(doc.selected_text(oob).is_empty());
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

    #[test]
    fn reading_order_does_not_chain_staggered_or_tall_rows() {
        let mut staggered = vec![
            make_line("r1l", 0.1, 0.14, 0.3, 0.10),
            make_line("r1r", 0.5, 0.10, 0.3, 0.10),
            make_line("r2l", 0.1, 0.19, 0.3, 0.10),
            make_line("r2r", 0.5, 0.23, 0.3, 0.10),
        ];
        sort_lines_reading_order(&mut staggered);
        let texts: Vec<&str> = staggered.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["r1l", "r1r", "r2l", "r2r"]);

        let mut tall = vec![
            make_line("logo", 0.05, 0.10, 0.2, 0.35),
            make_line("top", 0.40, 0.10, 0.3, 0.10),
            make_line("mid", 0.40, 0.23, 0.3, 0.10),
            make_line("bot", 0.40, 0.35, 0.3, 0.10),
        ];
        sort_lines_reading_order(&mut tall);
        let tall_texts: Vec<&str> = tall.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(tall_texts, vec!["top", "logo", "mid", "bot"]);
    }

    #[test]
    fn selected_text_joins_same_row_lines_with_space() {
        let doc = OcrDocument {
            lines: vec![
                make_line("Hello", 0.10, 0.10, 0.20, 0.08),
                make_line("world", 0.34, 0.11, 0.20, 0.08),
                make_line("取消", 0.10, 0.30, 0.16, 0.08),
                make_line("确定", 0.30, 0.30, 0.16, 0.08),
            ],
        };
        let all = doc.select_all().unwrap();
        assert_eq!(doc.selected_text(all), "Hello world\n取消 确定");
    }

    #[test]
    fn hit_test_and_cursor_at_agree_in_padded_margins() {
        let doc = OcrDocument {
            lines: vec![
                make_line("left", 0.10, 0.10, 0.20, 0.10),
                make_line("right", 0.31, 0.11, 0.20, 0.10),
            ],
        };
        let pad_x = 0.02;
        let pad_y = 0.02;

        // Inside `right` within `pad_x` of `left` (whose center_y is closer to ny=0.15).
        assert_eq!(doc.line_index_at(0.315, 0.15, pad_x, pad_y), Some(1));
        assert_eq!(doc.cursor_at(0.315, 0.15).map(|c| c.line), Some(1));

        // Just above `right` within `pad_y`, while vertically inside `left`.
        assert_eq!(doc.line_index_at(0.40, 0.105, pad_x, pad_y), Some(1));
        assert_eq!(doc.cursor_at(0.40, 0.105).map(|c| c.line), Some(1));
    }
}
