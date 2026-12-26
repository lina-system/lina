// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Bounded summary-tree expansion following `memory.summary_inputs` without model calls.
//! Every returned block carries its path (`sum:a > sum:b > msg:c`), and any incomplete outcome
//! uses the single generic marker `"partly omitted"` with no reason so callers cannot infer
//! whether a budget cut, depth cut, visit cap, forgotten input, or unreadable input applied.
//! For the same reason `next` names only summaries and messages the caller could already read, and
//! an input that cannot be read neither counts as a visit nor leaves a trace in it.

use std::collections::HashSet;

use serde::Serialize;
use serde_json::{Value, json};

use crate::memory::summaries::{self, SummaryInput, SummaryNode};
use crate::permissions::redact;
use crate::quoted::{self, Quoted};
use crate::store::{self, AgentId, Store, StoreError, Transaction};
use crate::talk::records::{self, SummaryOriginal};

pub const COMPLETE: &str = "complete";
pub const PARTLY_OMITTED: &str = "partly omitted";
pub const CHARS_PER_TOKEN: usize = 3;
pub const DEFAULT_MAX_DEPTH: usize = 8;
pub const MAX_DEPTH: usize = 16;
pub const DEFAULT_BUDGET_TOKENS: usize = 4_000;
pub const MAX_BUDGET_TOKENS: usize = 8_000;
pub const DEFAULT_MAX_VISITS: usize = 64;
pub const MAX_VISITS: usize = 256;
/// Matches `open`'s 24 KiB cap so serialized JSON stays below the runtime spill threshold and 32 KiB `RESULT_MAX`.
pub const EXPAND_MAX_BYTES: usize = 24 * 1024;

/// The same words whether the summary is missing, withdrawn, another person's, or has no readable input.
pub const NO_SOURCE: &str =
    "No readable source is left here. Search again for a current reference.";
const READ_ON: &str =
    "This read is partial. Call expand again with the same ref and this next to read on from here.";
const READ_BELOW: &str =
    "A block of kind sum is at the depth limit. Call expand with its ref to read below it.";
const NO_DEPTH: &str = "Depth 0 reads nothing. Call expand with a depth of 1 or more.";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Cursor {
    /// Original traversal depth bound so continuing with only `ref` and `next` keeps the same frontier.
    d: usize,
    /// The open summaries, from the root down.
    s: Vec<i64>,
    /// The last readable input reached in the innermost open summary.
    after: Option<SummaryInput>,
    /// Characters of `after` already returned when it was cut, or 0 when it is finished.
    o: usize,
}

struct Frame {
    id: i64,
    inputs: Vec<SummaryInput>,
    pos: usize,
    after: Option<SummaryInput>,
}

enum Source {
    Summary(SummaryNode),
    Message(SummaryOriginal),
}

#[derive(Debug)]
struct Request {
    root_id: i64,
    max_depth: usize,
    budget_chars: usize,
    max_visits: usize,
    cursor: Option<Cursor>,
}

struct BlockSpec<'a> {
    reference: String,
    kind: &'static str,
    path: String,
    role: Option<&'a str>,
    date: &'a str,
    grade: &'a str,
    origin: &'a str,
    depth: Option<i32>,
    full_text: String,
    parts: Vec<String>,
}

struct EmitCtx {
    root_ref: String,
    budget_chars: usize,
    max_bytes: usize,
    used_chars: usize,
    blocks: Vec<Value>,
}

enum EmitOutcome {
    Emitted,
    BudgetCut,
    Sliced { next_offset: usize },
}

fn err(msg: impl Serialize) -> Value {
    json!({"error": msg})
}

fn encode_cursor(cursor: &Cursor) -> String {
    let after = cursor
        .after
        .as_ref()
        .map(|i| format!("{}.{}", i.source_kind, i.source_id))
        .unwrap_or_default();
    let open: Vec<String> = cursor.s.iter().map(i64::to_string).collect();
    format!("v2:d{}:o{}:a{after}:{}", cursor.d, cursor.o, open.join(","))
}

