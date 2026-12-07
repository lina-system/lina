//! read_file: a page of a file the policy granted. Every line a private key block touches is masked
//! while the whole file is scanned, and the page is redacted before it enters the result. The file's whole text, redacted
//! the same way, is left beside the page as the original the call read (crate::sources).

mod macos;

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::large_files::POINTER_LIMIT;
use crate::policy;
use crate::policy::read::{Grant, Identity};
use crate::redact::{self, KeyBlocks, KeyLine};
use crate::sources::{Held, Kind, Original};
#[cfg(target_os = "macos")]
use macos::open_granted;

const MAX_CHARS: usize = 100_000;
const MAX_LINES: u64 = 2000;
const MAX_LINE_LENGTH: usize = 2000;

/// The regions read so far, so an unchanged re-read points back instead of repeating the content.
/// Reads of one reply run together, so the lock is taken only between awaits.
#[derive(Default)]
pub struct ReadState {
    seen: Mutex<Seen>,
}

/// Each region, path with offset and limit, with the file it was and how often it was read again unchanged.
type Seen = HashMap<(PathBuf, u64, u64), (Identity, u64)>;

pub fn register(tools: &mut Tools, needs: &Needs) {
    let mut entry = entry(needs.workdir.clone(), needs.services.home.clone());
    entry
        .description
        .push_str(&super::desk_inbox(needs.services));
    tools.register("read_file", entry);
}

/// read_file in the table: it reads beside other calls, and pages itself, so it has no result budget.
fn entry(workdir: Option<PathBuf>, home: PathBuf) -> Entry {
    let reads = Arc::new(ReadState::default());
    let scope = workdir.clone();
    Entry {
        description: "Read a text file with line numbers and pagination. Output format: 'LINE_NUM|CONTENT'. Use offset and limit for large files. Reads exceeding ~100K characters are truncated on a line boundary and return a next_offset; continue with offset to read the rest. UTF-16 text is shown as UTF-8, and a Jupyter notebook (.ipynb) is shown as its cells and text outputs. PDF and office documents are not extracted, and images and other binary files cannot be read.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Path to the file to read (absolute, relative, or ~/path)"},
                "offset": {"type": "integer", "description": "Line number to start reading from (1-indexed, default: 1)", "default": 1, "minimum": 1},
                "limit": {"type": "integer", "description": "Maximum number of lines to read (default: 2000, max: 2000). Reads are additionally capped at a ~100K-character budget with a next_offset continuation.", "default": 2000, "maximum": 2000}
            },
            "required": ["path"]
        }),
        step: Step::ReadingAFile,
        preview: Box::new(|args| {
            args["path"]
                .as_str()
                .map(|path| redact::file_content(path, false))
                .unwrap_or_default()
        }),
        sharing: Box::new(move |args| Sharing {
            paths: args["path"]
                .as_str()
                .and_then(|raw| policy::read::resolve(raw, scope.as_deref()))
                .map(|path| fs::canonicalize(&path).unwrap_or(path))
                .into_iter()
                .collect(),
            writes: false,
        }),
        budget: None,
        ask: Box::new(|_| None),
        body: Box::new(move |args, _, _, _| {
            let (reads, workdir, home) = (reads.clone(), workdir.clone(), home.clone());
            Box::pin(async move { reads.read(&args, workdir.as_deref(), &home).await })
        }),
    }
}

fn changed() -> Value {
    json!({"error":"File changed during authorization. Retry the read."})
}

fn positive(value: &Value, default: u64) -> u64 {
    let n = value
        .as_u64()
        .or_else(|| value.as_i64().map(|_| 1))
        .or_else(|| {
            value
                .as_str()?
                .trim()
                .parse::<i128>()
                .ok()
                .map(|n| u64::try_from(n.max(1)).unwrap_or(u64::MAX))
        })
        .or_else(|| {
            value
                .as_f64()
                .and_then(|n| n.trunc().to_string().parse::<i128>().ok())
                .map(|n| u64::try_from(n.max(1)).unwrap_or(u64::MAX))
        });
    n.unwrap_or(default).max(1)
}

