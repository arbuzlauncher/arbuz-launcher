//! Incremental decoding of UTF-8 SSE; HTTP chunks do not align with lines or characters.
use serde_json::Value;

#[derive(Default)]
pub(super) struct Decoder {
    line: Vec<u8>,
    event: Vec<u8>,
    out: String,
    tokens: Option<u64>,
    done: bool,
    previous_cr: bool,
    started: bool,
}

impl Decoder {
    const LIMIT: usize = 2 * 1024 * 1024;

    pub(super) fn feed(&mut self, bytes: &[u8]) -> Result<bool, &'static str> {
        for slice in bytes.split_inclusive(|b| matches!(b, b'\r' | b'\n')) {
            if self.done { break; }
            // The LF of CRLF may be the first byte of a later HTTP chunk.
            if std::mem::take(&mut self.previous_cr) && slice == b"\n" { continue; }
            let (part, separator) = match slice.split_last() {
                Some((&end @ (b'\r' | b'\n'), body)) => (body, Some(end)),
                _ => (slice, None),
            };
            if self.line.len() + self.event.len() + part.len() > Self::LIMIT {
                return Err("Слишком большое событие потока ИИ");
            }
            self.line.extend_from_slice(part);
            if let Some(end) = separator {
                self.end_line();
                self.previous_cr = end == b'\r';
            }
        }
        Ok(self.done)
    }

    fn end_line(&mut self) {
        let mut line = std::mem::take(&mut self.line);
        let content = if std::mem::replace(&mut self.started, true) {
            line.as_slice()
        } else {
            // UTF-8 decode strips exactly one BOM, and only at stream start.
            line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&line)
        };
        if content.is_empty() {
            self.commit();
        } else if let Some(data) = content.strip_prefix(b"data:") {
            let data = data.strip_prefix(b" ").unwrap_or(data);
            if data == b"[DONE]" {
                // Some compatible gateways omit the empty event separator.
                self.commit();
                self.done = true;
            } else {
                if self.event.last() == Some(&b'}')
                    && data.first() == Some(&b'{')
                    && serde_json::from_slice::<Value>(&self.event).is_ok()
                {
                    self.commit();
                }
                if !self.event.is_empty() {
                    self.event.push(b'\n');
                }
                self.event.extend_from_slice(data);
            }
        }
        line.clear();
        self.line = line;
    }

    fn commit(&mut self) {
        if let Ok(v) = serde_json::from_slice::<Value>(&self.event) {
            if let Some(c) = v["choices"][0]["delta"]["content"].as_str() {
                self.out.push_str(c);
            }
            if let Some(n) = v["usage"]["total_tokens"].as_u64() {
                self.tokens = Some(n);
            }
        }
        self.event.clear();
        if self.out.len() > 24_000 {
            self.done = true;
        }
    }

    pub(super) fn finish(mut self) -> Result<(String, Option<u64>), &'static str> {
        if !self.done {
            self.end_line();
            if !self.done {
                self.commit();
            }
        }
        Ok((self.out, self.tokens))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn russian_and_emoji_survive_every_chunk_boundary_and_done_does_not_wait_for_eof() {
        let body = concat!(
            ": heartbeat\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Привет 🍉\"}}]}\r\n\r\n",
            "data: {\"usage\":{\"total_tokens\":12}}\n\n",
            "data: [DONE]\n"
        )
        .as_bytes();
        for width in 1..=body.len() {
            let mut s = Decoder::default();
            let mut ended = false;
            for part in body.chunks(width) {
                ended = s.feed(part).unwrap();
            }
            assert!(ended);
            assert!(s.feed(b"data: trailing garbage").unwrap());
            assert_eq!(s.finish().unwrap(), ("Привет 🍉".into(), Some(12)));
        }
    }

    #[test]
    fn optional_bom_and_all_sse_newlines_work_across_chunks() {
        for newline in ["\r", "\r\n", "\n"] {
            for bom in ["", "\u{feff}"] {
                let body = format!("{bom}data: {{\"choices\":[{{\"delta\":{{\"content\":\"Привет 🍉\"}}}}]}}{newline}{newline}data: [DONE]{newline}");
                for width in 1..=body.len() {
                    let mut s = Decoder::default();
                    for part in body.as_bytes().chunks(width) { s.feed(part).unwrap(); }
                    assert!(s.done);
                    assert_eq!(s.finish().unwrap().0, "Привет 🍉");
                }
            }
        }
    }

    #[test]
    fn compatible_gateway_without_blank_separators() {
        let mut s = Decoder::default();
        assert!(s.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"A\"}}]}\ndata: {\"usage\":{\"total_tokens\":8}}\ndata: [DONE]\n").unwrap());
        assert_eq!(s.finish().unwrap(), ("A".into(), Some(8)));
    }

    #[test]
    fn reads_multiline_event_and_final_event_without_newline() {
        let mut s = Decoder::default();
        s.feed(b"data: {\"choices\":\ndata: [{\"delta\":{\"content\":\"A\"}}]}\n\ndata: {\"usage\":{\"total_tokens\":7}}").unwrap();
        assert_eq!(s.finish().unwrap(), ("A".into(), Some(7)));
    }
}
