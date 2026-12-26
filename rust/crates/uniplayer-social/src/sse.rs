//! Line-buffered Server-Sent Events (SSE) parser shared by rooms and Connect streams.

/// A single decoded Server-Sent Event frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// Event name (`"message"` when no `event:` field was specified).
    pub event: String,
    /// Joined `data:` payload lines separated by `'\n'`.
    pub data: String,
}

/// Incremental UTF-8 SSE frame parser.
///
/// Correctly handles `\r\n` sequences split across chunk boundaries, standalone `\r` line
/// endings, comment lines starting with `:`, multi-line `data:` fields, and trailing frames
/// flushed on EOF.
#[derive(Debug, Default)]
pub struct SseParser {
    pending: Vec<u8>,
    saw_cr: bool,
    event: String,
    data_lines: Vec<String>,
}

impl SseParser {
    /// Creates a new empty SSE parser.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds the next raw byte chunk into the parser and returns any completed events.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        let mut out = Vec::new();
        for &byte in chunk {
            if self.saw_cr {
                self.saw_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            match byte {
                b'\r' => {
                    self.saw_cr = true;
                    if let Some(ev) = self.finish_line() {
                        out.push(ev);
                    }
                }
                b'\n' => {
                    if let Some(ev) = self.finish_line() {
                        out.push(ev);
                    }
                }
                other => self.pending.push(other),
            }
        }
        out
    }

    /// Flushes any buffered partial line or pending event at stream EOF.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        self.saw_cr = false;
        if !self.pending.is_empty() {
            if let Some(ev) = self.finish_line() {
                out.push(ev);
            }
        }
        if let Some(ev) = self.dispatch() {
            out.push(ev);
        }
        out
    }

    fn finish_line(&mut self) -> Option<SseEvent> {
        let bytes = std::mem::take(&mut self.pending);
        let line = String::from_utf8_lossy(&bytes);
        if line.is_empty() {
            return self.dispatch();
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, raw_value) = match line.split_once(':') {
            Some((f, v)) => (f, v),
            None => (line.as_ref(), ""),
        };
        let value = raw_value.strip_prefix(' ').unwrap_or(raw_value);
        match field {
            "event" => {
                self.event.clear();
                self.event.push_str(value);
            }
            "data" => {
                self.data_lines.push(value.to_string());
            }
            _ => {
                // Ignore `id`, `retry`, and unknown SSE fields.
            }
        }
        None
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        let event_name = std::mem::take(&mut self.event);
        if self.data_lines.is_empty() {
            return None;
        }
        let data = self.data_lines.join("\n");
        self.data_lines.clear();
        let event = if event_name.is_empty() {
            "message".to_string()
        } else {
            event_name
        };
        Some(SseEvent { event, data })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_named_and_default_events_across_chunks() {
        let mut parser = SseParser::new();
        let mut events = Vec::new();
        events.extend(parser.push(b"event: room\r"));
        events.extend(parser.push(b"\ndata: {\"id\":\"abc\"}\r\n\r\n"));
        events.extend(parser.push(b": heartbeat comment\n"));
        events.extend(parser.push(b"data: line1\ndata: line2\n\n"));

        assert_eq!(
            events,
            vec![
                SseEvent {
                    event: "room".to_string(),
                    data: r#"{"id":"abc"}"#.to_string(),
                },
                SseEvent {
                    event: "message".to_string(),
                    data: "line1\nline2".to_string(),
                },
            ]
        );
    }

    #[test]
    fn handles_split_crlf_and_eof_flush() {
        let mut parser = SseParser::new();
        let mut events = Vec::new();
        events.extend(parser.push(b"event: closed\r"));
        assert!(events.is_empty());
        events.extend(parser.push(b"\ndata: true\r"));
        assert!(events.is_empty());
        events.extend(parser.finish());
        assert_eq!(
            events,
            vec![SseEvent {
                event: "closed".to_string(),
                data: "true".to_string(),
            }]
        );
    }

    #[test]
    fn ignores_event_without_data() {
        let mut parser = SseParser::new();
        assert!(parser.push(b"event: ping\n\n").is_empty());
        assert!(parser.finish().is_empty());
    }

    #[test]
    fn handles_standalone_cr_and_utf8_across_chunks() {
        let mut parser = SseParser::new();
        let raw = b"event: state\rdata: {\"name\":\"\xF0\x9F";
        let tail = b"\x8E\xB5\"}\r\r";
        let mut events = parser.push(raw);
        events.extend(parser.push(tail));
        assert_eq!(
            events,
            vec![SseEvent {
                event: "state".to_string(),
                data: r#"{"name":"🎵"}"#.to_string(),
            }]
        );
    }
}
