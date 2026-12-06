//! `Content-Length` framing shared by DAP and LSP (the "base protocol").

/// Incremental parser for `Content-Length: N\r\n\r\n<body>` frames.
#[derive(Default)]
pub struct FrameParser {
    buf: Vec<u8>,
}

impl FrameParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append raw bytes read from the adapter.
    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// Next complete frame body, `Ok(None)` if more input is needed, or `Err` for a malformed header
    /// (the header is discarded so parsing can continue).
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, String> {
        let Some(header_end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            return Ok(None);
        };
        let header = String::from_utf8_lossy(&self.buf[..header_end]).into_owned();
        let mut len = None;
        for line in header.split("\r\n") {
            if let Some((k, v)) = line.split_once(':')
                && k.trim().eq_ignore_ascii_case("content-length")
            {
                len = v.trim().parse::<usize>().ok();
            }
        }
        let Some(len) = len else {
            self.buf.drain(..header_end + 4);
            return Err(format!("missing Content-Length in header {header:?}"));
        };
        let body_start = header_end + 4;
        if self.buf.len() < body_start + len {
            return Ok(None);
        }
        let body = self.buf[body_start..body_start + len].to_vec();
        self.buf.drain(..body_start + len);
        Ok(Some(body))
    }
}

/// Encode a JSON message as a frame.
pub fn encode_frame(msg: &serde_json::Value) -> Vec<u8> {
    let body = serde_json::to_vec(msg).unwrap_or_default();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(&body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn multiple_frames_in_one_buffer() {
        let mut p = FrameParser::new();
        let mut data = encode_frame(&json!({"a": 1}));
        data.extend(encode_frame(&json!({"b": "é"})));
        p.push(&data);
        assert_eq!(p.next_frame().unwrap().unwrap(), br#"{"a":1}"#);
        assert_eq!(p.next_frame().unwrap().unwrap(), "{\"b\":\"é\"}".as_bytes());
        assert_eq!(p.next_frame().unwrap(), None);
    }

    #[test]
    fn split_frames_byte_by_byte() {
        let mut p = FrameParser::new();
        let mut data = encode_frame(&json!({"x": [1, 2, 3]}));
        data.extend(b"Content-Type: application/vscode-jsonrpc; charset=utf-8\r\ncontent-length: 2\r\n\r\n{}");
        let mut frames = Vec::new();
        for b in &data {
            p.push(&[*b]);
            while let Some(f) = p.next_frame().unwrap() {
                frames.push(f);
            }
        }
        assert_eq!(frames, vec![br#"{"x":[1,2,3]}"#.to_vec(), b"{}".to_vec()]);
    }

    #[test]
    fn partial_body_waits() {
        let mut p = FrameParser::new();
        p.push(b"Content-Length: 10\r\n\r\n{\"a\":");
        assert_eq!(p.next_frame().unwrap(), None);
        p.push(b"12}");
        assert_eq!(p.next_frame().unwrap(), None);
        p.push(b"3}Content-Length: 2\r\n");
        assert_eq!(p.next_frame().unwrap().unwrap(), br#"{"a":12}3}"#);
        assert_eq!(p.next_frame().unwrap(), None);
        p.push(b"\r\n[]");
        assert_eq!(p.next_frame().unwrap().unwrap(), b"[]");
    }

    #[test]
    fn malformed_header_recovers() {
        let mut p = FrameParser::new();
        p.push(b"Bogus: 1\r\n\r\nContent-Length: 2\r\n\r\n{}");
        assert!(p.next_frame().is_err());
        assert_eq!(p.next_frame().unwrap().unwrap(), b"{}");
    }
}