impl ReadState {
    pub async fn read(&self, args: &Value, workdir: Option<&Path>, home: &Path) -> Value {
        let Some(raw) = args["path"].as_str() else {
            return json!({"error":"read_file requires a path string."});
        };
        let grant = match policy::read::authorize(raw, workdir, home) {
            Ok(grant) => grant,
            Err(refusal) => return refusal,
        };
        let offset = positive(&args["offset"], 1);
        let limit = positive(&args["limit"], MAX_LINES).min(MAX_LINES);
        let key = (grant.resolved.clone(), offset, limit);
        if let Some((id, hits)) = self.seen().get_mut(&key)
            && *id == grant.identity
        {
            *hits = hits.saturating_add(1);
            return if *hits == 1 {
                json!({"status":"unchanged","message":"File unchanged since last read. The content from the earlier read_file result in this conversation is still current — refer to that instead of re-reading.",
                    "path":grant.display,"dedup":true,"content_returned":false})
            } else {
                let count = hits.saturating_add(1);
                json!({"error":format!("BLOCKED: You have called read_file on this exact region {count} times and the file has NOT changed. STOP calling read_file for this path — the content from your earlier read_file result in this conversation is still current. Proceed with your task using the information you already have."),
                    "path":grant.display,"already_read":count,"guardrail_refusal":true})
            };
        }
        let identity = grant.identity.clone();
        let secret = policy::read::is_secret_file(&grant.resolved);
        // The path the file was found at, not the one the model wrote, which may be relative to a folder no later
        // reader knows.
        let origin = redact::file_content(&grant.resolved.to_string_lossy(), false);
        let read = tokio::task::spawn_blocking(move || -> Result<(Value, Held), Value> {
            let (mut result, held) = read_page(&grant, offset, limit)?;
            let content =
                redact::file_content(result["content"].as_str().unwrap_or_default(), secret);
            result["content"] = json!(content);
            // The whole text is masked as the page is, so a file of secrets never reaches the store as it is.
            let held = match held {
                Held::Whole(text) => {
                    Held::text(redact::file_content(&redact::key_blocks(&text), secret))
                }
                reference @ Held::Reference { .. } => reference,
            };
            Ok((result, held))
        })
        .await;
        let Ok(page) = read else {
            return json!({"error":"Failed to read authorized file."});
        };
        let (mut result, held) = match page {
            Ok(page) => page,
            Err(refusal) => return refusal,
        };
        // An empty file has no passage to cite.
        if !matches!(&held, Held::Whole(text) if text.is_empty()) {
            Original {
                kind: Kind::File,
                origin,
                held,
            }
            .leave(&mut result);
        }
        add_hints(&mut result, limit);
        let mut seen = self.seen();
        if seen.len() >= 1024 {
            seen.clear();
        }
        if result["extracted_document"] != true {
            seen.insert(key, (identity, 0));
        }
        result
    }

    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(target_os = "linux")]
fn open_granted(grant: &Grant) -> Result<File, Value> {
    use rustix::fs::{Mode, OFlags, open};
    use std::os::fd::AsRawFd;

    // O_PATH cannot trigger a driver open or wait on a FIFO. Reopen only
    // through the pinned descriptor, never the caller's pathname.
    let pin = File::from(
        open(
            &grant.resolved,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| changed())?,
    );
    let st = pin.metadata().map_err(|_| changed())?;
    if !st.is_file() || Identity::of(&st) != grant.identity {
        return Err(changed());
    }
    let fd_path = format!("/proc/self/fd/{}", pin.as_raw_fd());
    if std::fs::read_link(&fd_path).ok().as_deref() != Some(grant.resolved.as_path()) {
        return Err(changed());
    }
    File::open(fd_path).map_err(|_| json!({"error":"Failed to open authorized file."}))
}

