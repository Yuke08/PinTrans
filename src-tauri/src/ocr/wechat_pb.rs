//! Minimal, zero-dependency Protobuf wire codec for WeChatOCR (`ocr_protobuf.proto`).
//!
//! Matches `ZGGSONG/WeChatOcr`'s `ocr_protobuf.proto`:
//! - `OcrRequest`: `unknow = 1 (int32)`, `task_id = 2 (int32)`, `pic_path = 3 (PicPaths { repeated string pic_path = 1 })`
//! - `OcrResponse`: `type = 1 (int32)`, `task_id = 2 (int32)`, `err_code = 3 (int32)`, `ocr_result = 4 (OcrResult)`

#[derive(Debug, Clone, Default, PartialEq)]
pub struct WxPosXY {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct WxSingleResult {
    pub quad: Vec<WxPosXY>,
    pub text: String,
    pub confidence: f32,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct WxOcrResponse {
    pub msg_type: i32,
    pub task_id: i32,
    pub err_code: i32,
    pub has_ocr_result: bool,
    pub single_results: Vec<WxSingleResult>,
}

fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut byte = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

fn write_tag(out: &mut Vec<u8>, field_num: u32, wire_type: u32) {
    write_varint(out, ((field_num as u64) << 3) | (wire_type as u64));
}

fn write_bytes_field(out: &mut Vec<u8>, field_num: u32, bytes: &[u8]) {
    write_tag(out, field_num, 2);
    write_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

/// Encodes an `OcrRequest` matching `ocr_protobuf.proto`.
pub fn encode_ocr_request(task_id: i32, pic_path: &str) -> Vec<u8> {
    // Nested PicPaths { repeated string pic_path = 1; }
    let mut pic_paths_msg = Vec::with_capacity(pic_path.len() + 8);
    write_bytes_field(&mut pic_paths_msg, 1, pic_path.as_bytes());

    let mut out = Vec::with_capacity(pic_paths_msg.len() + 16);
    // field 1: int32 unknow = 0 (proto3 default may be omitted; task_id = 2, pic_path = 3)
    if task_id != 0 {
        write_tag(&mut out, 2, 0);
        write_varint(&mut out, task_id as i64 as u64);
    }
    write_bytes_field(&mut out, 3, &pic_paths_msg);
    out
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.data.len()
    }

    fn read_varint(&mut self) -> Result<u64, String> {
        let mut res = 0u64;
        let mut shift = 0u32;
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            res |= ((b & 0x7F) as u64) << shift;
            if (b & 0x80) == 0 {
                return Ok(res);
            }
            shift += 7;
            if shift >= 64 {
                return Err("Protobuf varint overflow".to_string());
            }
        }
        Err("Unexpected EOF reading protobuf varint".to_string())
    }

    fn read_fixed32(&mut self) -> Result<u32, String> {
        if self.pos + 4 > self.data.len() {
            return Err("Unexpected EOF reading protobuf fixed32".to_string());
        }
        let val = u32::from_le_bytes([
            self.data[self.pos],
            self.data[self.pos + 1],
            self.data[self.pos + 2],
            self.data[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(val)
    }

    fn read_f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_bits(self.read_fixed32()?))
    }

    fn read_bytes(&mut self) -> Result<&'a [u8], String> {
        let len = self.read_varint()? as usize;
        if self.pos.saturating_add(len) > self.data.len() {
            return Err("Unexpected EOF reading protobuf length-delimited field".to_string());
        }
        let slice = &self.data[self.pos..self.pos + len];
        self.pos += len;
        Ok(slice)
    }

