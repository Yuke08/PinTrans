use image::RgbaImage;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrLine {
    pub id: String,
    pub text: String,
    pub confidence: f32,
    /// Four corners in clockwise order: top-left, top-right, bottom-right, bottom-left
    pub quad: [(f32, f32); 4],
    pub bbox: BBox,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrParagraph {
    pub id: String,
    pub text: String,
    pub line_ids: Vec<String>,
    pub bbox: BBox,
    pub avg_line_height: f32,
    pub bg_color: [u8; 3],
    pub fg_color: [u8; 3],
    pub is_complex_bg: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrResult {
    pub image_width: u32,
    pub image_height: u32,
    pub detected_lang: String,
    pub engine_used: String,
    pub fallback_notice: Option<String>,
    pub elapsed_ms: u64,
    pub paragraphs: Vec<OcrParagraph>,
    pub raw_lines: Vec<OcrLine>,
}

/// Detects primary language of a single text snippet:
/// "zh" (Chinese), "ja" (Japanese), "ko" (Korean), or "en" (default non-CJK).
pub fn detect_text_language(text: &str) -> String {
    let mut han = 0usize;
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut latin = 0usize;

    for ch in text.chars() {
        let cp = ch as u32;
        if (0x3040..=0x30FF).contains(&cp) {
            kana += 1;
        } else if (0xAC00..=0xD7AF).contains(&cp) || (0x1100..=0x11FF).contains(&cp) {
            hangul += 1;
        } else if (0x4E00..=0x9FFF).contains(&cp) || (0x3400..=0x4DBF).contains(&cp) {
            han += 1;
        } else if ch.is_ascii_alphabetic() {
            latin += 1;
        }
    }

    let total = (han + kana + hangul + latin).max(1);
    if kana >= 2 || (kana > 0 && kana * 10 >= total) {
        "ja".to_string()
    } else if hangul >= 2 || (hangul > 0 && hangul * 10 >= total) {
        "ko".to_string()
    } else if han > 0 && han * 100 / total >= 15 {
        "zh".to_string()
    } else {
        "en".to_string()
    }
}

/// Detects primary language of OCR text for auto-translation routing:
/// "zh" (Chinese), "ja" (Japanese), "ko" (Korean), or "en" (default non-CJK).
pub fn detect_primary_language(lines: &[OcrLine]) -> String {
    let combined = lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    detect_text_language(&combined)
}

/// Conservative detector for source-code / CLI / structured expression lines so they are never
/// merged into natural-language prose paragraphs or mangled by paragraph reflow.
pub fn is_likely_code_line(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    let code_prefixes = [
        "const ", "let ", "var ", "function ", "async ", "return ", "import ", "export ",
        "class ", "struct ", "enum ", "impl ", "fn ", "pub ", "def ", "from ", "SELECT ",
        "INSERT ", "UPDATE ", "DELETE ", "#include", "package ", "interface ", "type ",
    ];
    if code_prefixes.iter().any(|p| t.starts_with(p)) {
        return true;
    }
    let code_tokens = ["=>", "===", "!==", "&&", "||", "::", "->", "();", ");", "/*"];
    if code_tokens.iter().any(|tok| t.contains(tok)) {
        return true;
    }
    // Assignment with semicolon or braces/brackets typical of code
    if (t.contains(" = ") && (t.ends_with(';') || t.contains("//") || t.contains('(')))
        || (t.contains('{') && t.contains('}'))
    {
        return true;
    }
    false
}

/// Returns true if a line has strong enough alphabetic/CJK content to make a meaningful language comparison.
fn has_strong_script_signal(text: &str) -> bool {
    text.chars()
        .filter(|c| {
            let cp = *c as u32;
            c.is_ascii_alphabetic()
                || (0x4E00..=0x9FFF).contains(&cp)
                || (0x3040..=0x30FF).contains(&cp)
                || (0xAC00..=0xD7AF).contains(&cp)
        })
        .count()
        >= 4
}

fn color_distance(a: [u8; 3], b: [u8; 3]) -> i32 {
    (a[0] as i32 - b[0] as i32).abs()
        + (a[1] as i32 - b[1] as i32).abs()
        + (a[2] as i32 - b[2] as i32).abs()
}

/// Clusters sorted OCR lines into logical paragraphs using vertical spacing,
/// line height consistency, language/code boundaries, background consistency, and horizontal alignment.
pub fn cluster_lines_into_paragraphs(
    lines: &[OcrLine],
    img: Option<&RgbaImage>,
) -> Vec<OcrParagraph> {
    if lines.is_empty() {
        return Vec::new();
    }

    let line_bgs: Vec<[u8; 3]> = lines
        .iter()
        .map(|l| {
            img.map(|im| sample_border_background(im, &l.bbox).0)
                .unwrap_or([255, 255, 255])
        })
        .collect();
    let line_langs: Vec<String> = lines.iter().map(|l| detect_text_language(&l.text)).collect();
    let line_is_code: Vec<bool> = lines.iter().map(|l| is_likely_code_line(&l.text)).collect();

    let mut groups: Vec<Vec<usize>> = Vec::new();

    for (line_idx, line) in lines.iter().enumerate() {
        let mut best_group: Option<usize> = None;
        let mut best_score = f32::MAX;

        if !line_is_code[line_idx] {
            for (idx, group) in groups.iter().enumerate() {
                let last_idx = *group.last().unwrap();
                let last = &lines[last_idx];

                // Never merge into a code block
                if line_is_code[last_idx] {
                    continue;
                }

                // Never merge different primary languages (e.g. Chinese paragraph followed by English paragraph)
                if has_strong_script_signal(&last.text)
                    && has_strong_script_signal(&line.text)
                    && line_langs[last_idx] != line_langs[line_idx]
                {
                    continue;
                }

                // Never merge lines sitting on markedly different background colors (cards, badges, code blocks)
                if color_distance(line_bgs[last_idx], line_bgs[line_idx]) > 72 {
                    continue;
                }

                let avg_h = group.iter().map(|&i| lines[i].bbox.height).sum::<f32>()
                    / group.len() as f32;

                // Vertical gap between previous line bottom and current line top
                let v_gap = line.bbox.y - (last.bbox.y + last.bbox.height);
                if v_gap < -avg_h * 0.30 || v_gap > avg_h * 0.68 {
                    continue;
                }

                // Comparable font/line height (stricter so headings & captions don't merge into body)
                let h_ratio =
                    (line.bbox.height.max(avg_h)) / (line.bbox.height.min(avg_h).max(1.0));
                if h_ratio > 1.32 {
                    continue;
                }

                // Horizontal overlap or left-edge alignment
                let g_left = group
                    .iter()
                    .map(|&i| lines[i].bbox.x)
                    .fold(f32::INFINITY, f32::min);
                let g_right = group
                    .iter()
                    .map(|&i| lines[i].bbox.x + lines[i].bbox.width)
                    .fold(f32::NEG_INFINITY, f32::max);
                let g_max_w = group
                    .iter()
                    .map(|&i| lines[i].bbox.width)
                    .fold(0.0f32, f32::max);
                let l_left = line.bbox.x;
                let l_right = line.bbox.x + line.bbox.width;

                let overlap = (g_right.min(l_right) - g_left.max(l_left)).max(0.0);
                let min_w = (g_right - g_left).min(line.bbox.width).max(1.0);
                let left_aligned = (l_left - g_left).abs() <= avg_h * 2.2;

                if overlap / min_w < 0.25 && !left_aligned {
                    continue;
                }

                // Keep short standalone title / section labels separate from a much wider body line below
                if group.len() == 1 && last.bbox.width < line.bbox.width * 0.58 {
                    let lt = last.text.trim();
                    let looks_like_label = lt.ends_with(':')
                        || lt.ends_with('：')
                        || lt.ends_with(')')
                        || lt.ends_with('）')
                        || !lt.ends_with(',');
                    if looks_like_label {
                        continue;
                    }
                }

                // Respect explicit paragraph end when previous line ended a sentence well before right margin
                let last_trim = last.text.trim_end();
                let ends_sentence = last_trim.ends_with('。')
                    || last_trim.ends_with('！')
                    || last_trim.ends_with('？')
                    || last_trim.ends_with('.')
                    || last_trim.ends_with('!')
                    || last_trim.ends_with('?');
                if ends_sentence && last.bbox.width < g_max_w.max(line.bbox.width) * 0.78 {
                    continue;
                }

                let score = v_gap.abs() + (l_left - g_left).abs() * 0.25;
                if score < best_score {
                    best_score = score;
                    best_group = Some(idx);
                }
            }
        }

        if let Some(g_idx) = best_group {
            groups[g_idx].push(line_idx);
        } else {
            groups.push(vec![line_idx]);
        }
    }

    let mut paragraphs: Vec<OcrParagraph> = groups
        .into_iter()
        .enumerate()
        .map(|(i, grp_indices)| {
            let grp: Vec<&OcrLine> = grp_indices.iter().map(|&idx| &lines[idx]).collect();
            let min_x = grp.iter().map(|l| l.bbox.x).fold(f32::INFINITY, f32::min);
            let min_y = grp.iter().map(|l| l.bbox.y).fold(f32::INFINITY, f32::min);
            let max_x = grp
                .iter()
                .map(|l| l.bbox.x + l.bbox.width)
                .fold(f32::NEG_INFINITY, f32::max);
            let max_y = grp
                .iter()
                .map(|l| l.bbox.y + l.bbox.height)
                .fold(f32::NEG_INFINITY, f32::max);
            let avg_h = grp.iter().map(|l| l.bbox.height).sum::<f32>() / grp.len() as f32;

            let bbox = BBox {
                x: min_x,
                y: min_y,
                width: (max_x - min_x).max(1.0),
                height: (max_y - min_y).max(1.0),
            };

            let (bg_color, is_complex_bg) = img
                .map(|im| sample_border_background(im, &bbox))
                .unwrap_or(([255, 255, 255], false));
            let fg_color = pick_contrast_foreground(bg_color);

            // Join lines intelligently: no extra space between CJK characters, space for Latin
            let text = join_paragraph_lines(&grp);
            let line_ids = grp.iter().map(|l| l.id.clone()).collect();

            OcrParagraph {
                id: format!("p-{i}"),
                text,
                line_ids,
                bbox,
                avg_line_height: avg_h,
                bg_color,
                fg_color,
                is_complex_bg,
            }
        })
        .collect();

    resolve_paragraph_overlaps(&mut paragraphs);
    paragraphs
}

/// Ensures vertically adjacent paragraphs whose horizontal spans overlap never paint over each other.
fn resolve_paragraph_overlaps(paragraphs: &mut [OcrParagraph]) {
    if paragraphs.len() < 2 {
        return;
    }
    paragraphs.sort_by(|a, b| {
        a.bbox
            .y
            .total_cmp(&b.bbox.y)
            .then_with(|| a.bbox.x.total_cmp(&b.bbox.x))
    });

    for i in 0..paragraphs.len() {
        for j in (i + 1)..paragraphs.len() {
            let a_left = paragraphs[i].bbox.x;
            let a_right = a_left + paragraphs[i].bbox.width;
            let b_left = paragraphs[j].bbox.x;
            let b_right = b_left + paragraphs[j].bbox.width;

            let overlap_x = (a_right.min(b_right) - a_left.max(b_left)).max(0.0);
            let min_w = paragraphs[i].bbox.width.min(paragraphs[j].bbox.width).max(1.0);
            if overlap_x / min_w < 0.15 {
                continue;
            }

            let a_bottom = paragraphs[i].bbox.y + paragraphs[i].bbox.height;
            let b_top = paragraphs[j].bbox.y;
            if a_bottom > b_top {
                let mid = (a_bottom + b_top) * 0.5;
                let new_a_h = (mid - paragraphs[i].bbox.y - 0.5).max(8.0);
                let new_b_y = (mid + 0.5).max(paragraphs[i].bbox.y + new_a_h);
                let b_bottom = paragraphs[j].bbox.y + paragraphs[j].bbox.height;
                paragraphs[i].bbox.height = new_a_h;
                paragraphs[j].bbox.y = new_b_y;
                paragraphs[j].bbox.height = (b_bottom - new_b_y).max(8.0);
            }
        }
    }
}

fn join_paragraph_lines(lines: &[&OcrLine]) -> String {
    let mut out = String::new();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if idx > 0 && !out.is_empty() {
            let prev_cjk = out.chars().last().map(is_cjk).unwrap_or(false);
            let next_cjk = trimmed.chars().next().map(is_cjk).unwrap_or(false);
            if !(prev_cjk && next_cjk) {
                out.push(' ');
            }
        }
        out.push_str(trimmed);
    }
    out
}

fn is_cjk(c: char) -> bool {
    let cp = c as u32;
    (0x4E00..=0x9FFF).contains(&cp)
        || (0x3400..=0x4DBF).contains(&cp)
        || (0x3040..=0x30FF).contains(&cp)
        || (0xFF00..=0xFFEF).contains(&cp)
}

/// Samples a 2px border ring around `bbox` to estimate median background color & variance.
fn sample_border_background(img: &RgbaImage, bbox: &BBox) -> ([u8; 3], bool) {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return ([255, 255, 255], false);
    }

    let x0 = (bbox.x as i32 - 2).clamp(0, w as i32 - 1) as u32;
    let y0 = (bbox.y as i32 - 2).clamp(0, h as i32 - 1) as u32;
    let x1 = ((bbox.x + bbox.width) as i32 + 2).clamp(0, w as i32 - 1) as u32;
    let y1 = ((bbox.y + bbox.height) as i32 + 2).clamp(0, h as i32 - 1) as u32;

    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();

    let step_x = ((x1 - x0) / 24).max(1);
    let step_y = ((y1 - y0) / 16).max(1);

    let mut push_px = |px: u32, py: u32| {
        let p = img.get_pixel(px, py);
        rs.push(p[0]);
        gs.push(p[1]);
        bs.push(p[2]);
    };

    let mut x = x0;
    while x <= x1 {
        push_px(x, y0);
        push_px(x, y1);
        x += step_x;
    }
    let mut y = y0;
    while y <= y1 {
        push_px(x0, y);
        push_px(x1, y);
        y += step_y;
    }

    if rs.is_empty() {
        return ([255, 255, 255], false);
    }

    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    let med = [rs[mid], gs[mid], bs[mid]];

    // Compute mean absolute deviation to detect gradients/photos (complex background)
    let mad: f32 = rs
        .iter()
        .zip(gs.iter())
        .zip(bs.iter())
        .map(|((&r, &g), &b)| {
            (r as f32 - med[0] as f32).abs()
                + (g as f32 - med[1] as f32).abs()
                + (b as f32 - med[2] as f32).abs()
        })
        .sum::<f32>()
        / (rs.len() as f32 * 3.0);

    (med, mad > 24.0)
}

/// Selects WCAG high-contrast foreground color based on background relative luminance.
fn pick_contrast_foreground(bg: [u8; 3]) -> [u8; 3] {
    let lum = 0.299 * bg[0] as f32 + 0.587 * bg[1] as f32 + 0.114 * bg[2] as f32;
    if lum > 142.0 {
        [18, 22, 28]
    } else {
        [248, 250, 252]
    }
}
