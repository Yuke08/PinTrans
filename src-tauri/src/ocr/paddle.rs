use crate::layout::{
    cluster_lines_into_paragraphs, detect_primary_language, BBox, OcrLine, OcrResult,
};
use crate::model_mgr;
use crate::ocr::OcrProvider;
use image::imageops::FilterType;
use image::RgbaImage;
use ort::environment::Environment;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Instant;

static ORT_ENV: OnceLock<Environment> = OnceLock::new();

fn shared_ort_env() -> Result<&'static Environment, String> {
    if let Some(env) = ORT_ENV.get() {
        return Ok(env);
    }
    let created = ort::init()
        .with_name("PinTrans")
        .build()
        .map_err(|e| format!("Failed to initialize ONNX Runtime environment: {e}"))?;
    let _ = ORT_ENV.set(created);
    ORT_ENV
        .get()
        .ok_or_else(|| "Failed to retrieve ORT environment".to_string())
}

struct RecBundle {
    session: Session,
    dict: Vec<String>,
}

pub struct PaddleOcrProvider {
    resource_dir: PathBuf,
    det_session: Mutex<Option<Session>>,
    rec_sessions: Mutex<HashMap<String, RecBundle>>,
}

impl PaddleOcrProvider {
    pub fn new(resource_dir: PathBuf) -> Self {
        Self {
            resource_dir,
            det_session: Mutex::new(None),
            rec_sessions: Mutex::new(HashMap::new()),
        }
    }

    fn resolve_model_file(&self, filename: &str) -> Result<PathBuf, String> {
        // 1. User downloaded models directory (%APPDATA%\PinTrans\models)
        if let Some(user_dir) = model_mgr::user_models_dir() {
            let p = user_dir.join(filename);
            if p.exists() && p.metadata().map(|m| m.len() > 1000).unwrap_or(false) {
                return Ok(p);
            }
        }

        // 2. Bundled Tauri resource directory (prod & dev)
        let candidates = [
            self.resource_dir.join("resources").join("models").join(filename),
            self.resource_dir.join("models").join(filename),
            self.resource_dir.join(filename),
            PathBuf::from("src-tauri").join("resources").join("models").join(filename),
            PathBuf::from("resources").join("models").join(filename),
        ];

        for c in candidates {
            if c.exists() && c.metadata().map(|m| m.len() > 1000).unwrap_or(false) {
                return Ok(c);
            }
        }

        Err(format!("OCR model file not found: {filename}"))
    }

