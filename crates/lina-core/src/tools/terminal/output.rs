//! What the model reads of a command: its output masked for the values of its secrets, cut to a head and a tail,
//! without terminal escapes, redacted; and what its exit code usually means.

use std::collections::VecDeque;
use std::sync::LazyLock;

use regex::Regex;

use crate::redact::{self, Exact};

/// The bytes kept from the start of the output: 40 % of the 50,000 the Python reference keeps.
const HEAD: usize = 20_000;
/// The bytes kept from the end of the output.
const TAIL: usize = 30_000;

/// CSI, OSC to BEL or ST, DCS, SOS, PM and APC to ST, the other escapes, then their 8-bit forms. The output is decoded
/// first, so an 8-bit form is the code point U+0080 to U+009F, as in the Python reference; a raw byte of that range is
/// not UTF-8 and became U+FFFD.
static ANSI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\x1b(?:\[[\x30-\x3f]*[\x20-\x2f]*[\x40-\x7e]|\][\s\S]*?(?:\x07|\x1b\\)|[PX^_][\s\S]*?\x1b\\",
        r"|[\x20-\x2f]+[\x30-\x7e]|[\x30-\x7e])",
        r"|\x{9b}[\x30-\x3f]*[\x20-\x2f]*[\x40-\x7e]|\x{9d}[\s\S]*?(?:\x07|\x{9c})|[\x{80}-\x{9f}]",
    ))
    .expect("the escape pattern is valid")
});

/// What a signal that ended a command usually means. One to a line, as a table reads.
#[rustfmt::skip]
const SIGNALS: &[(i32, &str)] = &[
    (3, "SIGQUIT (quit from keyboard)"),
    (4, "SIGILL (illegal instruction — corrupt binary or wrong architecture)"),
    (6, "SIGABRT (abort — assertion failure, fatal runtime error, or glibc abort)"),
    (7, "SIGBUS (bus error — misaligned or unmapped memory access)"),
    (8, "SIGFPE (fatal arithmetic error, e.g. integer division by zero)"),
    (9, "SIGKILL — often the kernel OOM killer on memory exhaustion, or an explicit kill -9"),
    (11, "SIGSEGV (segmentation fault — the program crashed)"),
    (13, "SIGPIPE (wrote to a closed pipe — e.g. output piped to a reader that exited)"),
    (15, "SIGTERM (terminated — kill/timeout or shutdown requested it to stop)"),
    (24, "SIGXCPU (CPU time limit exceeded)"),
    (25, "SIGXFSZ (file size limit exceeded)"),
];

/// What a non-zero exit of these commands usually means, by the command's name.
#[rustfmt::skip]
const COMMANDS: &[(&str, i32, &str)] = &[
    ("ack", 1, "No matches found (not an error)"),
    ("ag", 1, "No matches found (not an error)"),
    ("colordiff", 1, "Files differ (expected, not an error)"),
    ("curl", 6, "Could not resolve host"),
    ("curl", 7, "Failed to connect to host"),
    ("curl", 22, "HTTP response code indicated error (e.g. 404, 500)"),
    ("curl", 28, "Operation timed out"),
    ("diff", 1, "Files differ (expected, not an error)"),
    ("egrep", 1, "No matches found (not an error)"),
    ("fgrep", 1, "No matches found (not an error)"),
    ("find", 1, "Some directories were inaccessible (partial results may still be valid)"),
    ("git", 1, "Non-zero exit (often normal — e.g. 'git diff' returns 1 when files differ)"),
    ("grep", 1, "No matches found (not an error)"),
    ("rg", 1, "No matches found (not an error)"),
    ("test", 1, "Condition evaluated to false (expected, not an error)"),
    ("[", 1, "Condition evaluated to false (expected, not an error)"),
];

/// The separators of a command line's segments; quotes are not respected, as in the Python reference.
static SEGMENTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\s*(?:\|\||&&|[|;])\s*").expect("the separator pattern is valid")
});

/// The output of one command as it arrives, masked for the exact values of its secrets before it is cut, so a cut
/// never leaves half a value.
#[derive(Default)]
pub struct Collector {
    mask: Exact,
    cut: Cut,
}

