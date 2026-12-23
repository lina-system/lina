// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! Bounded summary-tree expansion following `memory.summary_inputs` without model calls.
//! Every returned block carries its path (`sum:a > sum:b > msg:c`), and any incomplete outcome
//! uses the single generic marker `"partly omitted"` with no reason so callers cannot infer
//! whether a budget cut, depth cut, visit cap, forgotten input, or unreadable input applied.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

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

#[derive(Debug, Clone, PartialEq, Eq)]
struct CursorFrame {
    id: i64,
    ord: i32,
    d: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Cursor {
    r: i64,
    /// Original traversal depth bound so continuing with only `ref` and `next` keeps the same frontier.
    d: usize,
    s: Vec<CursorFrame>,
    o: usize,
    /// True once any non-resumable omission (forgotten, unreadable, empty inputs, or depth cut) occurred.
    p: bool,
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
    let frames: Vec<String> = cursor
        .s
        .iter()
        .map(|f| format!("{}.{}.{}", f.id, f.ord, f.d))
        .collect();
    format!(
        "v1:r{}:d{}:o{}:p{}:{}",
        cursor.r,
        cursor.d,
        cursor.o,
        u8::from(cursor.p),
        frames.join(",")
    )
}

fn decode_cursor(raw: &str, expected_root: i64) -> Result<Cursor, Value> {
    let bad = || err("next is not a valid expand continuation.");
    let rest = raw.strip_prefix("v1:").ok_or_else(bad)?;
    let mut parts = rest.split(':');
    let r = parts
        .next()
        .and_then(|s| s.strip_prefix('r'))
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or_else(bad)?;
    let d_max = parts
        .next()
        .and_then(|s| s.strip_prefix('d'))
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or_else(bad)?;
    let o = parts
        .next()
        .and_then(|s| s.strip_prefix('o'))
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or_else(bad)?;
    let p = match parts.next() {
        Some("p0") => false,
        Some("p1") => true,
        _ => return Err(bad()),
    };
    let stack_raw = parts.next().ok_or_else(bad)?;
    if parts.next().is_some() || stack_raw.is_empty() {
        return Err(bad());
    }
    let mut s = Vec::new();
    for item in stack_raw.split(',') {
        let mut fields = item.split('.');
        let id = fields
            .next()
            .and_then(|v| v.parse::<i64>().ok())
            .ok_or_else(bad)?;
        let ord = fields
            .next()
            .and_then(|v| v.parse::<i32>().ok())
            .ok_or_else(bad)?;
        let d = fields
            .next()
            .and_then(|v| v.parse::<usize>().ok())
            .ok_or_else(bad)?;
        if fields.next().is_some() {
            return Err(bad());
        }
        s.push(CursorFrame { id, ord, d });
    }
    if r != expected_root {
        return Err(err("next does not match ref."));
    }
    if d_max == 0
        || d_max > MAX_DEPTH
        || s.is_empty()
        || s.len() > d_max
        || s[0].id != expected_root
    {
        return Err(bad());
    }
    let mut seen = HashSet::with_capacity(s.len());
    for (idx, frame) in s.iter().enumerate() {
        if frame.ord < 0 || frame.d != idx || !seen.insert(frame.id) {
            return Err(bad());
        }
    }
    Ok(Cursor {
        r,
        d: d_max,
        s,
        o,
        p,
    })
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

fn format_path(stack: &[CursorFrame], leaf: &str) -> String {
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
    response
}

fn json_len(value: &Value) -> usize {
    serde_json::to_string(value).map_or(usize::MAX, |s| s.len())
}

fn partly_omitted(root_id: i64) -> Value {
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

fn msg_spec<'a>(stack: &[CursorFrame], orig: &'a SummaryOriginal) -> BlockSpec<'a> {
    let reference = format!("msg:{}", orig.uid);
    let parts = picture_refs(&orig.uid, orig.image_count);
    let full_text = annotate_pictures(&orig.content, &parts);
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

fn sum_spec<'a>(stack: &[CursorFrame], node: &'a SummaryNode) -> BlockSpec<'a> {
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

fn advance_ord(stack: &mut Vec<CursorFrame>, current_ord: i32) {
    let Some(frame) = stack.last_mut() else {
        return;
    };
    match current_ord.checked_add(1) {
        Some(next) => frame.ord = next,
        None => {
            stack.pop();
        }
    }
}

fn pop_exhausted(
    stack: &mut Vec<CursorFrame>,
    inputs_cache: &HashMap<i64, Vec<SummaryInput>>,
    pos_cache: &HashMap<i64, usize>,
) {
    while let Some(top) = stack.last() {
        let Some(list) = inputs_cache.get(&top.id) else {
            break;
        };
        let pos = pos_cache.get(&top.id).copied().unwrap_or(0);
        if pos >= list.len() {
            stack.pop();
        } else {
            break;
        }
    }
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
    let root_ref = format!("sum:{}", req.root_id);
    if req.max_depth == 0 {
        return Ok(partly_omitted(req.root_id));
    }

    let (mut stack, mut char_offset, mut permanent_omission) = match &req.cursor {
        Some(cursor) => {
            // Re-verify every ancestor summary under RLS so withdrawn or foreign frames never resume.
            for frame in &cursor.s {
                if summaries::node(tx, frame.id).await?.is_none() {
                    return Ok(partly_omitted(req.root_id));
                }
            }
            (cursor.s.clone(), cursor.o, cursor.p)
        }
        None => {
            if summaries::node(tx, req.root_id).await?.is_none() {
                return Ok(partly_omitted(req.root_id));
            }
            (
                vec![CursorFrame {
                    id: req.root_id,
                    ord: 0,
                    d: 0,
                }],
                0,
                false,
            )
        }
    };

    let mut inputs_cache: HashMap<i64, Vec<SummaryInput>> = HashMap::new();
    let mut pos_cache: HashMap<i64, usize> = HashMap::new();
    let mut emit = EmitCtx {
        root_ref: root_ref.clone(),
        budget_chars: req.budget_chars,
        max_bytes,
        used_chars: 0,
        blocks: Vec::new(),
    };
    let mut visits = 0usize;
    let mut truncated = false;

    while let Some(top) = stack.last().cloned() {
        if let Entry::Vacant(e) = inputs_cache.entry(top.id) {
            let list = summaries::inputs_from(tx, top.id, top.ord).await?;
            e.insert(list);
            pos_cache.insert(top.id, 0);
        }
        let pos = pos_cache.get(&top.id).copied().unwrap_or(0);
        let Some(inp) = inputs_cache
            .get(&top.id)
            .and_then(|list| list.get(pos))
            .cloned()
        else {
            if inputs_cache.get(&top.id).is_some_and(Vec::is_empty) && top.ord == 0 {
                permanent_omission = true;
            }
            stack.pop();
            char_offset = 0;
            continue;
        };
        if visits >= req.max_visits {
            truncated = true;
            break;
        }
        visits += 1;

        let reserve = encode_cursor(&Cursor {
            r: req.root_id,
            d: req.max_depth,
            s: stack.clone(),
            o: char_offset.max(usize::MAX / 2),
            p: true,
        });

        match inp.source_kind.as_str() {
            "summary" => {
                let Ok(child_id) = inp.source_id.parse::<i64>() else {
                    *pos_cache.entry(top.id).or_default() += 1;
                    advance_ord(&mut stack, inp.ordinal);
                    permanent_omission = true;
                    char_offset = 0;
                    continue;
                };
                if stack.iter().any(|f| f.id == child_id) {
                    *pos_cache.entry(top.id).or_default() += 1;
                    advance_ord(&mut stack, inp.ordinal);
                    permanent_omission = true;
                    char_offset = 0;
                    continue;
                }
                let Some(node) = summaries::node(tx, child_id).await? else {
                    *pos_cache.entry(top.id).or_default() += 1;
                    advance_ord(&mut stack, inp.ordinal);
                    permanent_omission = true;
                    char_offset = 0;
                    continue;
                };
                let child_d = top.d + 1;
                if child_d < req.max_depth {
                    *pos_cache.entry(top.id).or_default() += 1;
                    advance_ord(&mut stack, inp.ordinal);
                    char_offset = 0;
                    stack.push(CursorFrame {
                        id: child_id,
                        ord: 0,
                        d: child_d,
                    });
                    continue;
                }
                let spec = sum_spec(&stack, &node);
                match emit.try_emit(&spec, char_offset, &reserve) {
                    EmitOutcome::Emitted => {
                        permanent_omission = true;
                        *pos_cache.entry(top.id).or_default() += 1;
                        advance_ord(&mut stack, inp.ordinal);
                        char_offset = 0;
                    }
                    EmitOutcome::BudgetCut => {
                        truncated = true;
                        break;
                    }
                    EmitOutcome::Sliced { next_offset } => {
                        permanent_omission = true;
                        char_offset = next_offset;
                        truncated = true;
                        break;
                    }
                }
            }
            "message" => {
                let Ok(msg_id) = inp.source_id.parse::<i64>() else {
                    *pos_cache.entry(top.id).or_default() += 1;
                    advance_ord(&mut stack, inp.ordinal);
                    permanent_omission = true;
                    char_offset = 0;
                    continue;
                };
                let Some(orig) = records::summary_original_by_id(tx, msg_id).await? else {
                    *pos_cache.entry(top.id).or_default() += 1;
                    advance_ord(&mut stack, inp.ordinal);
                    permanent_omission = true;
                    char_offset = 0;
                    continue;
                };
                let spec = msg_spec(&stack, &orig);
                match emit.try_emit(&spec, char_offset, &reserve) {
                    EmitOutcome::Emitted => {
                        *pos_cache.entry(top.id).or_default() += 1;
                        advance_ord(&mut stack, inp.ordinal);
                        char_offset = 0;
                    }
                    EmitOutcome::BudgetCut => {
                        truncated = true;
                        break;
                    }
                    EmitOutcome::Sliced { next_offset } => {
                        char_offset = next_offset;
                        truncated = true;
                        break;
                    }
                }
            }
            _ => {
                *pos_cache.entry(top.id).or_default() += 1;
                advance_ord(&mut stack, inp.ordinal);
                permanent_omission = true;
                char_offset = 0;
            }
        }
    }

    pop_exhausted(&mut stack, &inputs_cache, &pos_cache);
    let next = if truncated && !stack.is_empty() {
        Some(encode_cursor(&Cursor {
            r: req.root_id,
            d: req.max_depth,
            s: stack,
            o: char_offset,
            p: permanent_omission,
        }))
    } else {
        None
    };

    Ok(build_response(
        &root_ref,
        &emit.blocks,
        next.as_deref(),
        permanent_omission,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_roundtrips_and_rejects_mismatch_or_bad_stack() {
        let cursor = Cursor {
            r: 10,
            d: 2,
            s: vec![
                CursorFrame {
                    id: 10,
                    ord: 1,
                    d: 0,
                },
                CursorFrame {
                    id: 4,
                    ord: 2,
                    d: 1,
                },
            ],
            o: 12,
            p: true,
        };
        let encoded = encode_cursor(&cursor);
        assert_eq!(redact::stored(&encoded), encoded);
        assert_eq!(decode_cursor(&encoded, 10).unwrap(), cursor);
        assert!(decode_cursor(&encoded, 11).is_err());
        assert!(decode_cursor("not-a-cursor", 10).is_err());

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

        let cycle = Cursor {
            r: 10,
            d: 4,
            s: vec![
                CursorFrame {
                    id: 10,
                    ord: 0,
                    d: 0,
                },
                CursorFrame {
                    id: 10,
                    ord: 0,
                    d: 1,
                },
            ],
            o: 0,
            p: false,
        };
        assert!(decode_cursor(&encode_cursor(&cycle), 10).is_err());

        let neg_ord = Cursor {
            r: 10,
            d: 1,
            s: vec![CursorFrame {
                id: 10,
                ord: -1,
                d: 0,
            }],
            o: 0,
            p: false,
        };
        assert!(decode_cursor(&encode_cursor(&neg_ord), 10).is_err());

        let too_deep = Cursor {
            r: 10,
            d: 1,
            s: vec![
                CursorFrame {
                    id: 10,
                    ord: 0,
                    d: 0,
                },
                CursorFrame {
                    id: 4,
                    ord: 0,
                    d: 1,
                },
            ],
            o: 0,
            p: false,
        };
        assert!(decode_cursor(&encode_cursor(&too_deep), 10).is_err());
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