    fn load_session(path: &PathBuf) -> Result<Session, String> {
        let env = shared_ort_env()?;
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 4))
            .unwrap_or(4);

        Session::builder(env)
            .map_err(|e| format!("ORT session builder error: {e}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| format!("ORT opt level error: {e}"))?
            .with_intra_threads(threads)
            .map_err(|e| format!("ORT threads error: {e}"))?
            .commit_from_file(path)
            .map_err(|e| format!("Failed to load ONNX model {}: {e}", path.display()))
    }

    fn extract_dictionary(&self, session: &Session, lang: &str) -> Result<Vec<String>, String> {
        // RapidOCR ONNX models embed the character table in custom metadata "character"
        if let Ok(meta) = session.metadata() {
            if let Some(chars_raw) = meta.custom("character") {
                let mut dict: Vec<String> = chars_raw
                    .lines()
                    .map(|l| l.trim_end_matches('\r').to_string())
                    .collect();
                if dict.len() > 100 {
                    // PaddleOCR CTC uses blank=0, then dict[0..], then trailing space
                    dict.push(" ".to_string());
                    return Ok(dict);
                }
            }
        }

        // Fallback to external dictionary txt file
        let dict_name = match lang {
            "ja" => "japan_dict.txt",
            "ko" => "korean_dict.txt",
            _ => "ppocr_keys_v1.txt",
        };
        let path = self.resolve_model_file(dict_name)?;
        let content = std::fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read dict {}: {e}", path.display()))?;
        let mut dict: Vec<String> = content
            .lines()
            .map(|l| l.trim_end_matches('\r').to_string())
            .collect();
        dict.push(" ".to_string());
        Ok(dict)
    }

    fn detect_boxes(&self, img: &RgbaImage) -> Result<Vec<BBox>, String> {
        let mut det_guard = self.det_session.lock();
        if det_guard.is_none() {
            let det_path = self.resolve_model_file("ch_PP-OCRv4_det_infer.onnx")?;
            *det_guard = Some(Self::load_session(&det_path)?);
        }
        let session = det_guard.as_mut().unwrap();

        let (orig_w, orig_h) = img.dimensions();
        // Add border-replicated padding so tight selections near x=0 / y=0 never lose DBNet edge response
        const DET_PAD: u32 = 16;
        let padded = pad_image_replicate(img, DET_PAD, DET_PAD, DET_PAD, DET_PAD);
        let (pad_w, pad_h) = padded.dimensions();

        let max_side = 1280.0f32;
        let ratio = if (pad_w.max(pad_h) as f32) > max_side {
            max_side / pad_w.max(pad_h) as f32
        } else {
            1.0
        };

        let target_w = (((pad_w as f32 * ratio) / 32.0).round().max(1.0) as u32) * 32;
        let target_h = (((pad_h as f32 * ratio) / 32.0).round().max(1.0) as u32) * 32;

        let resized = image::imageops::resize(&padded, target_w, target_h, FilterType::Triangle);

        // NCHW float32 normalized with ImageNet mean/std (RGB)
        let hw = (target_w * target_h) as usize;
        let mut input = vec![0.0f32; 3 * hw];
        const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
        const STD: [f32; 3] = [0.229, 0.224, 0.225];

        for y in 0..target_h as usize {
            for x in 0..target_w as usize {
                let p = resized.get_pixel(x as u32, y as u32);
                let idx = y * target_w as usize + x;
                input[idx] = (p[0] as f32 / 255.0 - MEAN[0]) / STD[0];
                input[hw + idx] = (p[1] as f32 / 255.0 - MEAN[1]) / STD[1];
                input[2 * hw + idx] = (p[2] as f32 / 255.0 - MEAN[2]) / STD[2];
            }
        }

        let tensor = Tensor::from_array((
            [1usize, 3, target_h as usize, target_w as usize],
            input,
        ))
        .map_err(|e| format!("Det tensor error: {e}"))?;

        let outputs = session
            .run(ort::inputs![tensor])
            .map_err(|e| format!("Det inference failed: {e}"))?;

        let (shape, prob_map) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("Det extract error: {e}"))?;

        let map_h = shape[2] as usize;
        let map_w = shape[3] as usize;

        let scale_x = pad_w as f32 / map_w as f32;
        let scale_y = pad_h as f32 / map_h as f32;

        let padded_boxes =
            extract_dbnet_boxes(prob_map, map_w, map_h, scale_x, scale_y, pad_w, pad_h);

        let pad_f = DET_PAD as f32;
        let boxes = padded_boxes
            .into_iter()
            .filter_map(|b| {
                let x0 = (b.x - pad_f).clamp(0.0, orig_w as f32);
                let y0 = (b.y - pad_f).clamp(0.0, orig_h as f32);
                let x1 = (b.x + b.width - pad_f).clamp(0.0, orig_w as f32);
                let y1 = (b.y + b.height - pad_f).clamp(0.0, orig_h as f32);
                let fw = x1 - x0;
                let fh = y1 - y0;
                if fw >= 4.0 && fh >= 4.0 {
                    Some(BBox {
                        x: x0,
                        y: y0,
                        width: fw,
                        height: fh,
                    })
                } else {
                    None
                }
            })
            .collect();
        Ok(boxes)
    }

    fn recognize_lines(
        &self,
        img: &RgbaImage,
        boxes: &[BBox],
        lang: &str,
    ) -> Result<Vec<OcrLine>, String> {
        let model_key = match lang {
            "ja" => "ja",
            "ko" => "ko",
            _ => "ch",
        };
        let rec_filename = match model_key {
            "ja" => "japan_PP-OCRv3_rec_infer.onnx",
            "ko" => "korean_PP-OCRv3_rec_infer.onnx",
            _ => "ch_PP-OCRv4_rec_infer.onnx",
        };

        let mut map_guard = self.rec_sessions.lock();
        if !map_guard.contains_key(model_key) {
            let rec_path = self
                .resolve_model_file(rec_filename)
                .or_else(|_| self.resolve_model_file("ch_PP-OCRv4_rec_infer.onnx"))?;
            let session = Self::load_session(&rec_path)?;
            let dict = self.extract_dictionary(&session, model_key)?;
            map_guard.insert(model_key.to_string(), RecBundle { session, dict });
        }

        let bundle = map_guard.get_mut(model_key).unwrap();
        let (img_w, img_h) = img.dimensions();
        let mut results = Vec::new();

        for (idx, b) in boxes.iter().enumerate() {
            let x0 = (b.x.floor() as i32).clamp(0, img_w as i32 - 1) as u32;
            let y0 = (b.y.floor() as i32).clamp(0, img_h as i32 - 1) as u32;
            let cw = (b.width.ceil() as u32).clamp(1, img_w - x0);
            let ch = (b.height.ceil() as u32).clamp(1, img_h - y0);
            if cw < 4 || ch < 4 {
                continue;
            }

            // Expand slightly horizontally & vertically with border replication so first/last glyphs
            // and top/bottom strokes are never clipped and CTC gets clean blank margins
            let pad_x = ((ch as f32) * 0.20).round().clamp(3.0, 8.0) as u32;
            let pad_y = ((ch as f32) * 0.08).round().clamp(1.0, 4.0) as u32;
            let raw_crop = image::imageops::crop_imm(img, x0, y0, cw, ch).to_image();
            let crop = pad_image_replicate(&raw_crop, pad_x, pad_x, pad_y, pad_y);
            let (crop_w, crop_h) = crop.dimensions();

            let rec_h = 48u32;
            // Preserve true aspect ratio for long lines (previous 1280 cap squashed wide lines >2x!)
            let rec_w = ((crop_w as f32 * (rec_h as f32 / crop_h as f32)).ceil() as u32)
                .clamp(48, 4096);
            let resized = image::imageops::resize(&crop, rec_w, rec_h, FilterType::CatmullRom);

            let hw = (rec_w * rec_h) as usize;
            let mut input = vec![0.0f32; 3 * hw];
            for y in 0..rec_h as usize {
                for x in 0..rec_w as usize {
                    let p = resized.get_pixel(x as u32, y as u32);
                    let pos = y * rec_w as usize + x;
                    // PaddleOCR rec normalizes (px/255 - 0.5) / 0.5 in BGR order
                    input[pos] = (p[2] as f32 / 255.0 - 0.5) / 0.5;
                    input[hw + pos] = (p[1] as f32 / 255.0 - 0.5) / 0.5;
                    input[2 * hw + pos] = (p[0] as f32 / 255.0 - 0.5) / 0.5;
                }
            }

            let tensor =
                Tensor::from_array(([1usize, 3, rec_h as usize, rec_w as usize], input))
                    .map_err(|e| format!("Rec tensor error: {e}"))?;

            let outputs = bundle
                .session
                .run(ort::inputs![tensor])
                .map_err(|e| format!("Rec inference failed: {e}"))?;

            let (shape, logits) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| format!("Rec extract error: {e}"))?;

            let steps = shape[1] as usize;
            let classes = shape[2] as usize;

            let (text, conf) = ctc_greedy_decode(logits, steps, classes, &bundle.dict);
            let trimmed = text.trim().to_string();
            if trimmed.is_empty() || conf < 0.55 {
                continue;
            }

            let quad = [
                (b.x, b.y),
                (b.x + b.width, b.y),
                (b.x + b.width, b.y + b.height),
                (b.x, b.y + b.height),
            ];

            results.push(OcrLine {
                id: format!("line-{idx}"),
                text: trimmed,
                confidence: conf,
                quad,
                bbox: b.clone(),
            });
        }

        Ok(results)
    }
}