fn blank(size: u64) -> Value {
    json!({"content":"","total_lines":0,"file_size":size,"truncated":false})
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn extension_refusal(ext: &str, raw: &str) -> Option<Value> {
    let docs = "doc docm docx xls xlsx xlsm xlsb ppt pps pot pptx pptm ppsx ppsm odt ods odp rtf epub pdf db sqlite sqlite3";
    if docs.split_whitespace().any(|s| s == ext) {
        return Some(
            json!({"error":format!("Cannot read '{raw}' (.{ext}): document extraction is unavailable in the core.")}),
        );
    }
    let binary = "png jpg jpeg gif bmp ico webp tiff tif mp4 mov avi mkv webm wmv flv m4v mpeg mpg mp3 wav ogg flac aac m4a wma aiff opus zip tar gz bz2 7z rar xz z tgz iso exe dll so dylib bin o a obj lib app msi deb rpm ttf otf woff woff2 eot pyc pyo class jar war ear node wasm rlib mdb idx psd ai eps sketch fig xd blend 3ds max swf fla lockb dat data";
    let sidecar = ext.split_once('-').is_some_and(|(db, suffix)| {
        matches!(db, "db" | "sqlite" | "sqlite3") && matches!(suffix, "shm" | "wal" | "journal")
    });
    (sidecar || binary.split_whitespace().any(|s| s == ext))
        .then(|| json!({"error":format!("Cannot read binary file '{raw}' (.{ext}).")}))
}

/// The file as it is read, counted, and hashed when it is above the large-file limit: such a file is kept as the digest
/// of its bytes, so it is never held to be hashed.
struct Digested<R> {
    inner: R,
    digest: Option<Sha256>,
    bytes: u64,
}

impl<R: Read> Read for Digested<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        if let Some(digest) = &mut self.digest {
            digest.update(&buf[..read]);
        }
        self.bytes += read as u64;
        Ok(read)
    }
}

impl<R> Digested<R> {
    /// How a file above the limit is kept, once all of it was read; None for one below it.
    fn reference(self) -> Option<Held> {
        self.digest.map(|digest| Held::Reference {
            sha256: format!("{:x}", digest.finalize()),
            bytes: self.bytes,
        })
    }
}

/// The page, and what is kept of the file beside it: its whole text as the page decodes it, unredacted, or the digest
/// of its bytes when it is above the large-file limit. A UTF-16 file and a notebook are kept as the text their pages
/// are cut from, since that is what a reader of the page can cite.
fn read_page(grant: &Grant, offset: u64, limit: u64) -> Result<(Value, Held), Value> {
    let ext = extension(&grant.resolved);
    if let Some(reason) = extension_refusal(&ext, &grant.display) {
        return Err(reason);
    }
    let size = grant.identity.size;
    let file = open_granted(grant)?;
    let io_error = |_: io::Error| json!({"error":"Failed to read authorized file."});
    let mut reader = BufReader::new(Digested {
        inner: file.take(size),
        digest: (size > POINTER_LIMIT).then(Sha256::new),
        bytes: 0,
    });
    let buf = reader.fill_buf().map_err(io_error)?;
    let sample = &buf[..buf.len().min(1000)];
    if sample.contains(&0)
        || std::str::from_utf8(sample)
            .is_err_and(|e| e.valid_up_to() < sample.len().saturating_sub(3))
    {
        if size <= 10 * 1024 * 1024
            && let Some(little) = utf16_order(sample)
        {
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).map_err(io_error)?;
            let (page, text) =
                utf16_page(&bytes, little, grant, offset, limit).map_err(io_error)?;
            let held = reader.into_inner().reference().unwrap_or(Held::Whole(text));
            return Ok((page, held));
        }
        let mut result = blank(size);
        result["is_binary"] = json!(true);
        result["is_image"] = json!(false);
        result["error"] = json!(binary_description(sample, size));
        result["not_found"] = json!(false);
        return Err(result);
    }
    if ext == "ipynb" {
        // Never render raw notebook JSON (rich output can include giant image payloads).
        if size > 50 * 1024 * 1024 {
            return Err(json!({"error":"Notebook exceeds the 50 MiB document extraction limit."}));
        }
        let notebook: Value = serde_json::from_reader(&mut reader)
            .map_err(|_| json!({"error":"Cannot extract notebook: invalid notebook JSON."}))?;
        let text = notebook_text(&notebook)?;
        let page = stream_page(text.as_bytes(), grant, offset, limit, Format::Notebook)
            .map_err(io_error)?;
        let held = reader.into_inner().reference().unwrap_or(Held::Whole(text));
        return Ok((page, held));
    }
    if size > POINTER_LIMIT {
        let page =
            stream_page(&mut reader, grant, offset, limit, Format::Text).map_err(io_error)?;
        let held = reader.into_inner().reference();
        return Ok((
            page,
            held.expect("a file above the limit is hashed as it is read"),
        ));
    }
    // Read whole, the page is cut from the same bytes the text is.
    let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or_default());
    reader.read_to_end(&mut bytes).map_err(io_error)?;
    let page = stream_page(&bytes[..], grant, offset, limit, Format::Text).map_err(io_error)?;
    let mut text = String::from_utf8(bytes)
        .unwrap_or_else(|invalid| String::from_utf8_lossy(invalid.as_bytes()).into_owned());
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    Ok((page, Held::Whole(text)))
}

