use std::cell::Cell;
use std::fmt;
use std::io::{self, BufRead};

use serde::Deserializer as _;
use serde::de::{IgnoredAny, MapAccess, Visitor};
use tokio::sync::mpsc;

use crate::protocol::bridge::MAX_LINE_BYTES;

// History and the existing native read-policy/summary exchanges carry larger payloads.
const MAX_CONTROL_BYTES: usize = 16 * 1024 * 1024;
const LARGE_REQUEST_CONTROLS: &[&str] = &[
    "iteration.summary.ack",
    "read_file.policy.ack",
    "turn.start",
];

pub(super) fn large_control(bytes: &[u8], prefix: bool) -> bool {
    struct Header<'a> {
        prefix: bool,
        matched: &'a Cell<bool>,
    }
    impl<'de> Visitor<'de> for Header<'_> {
        type Value = bool;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a control frame")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
            let mut large = false;
            while let Some(key) = map.next_key::<String>()? {
                if key == "type" {
                    let kind = map.next_value::<String>()?;
                    if large {
                        return Ok(false);
                    }
                    large = LARGE_REQUEST_CONTROLS.contains(&kind.as_str());
                    if self.prefix || !large {
                        self.matched.set(large);
                        return Ok(large);
                    }
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(large)
        }
    }
    // In prefix mode the remaining object may be incomplete. Record a fully
    // decoded discriminator separately from serde's end-of-object check.
    let matched = Cell::new(false);
    let parsed = serde_json::Deserializer::from_slice(bytes).deserialize_map(Header {
        prefix,
        matched: &matched,
    });
    if prefix {
        matched.get()
    } else {
        parsed.unwrap_or(false)
    }
}

pub(super) enum Line {
    Frame(Vec<u8>),
    Invalid,
}

pub(super) fn read_lines(mut reader: impl BufRead, input: mpsc::Sender<Line>) -> io::Result<()> {
    let mut line = Vec::new();
    let mut limit = MAX_LINE_BYTES;
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            if !line.is_empty() {
                drop(input.blocking_send(Line::Invalid));
            }
            return Ok(());
        }
        let newline = buf.iter().position(|&b| b == b'\n');
        let size = newline.unwrap_or(buf.len());
        let take = size.min(limit - line.len());
        line.extend_from_slice(&buf[..take]);
        reader.consume(take);
        if take < size {
            if limit == MAX_LINE_BYTES && large_control(&line, true) {
                limit = MAX_CONTROL_BYTES;
                continue;
            }
            if input.blocking_send(Line::Invalid).is_err() {
                return Ok(());
            }
            line.clear();
            reader.skip_until(b'\n')?;
            limit = MAX_LINE_BYTES;
        } else if newline.is_some() {
            reader.consume(1);
            if input
                .blocking_send(Line::Frame(std::mem::take(&mut line)))
                .is_err()
            {
                return Ok(());
            }
            limit = MAX_LINE_BYTES;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn only_a_legacy_control_discriminator_allows_a_large_frame() {
        let mut bytes = br#"{"type":"turn.start","text":""#.to_vec();
        bytes.extend(std::iter::repeat_n(b'x', MAX_LINE_BYTES));
        bytes.extend_from_slice(b"\"}\n");
        let (send, mut receive) = mpsc::channel(1);
        read_lines(Cursor::new(bytes), send).unwrap();
        assert!(
            matches!(receive.blocking_recv(), Some(Line::Frame(line)) if large_control(&line, false))
        );
        assert!(!large_control(
            br#"{"type":"turn.start","type":"tool.result"}"#,
            false
        ));
    }

    #[test]
    fn byte_limit_rejects_an_unterminated_line_and_preserves_the_next_frame() {
        let mut bytes = vec![b'a'; MAX_LINE_BYTES];
        bytes.push(b'\n');
        bytes.extend(std::iter::repeat_n(b'a', MAX_LINE_BYTES + 1));
        bytes.extend_from_slice(b"\n{}\n");
        bytes.extend(std::iter::repeat_n(b'a', MAX_LINE_BYTES + 1));
        let (send, mut receive) = mpsc::channel(4);
        read_lines(Cursor::new(bytes), send).unwrap();
        assert!(
            matches!(receive.blocking_recv(), Some(Line::Frame(line)) if line.len() == MAX_LINE_BYTES)
        );
        assert!(matches!(receive.blocking_recv(), Some(Line::Invalid)));
        assert!(matches!(receive.blocking_recv(), Some(Line::Frame(line)) if line == b"{}"));
        assert!(matches!(receive.blocking_recv(), Some(Line::Invalid)));
    }

    #[test]
    fn large_control_lists_match_the_generated_schema() {
        let schema: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../docs/api/compute-host-frames.schema.json"
        ))
        .unwrap();
        let request: Vec<&str> = schema["x-large-controls"]["request"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect();
        let response: Vec<&str> = schema["x-large-controls"]["response"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect();
        assert_eq!(request, LARGE_REQUEST_CONTROLS);
        for bridge_kind in ["tool.call", "tool.result", "tool.progress"] {
            assert!(!request.contains(&bridge_kind));
            assert!(!response.contains(&bridge_kind));
        }
    }
}