impl OcrProvider for PaddleOcrProvider {
    fn name(&self) -> &'static str {
        "PaddleOCR (ch_PP-OCRv4)"
    }

    fn recognize(&self, png_bytes: &[u8], lang_model: &str) -> Result<OcrResult, String> {
        let start = Instant::now();
        let dyn_img = image::load_from_memory(png_bytes)
            .map_err(|e| format!("Decode OCR input image failed: {e}"))?;
        let rgba = dyn_img.to_rgba8();
        let (w, h) = rgba.dimensions();

        let boxes = self.detect_boxes(&rgba)?;
        let raw_lines = self.recognize_lines(&rgba, &boxes, lang_model)?;
        let detected_lang = detect_primary_language(&raw_lines);
        let paragraphs = cluster_lines_into_paragraphs(&raw_lines, Some(&rgba));

        Ok(OcrResult {
            image_width: w,
            image_height: h,
            detected_lang,
            engine_used: self.name().to_string(),
            fallback_notice: None,
            elapsed_ms: start.elapsed().as_millis() as u64,
            paragraphs,
            raw_lines,
        })
    }
}

/// Pads an RGBA image by replicating border pixels so DBNet/CTC never clips text near edges.
fn pad_image_replicate(
    img: &RgbaImage,
    left: u32,
    right: u32,
    top: u32,
    bottom: u32,
) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return img.clone();
    }
    let nw = w + left + right;
    let nh = h + top + bottom;
    let mut out = RgbaImage::new(nw, nh);
    for y in 0..nh {
        let sy = y.saturating_sub(top).min(h - 1);
        for x in 0..nw {
            let sx = x.saturating_sub(left).min(w - 1);
            out.put_pixel(x, y, *img.get_pixel(sx, sy));
        }
    }
    out
}

