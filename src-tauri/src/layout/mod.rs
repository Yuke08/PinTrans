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

/// Detects primary language of OCR text for auto-translation routing:
/// "zh" (Chinese), "ja" (Japanese), "ko" (Korean), or "en" (default non-CJK).
pub fn detect_primary_language(lines: &[OcrLine]) -> String {
    let mut han = 0usize;
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut latin = 0usize;

    for line in lines {
        for ch in line.text.chars() {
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
    }

    let total = (han + kana + hangul + latin).max(1);
    if kana >= 2 || (kana > 0 && kana * 10 >= total) {
        "ja".to_string()
    } else if hangul >= 2 || (hangul > 0 && hangul * 10 >= total) {
        "ko".to_string()
    } else if han * 100 / total >= 15 {
        "zh".to_string()
    } else {
        "en".to_string()
    }
}

/// Clusters sorted OCR lines into logical paragraphs using vertical spacing,
/// line height consistency, and horizontal overlap/alignment.
pub fn cluster_lines_into_paragraphs(
    lines: &[OcrLine],
    img: Option<&RgbaImage>,
) -> Vec<OcrParagraph> {
    if lines.is_empty() {
        return Vec::new();
    }

    let mut groups: Vec<Vec<&OcrLine>> = Vec::new();

    for line in lines {
        let mut best_group: Option<usize> = None;
        let mut best_score = f32::MAX;

        for (idx, group) in groups.iter().enumerate() {
            let last = group.last().unwrap();
            let avg_h =
                group.iter().map(|l| l.bbox.height).sum::<f32>() / group.len() as f32;

            // Vertical gap between previous line bottom and current line top
            let v_gap = line.bbox.y - (last.bbox.y + last.bbox.height);
            if v_gap < -avg_h * 0.45 || v_gap > avg_h * 0.85 {
                continue;
            }

            // Comparable font/line height
            let h_ratio = (line.bbox.height.max(avg_h)) / (line.bbox.height.min(avg_h).max(1.0));
            if h_ratio > 1.65 {
                continue;
            }

            // Horizontal overlap or left-edge alignment
            let g_left = group.iter().map(|l| l.bbox.x).fold(f32::INFINITY, f32::min);
            let g_right = group
                .iter()
                .map(|l| l.bbox.x + l.bbox.width)
                .fold(f32::NEG_INFINITY, f32::max);
            let l_left = line.bbox.x;
            let l_right = line.bbox.x + line.bbox.width;

            let overlap = (g_right.min(l_right) - g_left.max(l_left)).max(0.0);
            let min_w = (g_right - g_left).min(line.bbox.width).max(1.0);
            let left_aligned = (l_left - g_left).abs() <= avg_h * 2.4;

            if overlap / min_w < 0.25 && !left_aligned {
                continue;
            }

            let score = v_gap.abs() + (l_left - g_left).abs() * 0.25;
            if score < best_score {
                best_score = score;
                best_group = Some(idx);
            }
        }

        if let Some(g_idx) = best_group {
            groups[g_idx].push(line);
        } else {
            groups.push(vec![line]);
        }
    }

    groups
        .into_iter()
        .enumerate()
        .map(|(i, grp)| {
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
        .collect()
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