fn decode_cursor(raw: &str, expected_root: i64) -> Result<Cursor, Value> {
    let bad = || err("next is not a valid expand continuation.");
    let fields: Vec<&str> = raw.split(':').collect();
    let ["v2", d, o, after, open] = fields[..] else {
        return Err(bad());
    };
    let number = |field: &str, mark: char| field.strip_prefix(mark)?.parse::<usize>().ok();
    let d = number(d, 'd').ok_or_else(bad)?;
    let o = number(o, 'o').ok_or_else(bad)?;
    let after = match after.strip_prefix('a').ok_or_else(bad)? {
        "" => None,
        named => {
            let (kind, id) = named.split_once('.').ok_or_else(bad)?;
            if !matches!(kind, "summary" | "message") {
                return Err(bad());
            }
            Some(SummaryInput {
                source_kind: kind.to_owned(),
                source_id: id.parse().map_err(|_| bad())?,
            })
        }
    };
    let s = open
        .split(',')
        .map(|id| id.parse::<i64>().map_err(|_| bad()))
        .collect::<Result<Vec<_>, _>>()?;
    if s[0] != expected_root {
        return Err(err("next does not match ref."));
    }
    let distinct: HashSet<i64> = s.iter().copied().collect();
    if d > MAX_DEPTH || s.len() > d || distinct.len() != s.len() || (o > 0 && after.is_none()) {
        return Err(bad());
    }
    Ok(Cursor { d, s, after, o })
}

fn parse_summary_ref(raw: &str) -> Result<i64, Value> {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("sum:") else {
        return Err(err(format!(
            "{trimmed:?} is not a summary reference; pass sum:<id>."
        )));
    };
    rest.parse::<i64>().map_err(|_| {
        err(format!(
            "{trimmed:?} is not a summary reference; pass sum:<id>."
        ))
    })
}

fn parse_bounded_arg(
    args: &Value,
    key: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, Value> {
    let Some(raw) = args.get(key) else {
        return Ok(default);
    };
    if raw.is_null() {
        return Ok(default);
    }
    let Some(n) = raw.as_i64() else {
        return Err(err(format!("{key} must be an integer, {min} or more.")));
    };
    let n = usize::try_from(n)
        .ok()
        .filter(|&v| v >= min)
        .ok_or_else(|| err(format!("{key} must be an integer, {min} or more.")))?;
    Ok(n.min(max))
}

fn parse_request(args: &Value) -> Result<Request, Value> {
    let root_id = parse_summary_ref(args["ref"].as_str().unwrap_or_default())?;
    let explicit_depth = match args.get("depth") {
        Some(raw) if !raw.is_null() => Some(parse_bounded_arg(args, "depth", 0, 0, MAX_DEPTH)?),
        _ => None,
    };
    let budget_tokens = parse_bounded_arg(
        args,
        "budget_tokens",
        DEFAULT_BUDGET_TOKENS,
        1,
        MAX_BUDGET_TOKENS,
    )?;
    let max_visits = parse_bounded_arg(args, "max_visits", DEFAULT_MAX_VISITS, 1, MAX_VISITS)?;
    let cursor = match args.get("next").and_then(Value::as_str).map(str::trim) {
        Some(raw) if !raw.is_empty() => Some(decode_cursor(raw, root_id)?),
        _ => None,
    };
    let max_depth = match (&cursor, explicit_depth) {
        (Some(c), Some(d)) if d != c.d => return Err(err("depth does not match next.")),
        (Some(c), _) => c.d,
        (None, Some(d)) => d,
        (None, None) => DEFAULT_MAX_DEPTH,
    };
    Ok(Request {
        root_id,
        max_depth,
        budget_chars: budget_tokens.saturating_mul(CHARS_PER_TOKEN),
        max_visits,
        cursor,
    })
}

fn format_path(stack: &[Frame], leaf: &str) -> String {
    let mut parts: Vec<String> = stack.iter().map(|f| format!("sum:{}", f.id)).collect();
    parts.push(leaf.to_owned());
    parts.join(" > ")
}

fn picture_refs(uid: &str, image_count: usize) -> Vec<String> {
    (0..image_count)
        .map(|pos| format!("msg:{uid}/pictures/{pos}"))
        .collect()
}

/// Replaces the `[image]` placeholders written by `model::parts::with_images` with part references,
/// and appends any picture ref that had no matching trailing placeholder so no image is dropped silently.
fn annotate_pictures(content: &str, parts: &[String]) -> String {
    if parts.is_empty() {
        return content.to_owned();
    }
    let suffix = "\n[image]".repeat(parts.len());
    if let Some(stem) = content.strip_suffix(suffix.as_str()) {
        let mut out = String::from(stem);
        for part in parts {
            out.push_str("\n[image: ");
            out.push_str(part);
            out.push(']');
        }
        return out;
    }
    if parts.len() == 1 && content == "[image]" {
        return format!("[image: {}]", parts[0]);
    }
    let mut out = String::from(content);
    for part in parts {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("[image: ");
        out.push_str(part);
        out.push(']');
    }
    out
}

fn byte_at_char(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(idx, _)| idx)
}