fn utf16_order(sample: &[u8]) -> Option<bool> {
    if sample.starts_with(&[0xff, 0xfe]) {
        return Some(true);
    }
    if sample.starts_with(&[0xfe, 0xff]) {
        return Some(false);
    }
    let mut zeros = [0; 2];
    for (i, byte) in sample.iter().take(512).enumerate() {
        zeros[i % 2] += usize::from(*byte == 0);
    }
    match zeros {
        [0, odd] if odd >= 2 => Some(true),
        [even, 0] if even >= 2 => Some(false),
        _ => None,
    }
}

fn utf16_page(
    bytes: &[u8],
    little: bool,
    grant: &Grant,
    offset: u64,
    limit: u64,
) -> io::Result<(Value, String)> {
    let (pairs, remainder) = bytes.as_chunks::<2>();
    let units = pairs.iter().map(|p| {
        if little {
            u16::from_le_bytes(*p)
        } else {
            u16::from_be_bytes(*p)
        }
    });
    let mut text: String = char::decode_utf16(units)
        .map(|ch| ch.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    if !remainder.is_empty() {
        text.push(char::REPLACEMENT_CHARACTER);
    }
    let text = text
        .strip_prefix('\u{feff}')
        .unwrap_or(&text)
        .replace("\r\n", "\n");
    let label = if little { "UTF-16-LE" } else { "UTF-16-BE" };
    let page = stream_page(text.as_bytes(), grant, offset, limit, Format::Utf16(label))?;
    Ok((page, text))
}

fn binary_description(sample: &[u8], size: u64) -> String {
    let kinds: &[(&[u8], &str)] = &[
        (b"\x89PNG\r\n\x1a\n", "PNG image data"),
        (b"\xff\xd8\xff", "JPEG image data"),
        (b"GIF87a", "GIF image data"),
        (b"GIF89a", "GIF image data"),
        (b"%PDF-", "PDF document"),
        (b"PK\x03\x04", "ZIP archive (also docx/xlsx/jar/apk)"),
        (b"\x7fELF", "ELF executable"),
        (b"SQLite format 3\0", "SQLite database"),
        (b"\x1f\x8b", "gzip compressed data"),
    ];
    let kind = kinds
        .iter()
        .find(|(magic, _)| sample.starts_with(magic))
        .map_or("unknown binary", |(_, s)| *s);
    let amount = if size >= 1 << 20 {
        format!("{:.1} MB", size as f64 / 1048576.0)
    } else if size >= 1024 {
        format!("{:.1} KB", size as f64 / 1024.0)
    } else {
        format!("{size} bytes")
    };
    format!("Binary file ({kind}, {amount}) — cannot display as text.")
}

fn notebook_text(notebook: &Value) -> Result<String, Value> {
    let cells = notebook["cells"]
        .as_array()
        .ok_or_else(|| json!({"error":"Unsupported notebook structure."}))?;
    let mut counts = [0; 2];
    let mut text = String::new();
    for cell in cells {
        let label = match cell["cell_type"].as_str() {
            Some("markdown") => {
                counts[0] += 1;
                format!("Markdown cell {}", counts[0])
            }
            Some("code") => {
                counts[1] += 1;
                format!("Code cell {}", counts[1])
            }
            Some("raw") => "Raw cell".into(),
            _ => continue,
        };
        text.push_str(&format!("# ── {label} ──\n"));
        let source = |v: &Value| match v.as_array() {
            Some(parts) => parts.iter().filter_map(Value::as_str).collect::<String>(),
            None => v.as_str().unwrap_or_default().to_owned(),
        };
        text.push_str(source(&cell["source"]).trim_end_matches('\n'));
        text.push_str("\n\n");
        if let Some(outputs) = cell["outputs"].as_array().filter(|items| !items.is_empty()) {
            let mut rendered = Vec::new();
            for output in outputs {
                let value = match output["output_type"].as_str() {
                    Some("stream") => source(&output["text"]),
                    Some("execute_result" | "display_data")
                        if output["data"]["text/plain"].is_string()
                            || output["data"]["text/plain"].is_array() =>
                    {
                        source(&output["data"]["text/plain"])
                    }
                    _ => {
                        return Err(
                            json!({"error":"This notebook output format requires the document extractor."}),
                        );
                    }
                };
                if !value.trim().is_empty() {
                    rendered.push(value);
                }
            }
            if !rendered.is_empty() {
                text.push_str(&format!(
                    "# ── Output (cell {}) ──\n{}\n\n",
                    counts[1],
                    rendered.join("\n").trim_end_matches('\n')
                ));
            }
        }
    }
    if text.is_empty() {
        return Err(json!({"error":"Notebook contains no readable cells."}));
    }
    text.truncate(text.trim_end_matches('\n').len());
    text.push('\n');
    Ok(text)
}

/// The selected lines, consecutive from the offset.
struct Page {
    lines: Vec<String>,
    chars: usize,
    shortened: bool,
    full: bool,
    /// The indexes of the page's lines inside a private key block that has not closed yet.
    waiting: Vec<usize>,
}

impl Page {
    /// Line `number` of the file has ended: it is added when the page selects it, and once its
    /// private key block closes, every line of the block the page holds is masked. A block's
    /// BEGIN or END is often outside the page, so this runs for every line of the file.
    fn end(&mut self, selected: Option<&[u8]>, number: u64, key: KeyLine) {
        let added = selected
            .is_some_and(|bytes| self.line(bytes, number))
            .then(|| self.lines.len() - 1);
        match key {
            KeyLine::Clear => {}
            KeyLine::Inside => self.waiting.extend(added),
            KeyLine::Closes => {
                for index in self.waiting.drain(..).chain(added) {
                    let line = &mut self.lines[index];
                    line.truncate(line.find('|').unwrap() + 1);
                    line.push_str(redact::KEY_MASK);
                }
            }
        }
    }

    /// Adds line `number` within the character budget, and says whether it did.
    fn line(&mut self, bytes: &[u8], number: u64) -> bool {
        let decoded = String::from_utf8_lossy(bytes);
        let line = if number == 1 {
            decoded.strip_prefix('\u{feff}').unwrap_or(&decoded)
        } else {
            &decoded
        };
        let mut chars = line.chars();
        let mut formatted = format!("{number}|");
        formatted.extend(chars.by_ref().take(MAX_LINE_LENGTH));
        if chars.next().is_some() {
            self.shortened = true;
            formatted.push_str("... [truncated]");
        }
        if self.full {
            return false;
        }
        let separator = usize::from(!self.lines.is_empty());
        let width = formatted.chars().count();
        if width.saturating_add(separator) > MAX_CHARS - self.chars {
            self.full = true;
            if self.lines.is_empty() {
                self.lines.push(formatted.chars().take(MAX_CHARS).collect());
                return true;
            }
            return false;
        }
        self.lines.push(formatted);
        self.chars += separator + width;
        true
    }
}

enum Format {
    Text,
    Utf16(&'static str),
    Notebook,
}

fn stream_page(
    mut input: impl BufRead,
    grant: &Grant,
    offset: u64,
    limit: u64,
    format: Format,
) -> io::Result<Value> {
    let end = offset.saturating_add(limit - 1);
    let cap = MAX_LINE_LENGTH.saturating_mul(4).saturating_add(1);
    let mut page = Page {
        lines: Vec::new(),
        chars: 0,
        shortened: false,
        full: false,
        waiting: Vec::new(),
    };
    let mut keys = KeyBlocks::default();
    let mut line = Vec::new();
    let mut total = 0u64;
    let mut partial = false;
    loop {
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        for segment in chunk.split_inclusive(|b| *b == b'\n') {
            let body = segment.strip_suffix(b"\n");
            let bytes = body.unwrap_or(segment);
            keys.read(bytes);
            let number = total + 1;
            let selected = (offset..=end).contains(&number);
            if selected {
                line.extend_from_slice(&bytes[..bytes.len().min(cap - line.len())]);
            }
            partial = body.is_none();
            if !partial {
                page.end(selected.then_some(&line), number, keys.end_line());
                line.clear();
                total = number;
            }
        }
        let n = chunk.len();
        input.consume(n);
    }
    if partial {
        total += 1;
        let selected = (offset..=end).contains(&total);
        page.end(selected.then_some(&line), total, keys.end_line());
    }
    if matches!(format, Format::Utf16(_)) {
        total += u64::from(!partial);
        if page.lines.is_empty() {
            page.line(b"", offset);
        }
    }
    let mut result = blank(grant.identity.size);
    result["content"] = json!(page.lines.join("\n"));
    result["total_lines"] = json!(total);
    if matches!(format, Format::Notebook) {
        result["extracted_document"] = json!(true);
    } else if page.shortened {
        result["truncated_lines"] = json!(true);
    }
    let mut hint = match format {
        Format::Utf16(label) => format!(
            "Transcoded from {label} to UTF-8 for display. Text edits via patch/write_file would re-encode as UTF-8."
        ),
        Format::Text if total == 0 => "File is empty (0 bytes).".into(),
        Format::Text if offset > total => format!(
            "Note: offset {offset} is beyond the end of the file ({total} lines total). Retry with offset <= {total}."
        ),
        _ => String::new(),
    };
    if total > end {
        result["truncated"] = json!(true);
        if !hint.is_empty() {
            hint.push(' ');
        }
        hint.push_str(&format!(
            "Use offset={} to continue reading (showing {offset}-{end} of {total} lines)",
            end + 1
        ));
    }
    if !hint.is_empty() {
        result["hint"] = json!(hint);
    }
    if !matches!(format, Format::Notebook) {
        for field in ["is_binary", "is_image", "not_found"] {
            result[field] = json!(false);
        }
    }
    if page.full {
        let kept = page.lines.len() as u64;
        let next = offset.saturating_add(kept);
        result["truncated"] = json!(true);
        result["truncated_by"] = json!("bytes");
        result["next_offset"] = json!(next);
        let mut hint = format!(
            "Output truncated at the {}-char read budget after {} line(s) (showing lines {offset}-{} of {total}). Use offset={next} to continue.",
            grouped(MAX_CHARS),
            kept,
            next.saturating_sub(1)
        );
        if page
            .lines
            .first()
            .is_some_and(|s| s.chars().count() >= MAX_CHARS)
        {
            result["truncated_lines"] = json!(true);
            hint.push_str(" Note: the first line alone exceeded the budget and was clamped mid-line; its remainder is not retrievable via offset.");
        }
        result["hint"] = json!(hint);
    }
    Ok(result)
}

fn grouped(n: impl ToString) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, ch) in digits.char_indices() {
        if i != 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn add_hints(result: &mut Value, limit: u64) {
    let mut opens = 0;
    let mut closes = 0;
    for line in result["content"].as_str().unwrap_or_default().lines() {
        if let Some((_, body)) = line.split_once('|') {
            opens += usize::from(body.starts_with("<<<<<<< "));
            closes += usize::from(body.starts_with(">>>>>>> "));
        }
    }
    let n = opens.min(closes);
    if n > 0 {
        result["conflict_blocks"] = json!(n);
        result["_hint"] = json!(format!(
            "{n} unresolved git merge-conflict block(s) (<<<<<<< / ======= / >>>>>>>) in this range. Resolve them (keep one side or combine, delete the markers) before editing around them."
        ));
    } else if result["truncated"] == true
        && limit > 200
        && let Some(size) = result["file_size"].as_u64().filter(|s| *s > 512000)
    {
        result["_hint"] = json!(format!(
            "This file is large ({} bytes). Consider reading only the section you need with offset and limit to keep context usage efficient.",
            grouped(size)
        ));
    }
}