    fn skip_field(&mut self, wire_type: u32) -> Result<(), String> {
        match wire_type {
            0 => {
                let _ = self.read_varint()?;
                Ok(())
            }
            1 => {
                if self.pos + 8 > self.data.len() {
                    return Err("Unexpected EOF skipping fixed64".to_string());
                }
                self.pos += 8;
                Ok(())
            }
            2 => {
                let _ = self.read_bytes()?;
                Ok(())
            }
            5 => {
                let _ = self.read_fixed32()?;
                Ok(())
            }
            other => Err(format!("Unsupported protobuf wire type: {other}")),
        }
    }
}

fn decode_pos_xy(data: &[u8]) -> Result<WxPosXY, String> {
    let mut r = Reader::new(data);
    let mut pt = WxPosXY::default();
    while !r.is_eof() {
        let tag = r.read_varint()?;
        let field = (tag >> 3) as u32;
        let wire = (tag & 0x7) as u32;
        match (field, wire) {
            (1, 5) => pt.x = r.read_f32()?,
            (2, 5) => pt.y = r.read_f32()?,
            _ => r.skip_field(wire)?,
        }
    }
    Ok(pt)
}

fn decode_result_pos(data: &[u8]) -> Result<Vec<WxPosXY>, String> {
    let mut r = Reader::new(data);
    let mut pts = Vec::new();
    while !r.is_eof() {
        let tag = r.read_varint()?;
        let field = (tag >> 3) as u32;
        let wire = (tag & 0x7) as u32;
        match (field, wire) {
            (1, 2) => {
                let sub = r.read_bytes()?;
                pts.push(decode_pos_xy(sub)?);
            }
            _ => r.skip_field(wire)?,
        }
    }
    Ok(pts)
}

fn decode_single_result(data: &[u8]) -> Result<WxSingleResult, String> {
    let mut r = Reader::new(data);
    let mut out = WxSingleResult::default();
    while !r.is_eof() {
        let tag = r.read_varint()?;
        let field = (tag >> 3) as u32;
        let wire = (tag & 0x7) as u32;
        match (field, wire) {
            (1, 2) => {
                let sub = r.read_bytes()?;
                out.quad.extend(decode_result_pos(sub)?);
            }
            (2, 2) => {
                let bytes = r.read_bytes()?;
                out.text = String::from_utf8_lossy(bytes).to_string();
            }
            (3, 5) => out.confidence = r.read_f32()?,
            (5, 5) => out.left = r.read_f32()?,
            (6, 5) => out.top = r.read_f32()?,
            (7, 5) => out.right = r.read_f32()?,
            (8, 5) => out.bottom = r.read_f32()?,
            _ => r.skip_field(wire)?,
        }
    }
    Ok(out)
}

fn decode_ocr_result(data: &[u8]) -> Result<Vec<WxSingleResult>, String> {
    let mut r = Reader::new(data);
    let mut lines = Vec::new();
    while !r.is_eof() {
        let tag = r.read_varint()?;
        let field = (tag >> 3) as u32;
        let wire = (tag & 0x7) as u32;
        match (field, wire) {
            (1, 2) => {
                let sub = r.read_bytes()?;
                lines.push(decode_single_result(sub)?);
            }
            _ => r.skip_field(wire)?,
        }
    }
    Ok(lines)
}

/// Decodes an `OcrResponse` protobuf payload returned from `WeChatOCR.exe`.
pub fn decode_ocr_response(data: &[u8]) -> Result<WxOcrResponse, String> {
    let mut r = Reader::new(data);
    let mut resp = WxOcrResponse::default();
    while !r.is_eof() {
        let tag = r.read_varint()?;
        let field = (tag >> 3) as u32;
        let wire = (tag & 0x7) as u32;
        match (field, wire) {
            (1, 0) => resp.msg_type = r.read_varint()? as i32,
            (2, 0) => resp.task_id = r.read_varint()? as i32,
            (3, 0) => resp.err_code = r.read_varint()? as i32,
            (4, 2) => {
                let sub = r.read_bytes()?;
                resp.has_ocr_result = true;
                resp.single_results.extend(decode_ocr_result(sub)?);
            }
            _ => r.skip_field(wire)?,
        }
    }
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_f32_field(out: &mut Vec<u8>, field_num: u32, v: f32) {
        write_tag(out, field_num, 5);
        out.extend_from_slice(&v.to_bits().to_le_bytes());
    }

    #[test]
    fn test_encode_ocr_request_wire_format() {
        let bytes = encode_ocr_request(7, r"C:\Temp\a.png");
        // field 2 (varint 7): 0x10 0x07
        // field 3 (len-delimited): nested field 1 (len-delimited "C:\Temp\a.png")
        let mut r = Reader::new(&bytes);
        let mut task_id = -1;
        let mut path = String::new();
        while !r.is_eof() {
            let tag = r.read_varint().unwrap();
            match (tag >> 3, tag & 7) {
                (2, 0) => task_id = r.read_varint().unwrap() as i32,
                (3, 2) => {
                    let sub = r.read_bytes().unwrap();
                    let mut sr = Reader::new(sub);
                    let stag = sr.read_varint().unwrap();
                    assert_eq!(stag >> 3, 1);
                    assert_eq!(stag & 7, 2);
                    path = String::from_utf8(sr.read_bytes().unwrap().to_vec()).unwrap();
                }
                _ => panic!("unexpected field"),
            }
        }
        assert_eq!(task_id, 7);
        assert_eq!(path, r"C:\Temp\a.png");
    }

    #[test]
    fn test_decode_ocr_response_with_quad_and_bbox() {
        let mut pos_msg = Vec::new();
        for (x, y) in [(10.0f32, 20.0f32), (110.0, 20.0), (110.0, 44.0), (10.0, 44.0)] {
            let mut xy = Vec::new();
            write_f32_field(&mut xy, 1, x);
            write_f32_field(&mut xy, 2, y);
            write_bytes_field(&mut pos_msg, 1, &xy);
        }

        let mut single = Vec::new();
        write_bytes_field(&mut single, 1, &pos_msg);
        write_bytes_field(&mut single, 2, "你好 PinTrans".as_bytes());
        write_f32_field(&mut single, 3, 0.985);
        write_f32_field(&mut single, 5, 10.0);
        write_f32_field(&mut single, 6, 20.0);
        write_f32_field(&mut single, 7, 110.0);
        write_f32_field(&mut single, 8, 44.0);

        let mut ocr_res = Vec::new();
        write_bytes_field(&mut ocr_res, 1, &single);

        let mut resp_bytes = Vec::new();
        write_tag(&mut resp_bytes, 2, 0);
        write_varint(&mut resp_bytes, 3);
        write_bytes_field(&mut resp_bytes, 4, &ocr_res);

        let decoded = decode_ocr_response(&resp_bytes).expect("decode must succeed");
        assert_eq!(decoded.msg_type, 0);
        assert_eq!(decoded.task_id, 3);
        assert_eq!(decoded.err_code, 0);
        assert!(decoded.has_ocr_result);
        assert_eq!(decoded.single_results.len(), 1);
        let line = &decoded.single_results[0];
        assert_eq!(line.text, "你好 PinTrans");
        assert!((line.confidence - 0.985).abs() < 1e-4);
        assert_eq!(line.quad.len(), 4);
        assert_eq!((line.left, line.top, line.right, line.bottom), (10.0, 20.0, 110.0, 44.0));
    }
}
