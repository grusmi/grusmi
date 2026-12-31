const EVENT_LIMIT: usize = 1024 * 1024;
const BYTE_ORDER_MARK: &[u8] = b"\xef\xbb\xbf";

#[derive(Debug)]
pub struct Decoder {
    limit: usize,
    line: Vec<u8>,
    data: Option<String>,
    started: bool,
}

impl Default for Decoder {
    fn default() -> Self {
        Decoder::with_limit(EVENT_LIMIT)
    }
}

impl Decoder {
    pub fn with_limit(limit: usize) -> Decoder {
        Decoder {
            limit,
            line: Vec::new(),
            data: None,
            started: false,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>, String> {
        let mut events = Vec::new();
        let mut pieces = bytes.split(|byte| *byte == b'\n').peekable();
        while let Some(piece) = pieces.next() {
            self.line.extend_from_slice(piece);
            if self.line.len() + self.data.as_ref().map_or(0, String::len) > self.limit {
                return Err(format!("an event is larger than {} bytes", self.limit));
            }
            if pieces.peek().is_some() {
                let line = std::mem::take(&mut self.line);
                events.extend(self.take(&line));
            }
        }
        Ok(events)
    }

    pub fn finish(mut self) -> Option<String> {
        let line = std::mem::take(&mut self.line);
        self.take(&line).or(self.data)
    }

    fn take(&mut self, line: &[u8]) -> Option<String> {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let first = !std::mem::replace(&mut self.started, true);
        let marked = line.strip_prefix(BYTE_ORDER_MARK).filter(|_| first);
        self.read(marked.unwrap_or(line))
    }

    fn read(&mut self, line: &[u8]) -> Option<String> {
        if line.is_empty() {
            return self.data.take();
        }
        let value = line.strip_prefix(b"data:")?;
        let value = value.strip_prefix(b" ").unwrap_or(value);
        let text = String::from_utf8_lossy(value);
        match &mut self.data {
            Some(data) => {
                data.push('\n');
                data.push_str(&text);
            }
            None => self.data = Some(text.into_owned()),
        }
        None
    }
}