fn slice_chars(text: &str, start_char: usize, max_chars: usize) -> (&str, usize) {
    let start_byte = byte_at_char(text, start_char);
    let tail = &text[start_byte..];
    let end_rel = byte_at_char(tail, max_chars);
    let slice = &tail[..end_rel];
    let taken = slice.chars().count();
    (slice, start_char + taken)
}

fn build_block(spec: &BlockSpec<'_>, slice: &str, start_offset: usize) -> Value {
    let mut block = json!({
        "ref": spec.reference,
        "kind": spec.kind,
        "path": spec.path,
        "date": spec.date,
        "grade": spec.grade,
    });
    if let Some(role) = spec.role {
        block["role"] = json!(role);
    }
    if let Some(depth) = spec.depth {
        block["depth"] = json!(depth);
    }
    if start_offset == 0 && !spec.parts.is_empty() {
        block["parts"] = json!(spec.parts);
    }
    if start_offset > 0 {
        block["offset"] = json!(start_offset);
    }
    if quoted::external(spec.kind, spec.grade) {
        let q = [Quoted {
            source: &spec.reference,
            date: spec.date,
            origin: spec.origin,
            text: slice,
        }];
        block["external"] = json!(quoted::block(&q));
    } else {
        block["text"] = json!(slice);
    }
    block
}

fn build_response(root_ref: &str, blocks: &[Value], next: Option<&str>, omitted: bool) -> Value {
    let status = if omitted || next.is_some() {
        PARTLY_OMITTED
    } else {
        COMPLETE
    };
    let masked_blocks: Vec<Value> = blocks.iter().map(redact::stored_json).collect();
    let mut response = json!({
        "ref": root_ref,
        "blocks": masked_blocks,
        "status": status,
    });
    if let Some(cursor) = next {
        response["next"] = json!(cursor);
    }
    let mut notes = Vec::new();
    if next.is_some() {
        notes.push(READ_ON);
    } else if blocks.is_empty() {
        notes.push(NO_SOURCE);
    }
    if blocks.iter().any(|b| b["kind"] == "sum") {
        notes.push(READ_BELOW);
    }
    if !notes.is_empty() {
        response["note"] = json!(notes.join(" "));
    }
    response
}

fn json_len(value: &Value) -> usize {
    serde_json::to_string(value).map_or(usize::MAX, |s| s.len())
}

fn no_source(root_id: i64) -> Value {
    build_response(&format!("sum:{root_id}"), &[], None, true)
}

impl EmitCtx {
    /// Checks whether `candidate` fits while keeping room for `"status": "partly omitted"` and `reserve_next`.
    fn fits_bytes(&self, candidate: Value, reserve_next: &str) -> bool {
        let mut preview = self.blocks.clone();
        preview.push(candidate);
        let masked = build_response(&self.root_ref, &preview, Some(reserve_next), true);
        json_len(&masked) <= self.max_bytes
    }