impl Collector {
    /// A collector that masks each of these values.
    pub fn masking<'a>(values: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            mask: Exact::new(values),
            cut: Cut::default(),
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        let masked = self.mask.push(bytes);
        self.cut.push(&masked);
    }

    /// What the model reads of the output so far, with the bytes the mask holds back shown as if the output ended
    /// there.
    pub fn text(&self) -> String {
        if self.mask.held().is_empty() {
            return self.cut.text();
        }
        let mut cut = self.cut.clone();
        cut.push(&self.mask.end());
        cut.text()
    }
}

/// The masked output: its first HEAD bytes, its last TAIL bytes, and how many there were.
#[derive(Clone, Default)]
struct Cut {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: usize,
}

impl Cut {
    fn push(&mut self, mut bytes: &[u8]) {
        self.total += bytes.len();
        let room = HEAD - self.head.len();
        let (head, rest) = bytes.split_at(room.min(bytes.len()));
        self.head.extend_from_slice(head);
        bytes = rest;
        if bytes.len() >= TAIL {
            self.tail.clear();
            bytes = &bytes[bytes.len() - TAIL..];
        }
        let over = (self.tail.len() + bytes.len()).saturating_sub(TAIL);
        self.tail.drain(..over);
        self.tail.extend(bytes);
    }

    /// What the model reads: the head and the tail with a notice between them when bytes were left out, without
    /// terminal escapes, redacted, and without trailing white space.
    fn text(&self) -> String {
        let (front, back) = self.tail.as_slices();
        let mut bytes = self.head.clone();
        let omitted = self.total - self.head.len() - self.tail.len();
        if omitted > 0 {
            bytes.extend_from_slice(
                format!(
                    "\n\n... [OUTPUT TRUNCATED - {omitted} bytes omitted out of {} total] ...\n\n",
                    self.total
                )
                .as_bytes(),
            );
        }
        bytes.extend_from_slice(front);
        bytes.extend_from_slice(back);
        let text = String::from_utf8_lossy(&bytes);
        let text = ANSI.replace_all(&text, "");
        redact::file_content(&text, false).trim_end().to_owned()
    }
}

/// What the exit code usually means: a signal's note when a signal ended the command, else the note of the last
/// segment's command for this code.
pub fn exit_note(command: &str, code: i32) -> Option<String> {
    if code == 0 {
        return None;
    }
    if let Some((signal, note)) = SIGNALS.iter().find(|(signal, _)| code - 128 == *signal) {
        return Some(format!(
            "Exit code {code} usually means the command was terminated by signal {signal}: {note}"
        ));
    }
    let last = SEGMENTS.split(command).last().unwrap_or_default().trim();
    let name = last
        .split_whitespace()
        .find(|word| !word.contains('=') || word.starts_with('-'))
        .map(|word| word.rsplit('/').next().unwrap_or(word))
        .unwrap_or_default();
    COMMANDS
        .iter()
        .find(|(command, exit, _)| *command == name && *exit == code)
        .map(|(.., note)| (*note).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALUE: &str = "qjxqjxqjx";

    /// A collector that was pushed this output seven bytes at a time.
    fn collected(output: &str) -> Collector {
        let mut collector = Collector::masking([VALUE]);
        for piece in output.as_bytes().chunks(7) {
            collector.push(piece);
        }
        collector
    }

    fn dots(count: usize) -> String {
        ".".repeat(count)
    }

    #[test]
    fn a_value_across_the_head_boundary_or_the_tail_start_leaves_no_part_of_itself() {
        // Masked, the value is the sentinel's 19 bytes; the first output puts it across byte 20,000, the second
        // across the first byte of the last 30,000.
        for output in [
            format!("{}{VALUE}{}", dots(19_995), dots(60_000)),
            format!("{}{VALUE}{}", dots(30_000), dots(29_990)),
        ] {
            let text = collected(&output).text();
            assert!(text.contains("OUTPUT TRUNCATED"));
            assert!(!text.contains(['q', 'j', 'x']));
        }
    }

    #[test]
    fn the_bytes_held_back_end_the_text_and_count_in_the_notice() {
        let mut collector = collected(&format!("{}qjx", dots(60_000)));

        let text = collector.text();
        assert!(text.ends_with("...qjx"), "{text}");
        assert!(
            text.contains("10003 bytes omitted out of 60003 total"),
            "{text}"
        );
        collector.push(b"qjxqjx");
        let text = collector.text();
        assert!(text.ends_with(&format!("...{}", redact::SECRET)), "{text}");
        assert!(
            text.contains("10019 bytes omitted out of 60019 total"),
            "{text}"
        );
    }
}