/// Pure-Rust DBNet post-processing: binary threshold + BFS connected components + unclip expansion.
fn extract_dbnet_boxes(
    prob_map: &[f32],
    w: usize,
    h: usize,
    scale_x: f32,
    scale_y: f32,
    orig_w: u32,
    orig_h: u32,
) -> Vec<BBox> {
    const THRESH: f32 = 0.30;
    const BOX_SCORE_THRESH: f32 = 0.45;

    let mut visited = vec![false; w * h];
    let mut boxes = Vec::new();
    let mut queue = VecDeque::new();

    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            if visited[idx] || prob_map[idx] <= THRESH {
                continue;
            }

            visited[idx] = true;
            queue.push_back((x, y));

            let mut min_x = x;
            let mut max_x = x;
            let mut min_y = y;
            let mut max_y = y;
            let mut sum_prob = 0.0f32;
            let mut count = 0usize;

            while let Some((cx, cy)) = queue.pop_front() {
                let p = prob_map[cy * w + cx];
                sum_prob += p;
                count += 1;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                for dy in -1isize..=1 {
                    for dx in -1isize..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = cx as isize + dx;
                        let ny = cy as isize + dy;
                        if nx >= 0 && nx < w as isize && ny >= 0 && ny < h as isize {
                            let nidx = ny as usize * w + nx as usize;
                            if !visited[nidx] && prob_map[nidx] > THRESH {
                                visited[nidx] = true;
                                queue.push_back((nx as usize, ny as usize));
                            }
                        }
                    }
                }
            }

            let bw = (max_x - min_x + 1) as f32;
            let bh = (max_y - min_y + 1) as f32;
            if count < 6 || bw < 4.0 || bh < 3.0 {
                continue;
            }
            if (sum_prob / count as f32) < BOX_SCORE_THRESH {
                continue;
            }

            // DBNet polygon unclip approximation (matches ~1.6x unclip ratio)
            let area = bw * bh;
            let perim = 2.0 * (bw + bh);
            let dist = (area * 1.55 / perim).clamp(1.5, bh * 0.75);

            let ex0 = ((min_x as f32 - dist * 1.15) * scale_x).clamp(0.0, orig_w as f32 - 1.0);
            let ey0 = ((min_y as f32 - dist * 0.90) * scale_y).clamp(0.0, orig_h as f32 - 1.0);
            let ex1 = ((max_x as f32 + 1.0 + dist * 1.15) * scale_x).clamp(0.0, orig_w as f32);
            let ey1 = ((max_y as f32 + 1.0 + dist * 0.90) * scale_y).clamp(0.0, orig_h as f32);

            let fw = ex1 - ex0;
            let fh = ey1 - ey0;
            if fw >= 6.0 && fh >= 6.0 {
                boxes.push(BBox {
                    x: ex0,
                    y: ey0,
                    width: fw,
                    height: fh,
                });
            }
        }
    }

    // Strict total-order sort by Y, then group same-row boxes and sort each row by X
    boxes.sort_by(|a, b| a.y.total_cmp(&b.y).then_with(|| a.x.total_cmp(&b.x)));

    let mut ordered = Vec::with_capacity(boxes.len());
    let mut row: Vec<BBox> = Vec::new();
    for b in boxes {
        if let Some(first) = row.first() {
            let thresh = first.height.min(b.height) * 0.55;
            if (b.y - first.y).abs() <= thresh {
                row.push(b);
                continue;
            }
            row.sort_by(|a, b| a.x.total_cmp(&b.x));
            ordered.append(&mut row);
        }
        row.push(b);
    }
    if !row.is_empty() {
        row.sort_by(|a, b| a.x.total_cmp(&b.x));
        ordered.append(&mut row);
    }

    ordered
}