    fn try_emit(
        &mut self,
        spec: &BlockSpec<'_>,
        start_offset: usize,
        reserve_next: &str,
    ) -> EmitOutcome {
        let total_chars = spec.full_text.chars().count();
        let remaining_text = &spec.full_text[byte_at_char(&spec.full_text, start_offset)..];
        let remaining_chars = total_chars.saturating_sub(start_offset);
        let room_chars = self.budget_chars.saturating_sub(self.used_chars);
        let whole_fits_budget = remaining_chars <= room_chars;

        if whole_fits_budget {
            let block = build_block(spec, remaining_text, start_offset);
            if self.fits_bytes(block.clone(), reserve_next) {
                self.blocks.push(block);
                self.used_chars = self.used_chars.saturating_add(remaining_chars);
                return EmitOutcome::Emitted;
            }
        }

        if !self.blocks.is_empty() {
            return EmitOutcome::BudgetCut;
        }

        // Single block exceeds the call budget or byte cap: emit the largest prefix that fits so pagination always progresses.
        let max_slice = remaining_chars.min(self.budget_chars.max(1));
        let mut lo = 0usize;
        let mut hi = max_slice;
        let mut best: Option<(Value, usize, usize)> = None;
        while lo <= hi {
            let mid = (lo + hi) / 2;
            let (slice, next_off) = slice_chars(&spec.full_text, start_offset, mid);
            let block = build_block(spec, slice, start_offset);
            if self.fits_bytes(block.clone(), reserve_next) {
                best = Some((block, mid, next_off));
                lo = mid + 1;
            } else if mid == 0 {
                break;
            } else {
                hi = mid - 1;
            }
        }
        let Some((block, taken, next_off)) = best else {
            return EmitOutcome::BudgetCut;
        };
        if taken == 0 && remaining_chars > 0 {
            return EmitOutcome::BudgetCut;
        }
        self.blocks.push(block);
        self.used_chars = self.used_chars.saturating_add(taken);
        if next_off < total_chars {
            EmitOutcome::Sliced {
                next_offset: next_off,
            }
        } else {
            EmitOutcome::Emitted
        }
    }
}

fn msg_spec<'a>(stack: &[Frame], orig: &'a SummaryOriginal) -> BlockSpec<'a> {
    let reference = format!("msg:{}", orig.uid);
    let parts = picture_refs(&orig.uid, orig.image_count);
    let full_text = annotate_pictures(&orig.content, &parts) + &orig.calls;
    BlockSpec {
        path: format_path(stack, &reference),
        reference,
        kind: "msg",
        role: orig.role.as_deref(),
        date: orig.date.as_str(),
        grade: orig.grade.as_str(),
        origin: orig.origin.as_str(),
        depth: None,
        full_text,
        parts,
    }
}

fn sum_spec<'a>(stack: &[Frame], node: &'a SummaryNode) -> BlockSpec<'a> {
    let reference = format!("sum:{}", node.id);
    BlockSpec {
        path: format_path(stack, &reference),
        reference,
        kind: "sum",
        role: None,
        date: node.date.as_str(),
        grade: node.grade.as_str(),
        origin: "",
        depth: Some(node.depth),
        full_text: node.text.clone(),
        parts: Vec::new(),
    }
}

/// Loads the inputs of `id`, placed after `after`, or on it when `cut` says it was only partly returned.
async fn open_frame(
    tx: &Transaction<'_>,
    id: i64,
    after: Option<SummaryInput>,
    cut: bool,
) -> Result<Frame, StoreError> {
    let inputs = summaries::inputs(tx, id).await?;
    let pos = after
        .as_ref()
        .and_then(|a| inputs.iter().position(|i| i == a))
        .map_or(0, |p| if cut { p } else { p + 1 });
    Ok(Frame {
        id,
        inputs,
        pos,
        after,
    })
}

/// Reads one input under the caller's RLS scope. A summary already open above is not read again.
async fn read_source(
    tx: &Transaction<'_>,
    stack: &[Frame],
    input: &SummaryInput,
) -> Result<Option<Source>, StoreError> {
    if input.source_kind == "message" {
        let original = records::summary_original_by_id(tx, input.source_id).await?;
        return Ok(original.map(Source::Message));
    }
    if stack.iter().any(|f| f.id == input.source_id) {
        return Ok(None);
    }
    let node = summaries::node(tx, input.source_id).await?;
    Ok(node.map(Source::Summary))
}

/// Runs `expand` inside a single agent-and-holder-scoped transaction with no model calls.
pub async fn run(
    store: &Store,
    agent: &AgentId,
    args: &Value,
    max_bytes: usize,
) -> Result<Value, Value> {
    let req = parse_request(args)?;
    store
        .scoped(agent, async |tx| run_tx(tx, &req, max_bytes).await)
        .await
        .map_err(|e| err(store::stored(e)))
}

async fn run_tx(
    tx: &Transaction<'_>,
    req: &Request,
    max_bytes: usize,
) -> Result<Value, StoreError> {
    if req.max_depth == 0 {
        let mut response = no_source(req.root_id);
        response["note"] = json!(NO_DEPTH);
        return Ok(response);
    }

    let start = req.cursor.clone().unwrap_or_else(|| Cursor {
        d: req.max_depth,
        s: vec![req.root_id],
        after: None,
        o: 0,
    });
    let mut char_offset = start.o;
    let mut stack: Vec<Frame> = Vec::new();
    for (idx, &id) in start.s.iter().enumerate() {
        // Re-verify every ancestor summary under RLS so withdrawn or foreign frames never resume.
        if summaries::node(tx, id).await?.is_none() {
            return Ok(no_source(req.root_id));
        }
        let frame = match start.s.get(idx + 1) {
            Some(&child) => {
                let below = SummaryInput {
                    source_kind: "summary".to_owned(),
                    source_id: child,
                };
                open_frame(tx, id, Some(below), false).await?
            }
            None => open_frame(tx, id, start.after.clone(), char_offset > 0).await?,
        };
        stack.push(frame);
    }

    let root_ref = format!("sum:{}", req.root_id);
    // The longest `next` this call can end with, wherever the walk goes after a block is placed.
    let reserve = encode_cursor(&Cursor {
        d: req.max_depth,
        s: vec![i64::MAX; req.max_depth],
        after: Some(SummaryInput {
            source_kind: "message".to_owned(),
            source_id: i64::MAX,
        }),
        o: usize::MAX,
    });
    let mut emit = EmitCtx {
        root_ref: root_ref.clone(),
        budget_chars: req.budget_chars,
        max_bytes,
        used_chars: 0,
        blocks: Vec::new(),
    };
    let mut visits = 0usize;

    while let Some(top) = stack.last() {
        let Some(input) = top.inputs.get(top.pos).cloned() else {
            stack.pop();
            continue;
        };
        let source = read_source(tx, &stack, &input).await?;
        let mut below = None;
        if let Some(source) = &source {
            if visits >= req.max_visits {
                break;
            }
            visits += 1;
            let spec = match source {
                Source::Summary(node) if stack.len() < req.max_depth => {
                    below = Some(open_frame(tx, node.id, None, false).await?);
                    None
                }
                Source::Summary(node) => Some(sum_spec(&stack, node)),
                Source::Message(original) => Some(msg_spec(&stack, original)),
            };
            if let Some(spec) = spec {
                match emit.try_emit(&spec, char_offset, &reserve) {
                    EmitOutcome::Emitted => {}
                    EmitOutcome::BudgetCut => break,
                    EmitOutcome::Sliced { next_offset } => {
                        char_offset = next_offset;
                        break;
                    }
                }
            }
        }
        char_offset = 0;
        if let Some(top) = stack.last_mut() {
            top.pos += 1;
            if source.is_some() {
                top.after = Some(input);
            }
        }
        stack.extend(below);
    }

    // Only a cut leaves the walk with a summary still open.
    let next = stack.last().map(|top| {
        encode_cursor(&Cursor {
            d: req.max_depth,
            s: stack.iter().map(|f| f.id).collect(),
            after: if char_offset > 0 {
                top.inputs.get(top.pos).cloned()
            } else {
                top.after.clone()
            },
            o: char_offset,
        })
    });
    // Asked of the whole tree at the end, so no earlier `next` has to carry that something was unreadable.
    let omitted = next.is_none() && summaries::tree_omits(tx, req.root_id, req.max_depth).await?;
    Ok(build_response(
        &root_ref,
        &emit.blocks,
        next.as_deref(),
        omitted,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_roundtrips_and_rejects_mismatch_or_bad_stack() {
        let cursor = Cursor {
            d: 2,
            s: vec![10, 4],
            after: Some(SummaryInput {
                source_kind: "message".to_owned(),
                source_id: 55,
            }),
            o: 12,
        };
        let encoded = encode_cursor(&cursor);
        assert_eq!(redact::stored(&encoded), encoded);
        assert_eq!(decode_cursor(&encoded, 10).unwrap(), cursor);
        assert!(decode_cursor(&encoded, 11).is_err());

        // Continuing with only ref and next preserves the cursor's depth; a conflicting depth is refused.
        let resumed = parse_request(&json!({"ref": "sum:10", "next": encoded})).unwrap();
        assert_eq!(resumed.max_depth, 2);
        assert!(parse_request(&json!({"ref": "sum:10", "depth": 1, "next": encoded})).is_err());
        assert_eq!(
            parse_request(&json!({"ref": "sum:10", "depth": 2, "next": encoded}))
                .unwrap()
                .max_depth,
            2
        );

        for (case, bad) in [
            ("not a cursor", "not-a-cursor"),
            ("cycle", "v2:d4:o0:a:10,10"),
            ("too deep", "v2:d1:o0:a:10,4"),
            ("no depth", "v2:d0:o0:a:10"),
            ("depth over the maximum", "v2:d17:o0:a:10"),
            ("negative offset", "v2:d1:o-1:amessage.5:10"),
            ("offset into nothing", "v2:d1:o3:a:10"),
            ("unknown input kind", "v2:d1:o0:apage.5:10"),
            ("empty stack", "v2:d1:o0:a:"),
        ] {
            assert!(decode_cursor(bad, 10).is_err(), "{case}");
        }
    }

    #[test]
    fn picture_annotation_replaces_trailing_placeholders_without_touching_user_text() {
        let parts = picture_refs("a:m1", 2);
        assert_eq!(parts, ["msg:a:m1/pictures/0", "msg:a:m1/pictures/1"]);
        assert_eq!(
            annotate_pictures("literal [image] text\n[image]\n[image]", &parts),
            "literal [image] text\n[image: msg:a:m1/pictures/0]\n[image: msg:a:m1/pictures/1]"
        );
        assert_eq!(
            annotate_pictures("caption without marker", &picture_refs("a:m2", 1)),
            "caption without marker\n[image: msg:a:m2/pictures/0]"
        );
    }

    #[test]
    fn oversized_korean_block_stays_under_byte_limit_and_progresses() {
        let body = "가".repeat(9_500);
        let spec = BlockSpec {
            reference: "msg:a:big".to_owned(),
            kind: "msg",
            path: "sum:1 > msg:a:big".to_owned(),
            role: Some("user"),
            date: "2026-12-20T00:00:00Z",
            grade: "owner",
            origin: "",
            depth: None,
            full_text: body.clone(),
            parts: Vec::new(),
        };
        let reserve = "x".repeat(200);
        let mut offset = 0usize;
        let mut rebuilt = String::new();
        while offset < body.chars().count() {
            let mut emit = EmitCtx {
                root_ref: "sum:1".to_owned(),
                budget_chars: MAX_BUDGET_TOKENS * CHARS_PER_TOKEN,
                max_bytes: EXPAND_MAX_BYTES,
                used_chars: 0,
                blocks: Vec::new(),
            };
            match emit.try_emit(&spec, offset, &reserve) {
                EmitOutcome::Sliced { next_offset } => {
                    assert!(next_offset > offset);
                    let resp = build_response("sum:1", &emit.blocks, Some(&reserve), false);
                    assert!(json_len(&resp) <= EXPAND_MAX_BYTES);
                    rebuilt.push_str(emit.blocks[0]["text"].as_str().unwrap());
                    offset = next_offset;
                }
                EmitOutcome::Emitted => {
                    let resp = build_response("sum:1", &emit.blocks, None, false);
                    assert!(json_len(&resp) <= EXPAND_MAX_BYTES);
                    rebuilt.push_str(emit.blocks[0]["text"].as_str().unwrap());
                    break;
                }
                EmitOutcome::BudgetCut => panic!("single block made no progress at {offset}"),
            }
        }
        assert_eq!(rebuilt, body);
    }
}