fn ctc_greedy_decode(logits: &[f32], steps: usize, classes: usize, dict: &[String]) -> (String, f32) {
    let mut text = String::new();
    let mut prev_idx = 0usize;
    let mut conf_sum = 0.0f32;
    let mut conf_cnt = 0usize;

    for t in 0..steps {
        let row = &logits[t * classes..(t + 1) * classes];
        let mut best_i = 0usize;
        let mut best_v = f32::NEG_INFINITY;
        for (i, &v) in row.iter().enumerate() {
            if v > best_v {
                best_v = v;
                best_i = i;
            }
        }

        if best_i > 0 && best_i != prev_idx {
            if let Some(ch) = dict.get(best_i - 1) {
                text.push_str(ch);
                conf_sum += best_v.clamp(0.0, 1.0);
                conf_cnt += 1;
            }
        }
        prev_idx = best_i;
    }

    let avg_conf = if conf_cnt > 0 {
        conf_sum / conf_cnt as f32
    } else {
        0.0
    };
    (text, avg_conf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pad_image_replicate_preserves_border_colors() {
        let mut img = RgbaImage::new(4, 3);
        img.put_pixel(0, 0, image::Rgba([10, 20, 30, 255]));
        img.put_pixel(3, 2, image::Rgba([200, 210, 220, 255]));
        let padded = pad_image_replicate(&img, 2, 3, 1, 2);
        assert_eq!(padded.dimensions(), (9, 6));
        assert_eq!(*padded.get_pixel(0, 0), image::Rgba([10, 20, 30, 255]));
        assert_eq!(*padded.get_pixel(2, 1), image::Rgba([10, 20, 30, 255]));
        assert_eq!(*padded.get_pixel(8, 5), image::Rgba([200, 210, 220, 255]));
    }

    #[test]
    fn diag_ocr_sample_if_provided() {
        let Ok(path) = std::env::var("PINTRANS_DIAG_IMG") else {
            return;
        };
        let bytes = std::fs::read(&path).expect("read diag image");
        let provider = PaddleOcrProvider::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")));
        let res = provider.recognize(&bytes, "ch").expect("ocr");
        println!("=== OCR DIAG ({path}) ===");
        println!(
            "image={}x{}, lang={}, elapsed={}ms",
            res.image_width, res.image_height, res.detected_lang, res.elapsed_ms
        );
        for l in &res.raw_lines {
            println!(
                "  LINE [{}] bbox=({:.1},{:.1},{:.1}x{:.1}) conf={:.3} text={:?}",
                l.id, l.bbox.x, l.bbox.y, l.bbox.width, l.bbox.height, l.confidence, l.text
            );
        }
        for p in &res.paragraphs {
            println!(
                "  PARA [{}] bbox=({:.1},{:.1},{:.1}x{:.1}) avg_h={:.1} lines={:?} text={:?}",
                p.id, p.bbox.x, p.bbox.y, p.bbox.width, p.bbox.height, p.avg_line_height, p.line_ids, p.text
            );
        }
    }
}
