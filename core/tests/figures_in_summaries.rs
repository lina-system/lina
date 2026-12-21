//! Deterministic multi-level summary experiment harness for Issue #1759.
//!
//! Compares LINA's current summary-tree mechanics (`core/src/memory/refine/summary.rs`)
//! against a code-carried, source-linked list of current values and two negative controls
//! across invented 2-level (`depth 1`, 4 leaves) and 3-level (`depth 2`, 16 leaves)
//! conversations.
//!
//! IMPORTANT: no live LLM endpoint is called here (`MAGPIE_BASE_URL` / `MAGPIE_API_KEY`
//! unset). All non-fallback retention profiles below are deterministic synthetic
//! simulators; `edge-fallback` executes `summary.rs`'s real truncation fallback text.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

// Constants mirrored verbatim from `core/src/memory/refine/summary.rs` and
// `core/src/adapters/tools/open.rs`.
const CHUNK: usize = 72_000;
const AIM: usize = 6_000;
const AS_IS: usize = 1_500;
const EDGE: usize = 1_500;
const FAN: usize = 4;
const PAGE_CHARS: usize = 8_000;
const CHARS_PER_TOKEN: usize = 3;
const FALLBACK_SEP: &str =
    "\n\n[The middle is left out here; open on this summary gives the whole text.]\n\n";

// Target leaf size near `CHUNK` so every leaf crosses `AS_IS` and `2 * EDGE`
// and requires multi-page `open` scans when searched linearly.
const LEAF_TARGET_CHARS: usize = 68_000;
const TURNS_PER_LEAF: usize = 10;
const CARRIED_KEYED_CAP: usize = 24;
const CARRIED_KEYED_MAX_CHARS: usize = 2_000;
const SIM_SEEDS: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FactKind {
    Amount,
    Date,
    Name,
    Id,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FactRole {
    Static,
    CorrectedInitial,
    CorrectedFinal,
    Forgotten,
}

#[derive(Clone, Debug)]
struct FactSpec {
    key: &'static str,
    kind: FactKind,
    role: FactRole,
    value: &'static str,
    leaf: usize,
    turn_in_leaf: usize,
    /// Position bias inside the leaf (`0` = head `< 1500`, `1` = middle, `2` = tail `> 66500`).
    zone: usize,
}

impl FactSpec {
    fn turn_seq(&self) -> usize {
        self.leaf * TURNS_PER_LEAF + self.turn_in_leaf
    }

    fn msg_uid(&self) -> String {
        format!("t{}-m1", self.turn_seq())
    }

    fn rendered_line(&self) -> String {
        format!("{} = {}", self.key, self.value)
    }
}

#[derive(Clone, Debug)]
struct Message {
    uid: String,
    turn_seq: usize,
    content: String,
    forgotten: bool,
}

#[derive(Clone, Debug)]
struct CarriedEntry {
    key: String,
    value: String,
    source_msg: String,
    turn_seq: usize,
}

#[derive(Clone, Debug)]
struct SummaryNode {
    depth: usize,
    leaf_start: usize,
    leaf_end: usize,
    turn_ids: BTreeSet<usize>,
    children: Vec<usize>,
    text: String,
    carried: Vec<CarriedEntry>,
    /// Populated only by the `carried-no-provenance-forget` negative control.
    bare_carried_values: Vec<String>,
}

#[derive(Clone, Debug)]
struct Conversation {
    leaf_count: usize,
    top_depth: usize,
    messages: Vec<Message>,
    leaf_messages: Vec<Vec<usize>>,
    facts: Vec<FactSpec>,
    noise_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Regime {
    EdgeFallback,
    Retain { pct: u64 },
    LosslessOracle,
}

impl Regime {
    fn name(self) -> String {
        match self {
            Self::EdgeFallback => "edge-fallback".to_owned(),
            Self::Retain { pct } => format!("synthetic-retain-{pct}"),
            Self::LosslessOracle => "lossless-oracle".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Variant {
    BaselineTree,
    CarriedKeyed,
    CarriedUnkeyedNaive,
    CarriedNoProvenanceForget,
}

impl Variant {
    fn name(self) -> &'static str {
        match self {
            Self::BaselineTree => "baseline-tree",
            Self::CarriedKeyed => "carried-keyed-list",
            Self::CarriedUnkeyedNaive => "carried-unkeyed-naive",
            Self::CarriedNoProvenanceForget => "carried-no-provenance-forget",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnswerOutcome {
    Right,
    Outdated,
    Missing,
}

#[derive(Clone, Debug, Default)]
struct EvalStats {
    right: usize,
    outdated: usize,
    missing: usize,
    prose_conflicts: usize,
    forgotten_leaked: usize,
    forgotten_checks: usize,
    open_calls_no_index: usize,
    open_calls_targeted: usize,
    top_summary_chars: usize,
    carried_chars: usize,
    total_input_chars: usize,
}

fn slice_edges(text: &str, head: usize, tail: usize, sep: &str) -> String {
    let len = text.chars().count();
    if len <= head + tail {
        return text.to_owned();
    }
    let first: String = text.chars().take(head).collect();
    let last: String = text.chars().skip(len - tail).collect();
    format!("{first}{sep}{last}")
}

fn fan(broken: &[bool]) -> Option<usize> {
    let mut start = 0;
    for (i, &split) in broken.iter().enumerate() {
        if split {
            start = i;
        }
        if i + 1 - start == FAN {
            return Some(start);
        }
    }
    None
}

fn est_tokens(chars: usize) -> usize {
    chars.div_ceil(CHARS_PER_TOKEN)
}

/// Deterministic FNV-1a 64-bit hash used so every synthetic retention trial is reproducible.
fn det_hash(seed: u64, depth: usize, leaf_start: usize, value: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in seed
        .to_le_bytes()
        .into_iter()
        .chain(depth.to_le_bytes())
        .chain(leaf_start.to_le_bytes())
        .chain(value.as_bytes().iter().copied())
    {
        h ^= u64::from(byte);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn fact_set(leaf_count: usize) -> Vec<FactSpec> {
    let mid_correction_leaf = leaf_count / 2;
    let final_correction_leaf = leaf_count - 1;
    vec![
        FactSpec {
            key: "invoice_deposit",
            kind: FactKind::Amount,
            role: FactRole::Static,
            value: "$14,250.00",
            leaf: 0,
            turn_in_leaf: 1,
            zone: 0,
        },
        FactSpec {
            key: "annual_cap",
            kind: FactKind::Amount,
            role: FactRole::Static,
            value: "KRW 48,500,000",
            leaf: 0,
            turn_in_leaf: 4,
            zone: 1,
        },
        FactSpec {
            key: "freight_fee",
            kind: FactKind::Amount,
            role: FactRole::Static,
            value: "$1,875.50",
            leaf: 0,
            turn_in_leaf: 10,
            zone: 2,
        },
        FactSpec {
            key: "kickoff_date",
            kind: FactKind::Date,
            role: FactRole::Static,
            value: "2026-01-12",
            leaf: 0,
            turn_in_leaf: 1,
            zone: 0,
        },
        FactSpec {
            key: "audit_cutoff",
            kind: FactKind::Date,
            role: FactRole::Static,
            value: "2026-03-19",
            leaf: 0,
            turn_in_leaf: 5,
            zone: 1,
        },
        FactSpec {
            key: "lead_vendor",
            kind: FactKind::Name,
            role: FactRole::Static,
            value: "Harborline Freight Co.",
            leaf: 0,
            turn_in_leaf: 5,
            zone: 1,
        },
        FactSpec {
            key: "escrow_contact",
            kind: FactKind::Name,
            role: FactRole::Static,
            value: "Mina Park",
            leaf: 0,
            turn_in_leaf: 9,
            zone: 2,
        },
        FactSpec {
            key: "contract_id",
            kind: FactKind::Id,
            role: FactRole::Static,
            value: "CTR-2026-0418",
            leaf: 0,
            turn_in_leaf: 1,
            zone: 0,
        },
        FactSpec {
            key: "shipment_ref",
            kind: FactKind::Id,
            role: FactRole::Static,
            value: "SHP-99421-B",
            leaf: 0,
            turn_in_leaf: 6,
            zone: 1,
        },
        FactSpec {
            key: "account_code",
            kind: FactKind::Id,
            role: FactRole::Static,
            value: "ACCT-7731-K",
            leaf: 0,
            turn_in_leaf: 10,
            zone: 2,
        },
        // Correction 1 (amount): leaf 0 middle -> middle leaf.
        FactSpec {
            key: "renewal_budget",
            kind: FactKind::Amount,
            role: FactRole::CorrectedInitial,
            value: "$82,000",
            leaf: 0,
            turn_in_leaf: 6,
            zone: 1,
        },
        FactSpec {
            key: "renewal_budget",
            kind: FactKind::Amount,
            role: FactRole::CorrectedFinal,
            value: "$96,400",
            leaf: mid_correction_leaf,
            turn_in_leaf: 5,
            zone: 1,
        },
        // Correction 2 (date): leaf 0 middle -> final leaf.
        FactSpec {
            key: "delivery_deadline",
            kind: FactKind::Date,
            role: FactRole::CorrectedInitial,
            value: "2026-04-03",
            leaf: 0,
            turn_in_leaf: 4,
            zone: 1,
        },
        FactSpec {
            key: "delivery_deadline",
            kind: FactKind::Date,
            role: FactRole::CorrectedFinal,
            value: "2026-04-17",
            leaf: final_correction_leaf,
            turn_in_leaf: 5,
            zone: 1,
        },
        // Forgotten value on its own dedicated turn (leaf 0, turn 3) so forgetting it
        // withdraws only `passport_ref` and leaves unrelated facts intact.
        FactSpec {
            key: "passport_ref",
            kind: FactKind::Id,
            role: FactRole::Forgotten,
            value: "P8841209",
            leaf: 0,
            turn_in_leaf: 3,
            zone: 1,
        },
    ]
}

fn filler_paragraph(leaf: usize, turn_in_leaf: usize, target_len: usize) -> String {
    let mut s = format!(
        "user: Routine planning note for leaf {leaf} turn {turn_in_leaf}; checking queue health, \
         batch timing, and checklist review without changing earlier commitments. "
    );
    let pad =
        "Discussed staging checklist, log formatting, retry spacing, and documentation wording. ";
    while s.len() + pad.len() < target_len {
        s.push_str(pad);
    }
    s.truncate(target_len);
    s
}

fn build_conversation(leaf_count: usize, top_depth: usize) -> Conversation {
    let facts = fact_set(leaf_count);
    let mut messages = Vec::new();
    let mut leaf_messages = vec![Vec::new(); leaf_count];
    let mut noise_count = 0usize;

    for (leaf, slot) in leaf_messages.iter_mut().enumerate() {
        for turn_in_leaf in 1..=TURNS_PER_LEAF {
            let turn_seq = leaf * TURNS_PER_LEAF + turn_in_leaf;
            let mut turn_facts: Vec<&FactSpec> = facts
                .iter()
                .filter(|f| f.leaf == leaf && f.turn_in_leaf == turn_in_leaf)
                .collect();
            turn_facts.sort_by_key(|f| f.zone);

            let mut content = String::new();
            // Place head facts immediately so they sit inside the first 1,500 chars of the leaf.
            for f in turn_facts.iter().filter(|f| f.zone == 0) {
                let _ = writeln!(
                    content,
                    "user: recorded {} ({:?})",
                    f.rendered_line(),
                    f.kind
                );
            }
            // Place middle facts near the middle of the turn/leaf.
            let body_target =
                (LEAF_TARGET_CHARS / TURNS_PER_LEAF).saturating_sub(content.len() + 250);
            let half = body_target / 2;
            let filler_a = filler_paragraph(leaf, turn_in_leaf, half);
            content.push_str(&filler_a);
            content.push('\n');
            for f in turn_facts.iter().filter(|f| f.zone == 1) {
                let _ = writeln!(
                    content,
                    "user: recorded {} ({:?})",
                    f.rendered_line(),
                    f.kind
                );
            }
            // Add one synthetic background noise metric per turn (12+ per leaf including sub-metrics).
            let _ = writeln!(
                content,
                "assistant: status build_id=BLD-{leaf:02}{turn_in_leaf:02} latency_ms={} rows_seen={}",
                120 + leaf * 7 + turn_in_leaf,
                4_000 + leaf * 100 + turn_in_leaf * 3,
            );
            noise_count += 3;

            let filler_b = filler_paragraph(leaf, turn_in_leaf, half);
            content.push_str(&filler_b);
            // Place tail facts at the end so tail facts sit in the final 1,500 chars of the leaf.
            for f in turn_facts.iter().filter(|f| f.zone == 2) {
                let _ = write!(
                    content,
                    "\nuser: recorded {} ({:?})",
                    f.rendered_line(),
                    f.kind
                );
            }

            let idx = messages.len();
            messages.push(Message {
                uid: format!("t{turn_seq}-m1"),
                turn_seq,
                content,
                forgotten: false,
            });
            slot.push(idx);
        }
    }

    Conversation {
        leaf_count,
        top_depth,
        messages,
        leaf_messages,
        facts,
        noise_count,
    }
}

fn leaf_raw_text(conv: &Conversation, leaf: usize) -> String {
    conv.leaf_messages[leaf]
        .iter()
        .map(|&idx| &conv.messages[idx])
        .filter(|m| !m.forgotten)
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Exact text `open sum:<id>` returns for a depth-0 summary (`SUMMARY_MESSAGES` in `records.rs`).
fn open_leaf_text(conv: &Conversation, leaf: usize) -> String {
    conv.leaf_messages[leaf]
        .iter()
        .map(|&idx| &conv.messages[idx])
        .filter(|m| !m.forgotten)
        .map(|m| format!("[msg:{}] user\n{}", m.uid, m.content))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn carried_entries_for_leaf(
    conv: &Conversation,
    leaf: usize,
    variant: Variant,
) -> Vec<CarriedEntry> {
    let mut entries = Vec::new();
    for &idx in &conv.leaf_messages[leaf] {
        let m = &conv.messages[idx];
        if m.forgotten {
            continue;
        }
        for line in m.content.lines() {
            if let Some(rest) = line.strip_prefix("user: recorded ")
                && let Some((pair, _kind)) = rest.rsplit_once(" (")
                && let Some((key, val)) = pair.split_once(" = ")
            {
                entries.push(CarriedEntry {
                    key: key.to_owned(),
                    value: val.to_owned(),
                    source_msg: m.uid.clone(),
                    turn_seq: m.turn_seq,
                });
            } else if variant == Variant::CarriedUnkeyedNaive
                && let Some(rest) = line.strip_prefix("assistant: status ")
            {
                for tok in rest.split_whitespace() {
                    if let Some((key, val)) = tok.split_once('=') {
                        entries.push(CarriedEntry {
                            key: format!("l{leaf}_t{}_{key}", m.turn_seq),
                            value: val.to_owned(),
                            source_msg: m.uid.clone(),
                            turn_seq: m.turn_seq,
                        });
                    }
                }
            }
        }
    }
    entries
}

fn merge_carried(inputs: Vec<Vec<CarriedEntry>>, variant: Variant) -> Vec<CarriedEntry> {
    match variant {
        Variant::BaselineTree => Vec::new(),
        Variant::CarriedKeyed => {
            // Keyed deduplication: latest turn_seq wins per subject_key (mirrors `memory.lines.subject_key`).
            let mut by_key: BTreeMap<String, CarriedEntry> = BTreeMap::new();
            for list in inputs {
                for entry in list {
                    let replace = by_key
                        .get(&entry.key)
                        .is_none_or(|prev| entry.turn_seq >= prev.turn_seq);
                    if replace {
                        by_key.insert(entry.key.clone(), entry);
                    }
                }
            }
            let mut out: Vec<CarriedEntry> = by_key.into_values().collect();
            out.sort_by_key(|e| (e.turn_seq, e.key.clone()));
            if out.len() > CARRIED_KEYED_CAP {
                let keep_from = out.len() - CARRIED_KEYED_CAP;
                out.drain(0..keep_from);
            }
            out
        }
        Variant::CarriedUnkeyedNaive | Variant::CarriedNoProvenanceForget => {
            // Naive carry keeps every extracted item with no subject_key reconciliation or cap.
            inputs.into_iter().flatten().collect()
        }
    }
}

fn render_carried(entries: &[CarriedEntry], variant: Variant) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n\nCurrent values:\n");
    for e in entries {
        match variant {
            Variant::CarriedNoProvenanceForget => {
                let _ = writeln!(out, "- {}: {}", e.key, e.value);
            }
            _ => {
                let _ = writeln!(out, "- {}: {} [msg:{}]", e.key, e.value, e.source_msg);
            }
        }
    }
    out
}

fn render_bare_values(values: &[String]) -> String {
    if values.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n\nCarried values (unlinked):\n");
    for v in values {
        let _ = writeln!(out, "- {v}");
    }
    out
}

fn summarize_prose(
    input: &str,
    present_values: &[String],
    regime: Regime,
    seed: u64,
    depth: usize,
    leaf_start: usize,
    superseded_pairs: &[(&str, &str)],
) -> String {
    if input.chars().count() < AS_IS {
        return input.to_owned();
    }
    match regime {
        Regime::EdgeFallback => slice_edges(input, EDGE, EDGE, FALLBACK_SEP),
        Regime::LosslessOracle => {
            // Idealized upper-bound model: keeps every figure verbatim and reconciles
            // any superseded value once both old and new appear in the same merge input.
            let mut text = String::from("Summary (synthetic lossless reconciling oracle):\n");
            for v in present_values {
                let superseded = superseded_pairs
                    .iter()
                    .any(|&(old, new)| v == old && present_values.iter().any(|p| p == new));
                if !superseded {
                    let _ = writeln!(text, "- {v}");
                }
            }
            let target = (AIM * 7 / 12).min(input.chars().count().saturating_sub(1));
            let prose = "Preserved key discussion points, constraints, and follow-up items. ";
            while text.chars().count() + prose.len() < target {
                text.push_str(prose);
            }
            text
        }
        Regime::Retain { pct } => {
            let mut kept = Vec::new();
            for v in present_values {
                let roll = det_hash(seed, depth, leaf_start, v) % 100;
                if roll < pct {
                    kept.push(v.as_str());
                }
            }
            let mut text = format!("Summary (synthetic deterministic retain={pct}%):\n");
            for v in kept {
                let _ = writeln!(text, "- {v}");
            }
            // Pad prose to a representative ~3,500-char summary body (within `AIM = 6_000`)
            // so baseline top-summary sizes reflect real prose compaction rather than stub lines.
            let target = (AIM * 7 / 12).min(input.chars().count().saturating_sub(1));
            let prose = "Preserved key discussion points, constraints, and follow-up items. ";
            while text.chars().count() + prose.len() < target {
                text.push_str(prose);
            }
            text
        }
    }
}

fn values_in_text(text: &str, all_values: &[&str]) -> Vec<String> {
    all_values
        .iter()
        .filter(|&&v| text.contains(v))
        .map(|&v| v.to_owned())
        .collect()
}

fn build_tree(
    conv: &Conversation,
    regime: Regime,
    variant: Variant,
    seed: u64,
    pre_forget_bare_values: Option<&[String]>,
) -> (Vec<SummaryNode>, usize) {
    let all_values: Vec<&str> = conv.facts.iter().map(|f| f.value).collect();
    let mut superseded_pairs: Vec<(&str, &str)> = Vec::new();
    for init in conv
        .facts
        .iter()
        .filter(|f| f.role == FactRole::CorrectedInitial)
    {
        if let Some(final_f) = conv
            .facts
            .iter()
            .find(|f| f.role == FactRole::CorrectedFinal && f.key == init.key)
        {
            superseded_pairs.push((init.value, final_f.value));
        }
    }
    let mut nodes: Vec<SummaryNode> = Vec::new();
    let mut level_ids: Vec<usize> = Vec::new();

    for leaf in 0..conv.leaf_count {
        let raw = leaf_raw_text(conv, leaf);
        let present = values_in_text(&raw, &all_values);
        let text = summarize_prose(&raw, &present, regime, seed, 0, leaf, &superseded_pairs);
        let carried = carried_entries_for_leaf(conv, leaf, variant);
        let bare = if variant == Variant::CarriedNoProvenanceForget {
            pre_forget_bare_values
                .map(<[String]>::to_vec)
                .unwrap_or_else(|| carried.iter().map(|e| e.value.clone()).collect())
        } else {
            Vec::new()
        };
        let turn_ids = conv.leaf_messages[leaf]
            .iter()
            .filter(|&&idx| !conv.messages[idx].forgotten)
            .map(|&idx| conv.messages[idx].turn_seq)
            .collect();
        let id = nodes.len();
        nodes.push(SummaryNode {
            depth: 0,
            leaf_start: leaf,
            leaf_end: leaf,
            turn_ids,
            children: Vec::new(),
            text,
            carried,
            bare_carried_values: bare,
        });
        level_ids.push(id);
    }

    for depth in 1..=conv.top_depth {
        let broken = vec![false; level_ids.len()];
        let mut cursor = 0;
        let mut next_level = Vec::new();
        while cursor + FAN <= level_ids.len() {
            let rel = fan(&broken[cursor..]).expect("contiguous slice has FAN nodes");
            let start = cursor + rel;
            let child_ids = level_ids[start..start + FAN].to_vec();
            let input = child_ids
                .iter()
                .map(|&cid| nodes[cid].text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            let present = values_in_text(&input, &all_values);
            let leaf_start = nodes[child_ids[0]].leaf_start;
            let leaf_end = nodes[child_ids[FAN - 1]].leaf_end;
            let text = summarize_prose(
                &input,
                &present,
                regime,
                seed,
                depth,
                leaf_start,
                &superseded_pairs,
            );
            let child_carried: Vec<Vec<CarriedEntry>> = child_ids
                .iter()
                .map(|&cid| nodes[cid].carried.clone())
                .collect();
            let carried = merge_carried(child_carried, variant);
            let bare = if variant == Variant::CarriedNoProvenanceForget {
                let mut merged = Vec::new();
                for &cid in &child_ids {
                    for v in &nodes[cid].bare_carried_values {
                        if !merged.contains(v) {
                            merged.push(v.clone());
                        }
                    }
                }
                merged
            } else {
                Vec::new()
            };
            let mut turn_ids = BTreeSet::new();
            for &cid in &child_ids {
                turn_ids.extend(nodes[cid].turn_ids.iter().copied());
            }
            let id = nodes.len();
            nodes.push(SummaryNode {
                depth,
                leaf_start,
                leaf_end,
                turn_ids,
                children: child_ids,
                text,
                carried,
                bare_carried_values: bare,
            });
            next_level.push(id);
            cursor = start + FAN;
        }
        level_ids = next_level;
    }

    assert_eq!(level_ids.len(), 1, "tree must converge to one root summary");
    (nodes, level_ids[0])
}

/// Exact text `memory::summaries::open()` returns for an internal node (`depth > 0`).
fn open_internal_text(nodes: &[SummaryNode], id: usize) -> (String, Vec<(usize, usize)>) {
    let mut body = String::new();
    let mut child_marker_ends = Vec::with_capacity(nodes[id].children.len());
    for (idx, &cid) in nodes[id].children.iter().enumerate() {
        if idx > 0 {
            body.push_str("\n\n");
        }
        let header = format!("[sum:{cid}]");
        body.push_str(&header);
        // The agent can call `open sum:<cid>` once the entire `[sum:<cid>]` ref appears.
        let marker_end = body.chars().count();
        child_marker_ends.push((cid, marker_end));
        body.push('\n');
        body.push_str(&nodes[cid].text);
    }
    (body, child_marker_ends)
}

fn char_pos_of(haystack: &str, needle: &str) -> usize {
    haystack.find(needle).map_or_else(
        || haystack.chars().count(),
        |b| haystack[..b].chars().count(),
    )
}

fn prefix_contains(haystack: &str, char_limit: usize, needle: &str) -> bool {
    let byte_end = haystack
        .char_indices()
        .nth(char_limit)
        .map_or(haystack.len(), |(i, _)| i);
    haystack[..byte_end].contains(needle)
}

fn scan_subtree(
    conv: &Conversation,
    nodes: &[SummaryNode],
    id: usize,
    target_leaf: usize,
    target_value: &str,
    calls: &mut usize,
) -> bool {
    let node = &nodes[id];
    if node.depth == 0 {
        let body = open_leaf_text(conv, node.leaf_start);
        if node.leaf_start == target_leaf {
            let pos = char_pos_of(&body, target_value);
            *calls += (pos / PAGE_CHARS) + 1;
            return true;
        }
        *calls += body.chars().count().div_ceil(PAGE_CHARS);
        return false;
    }

    let (body, marker_ends) = open_internal_text(nodes, id);
    let mut pages_read = 0usize;
    for (cid, marker_end) in marker_ends {
        let needed_pages = marker_end.div_ceil(PAGE_CHARS).max(1);
        while pages_read < needed_pages {
            pages_read += 1;
            *calls += 1;
            if prefix_contains(&body, pages_read * PAGE_CHARS, target_value) {
                return true;
            }
        }
        if scan_subtree(conv, nodes, cid, target_leaf, target_value, calls) {
            return true;
        }
    }
    false
}

/// Counts actual `open` pages (`PAGE_CHARS = 8_000`) to reach and read a target value
/// using `memory::summaries::open()` pagination from `at = 0`, stopping immediately if an
/// internal summary page already contains `target_value`:
/// - `no_index`: demand-driven DFS that reads internal pages only as each child ref is needed.
/// - `targeted`: follows the known child branch from root toward `target_leaf`, charging the
///   pages needed to expose each child ref and stopping early if an internal page matches.
fn open_cost_for_fact(
    conv: &Conversation,
    nodes: &[SummaryNode],
    root_id: usize,
    target_leaf: usize,
    target_value: &str,
) -> (usize, usize) {
    let mut no_index = 0usize;
    let found = scan_subtree(
        conv,
        nodes,
        root_id,
        target_leaf,
        target_value,
        &mut no_index,
    );
    debug_assert!(found, "target leaf {target_leaf} must exist under root");

    let mut targeted = 0usize;
    let mut current = root_id;
    let mut found_in_internal = false;
    while nodes[current].depth > 0 {
        let (body, marker_ends) = open_internal_text(nodes, current);
        let next_cid = nodes[current]
            .children
            .iter()
            .copied()
            .find(|&cid| nodes[cid].leaf_start <= target_leaf && target_leaf <= nodes[cid].leaf_end)
            .expect("branch must cover target_leaf");
        let marker_end = marker_ends
            .iter()
            .find(|&&(cid, _)| cid == next_cid)
            .map(|&(_, end)| end)
            .expect("marker exists for child");
        let needed_pages = marker_end.div_ceil(PAGE_CHARS).max(1);
        for page in 1..=needed_pages {
            targeted += 1;
            if prefix_contains(&body, page * PAGE_CHARS, target_value) {
                found_in_internal = true;
                break;
            }
        }
        if found_in_internal {
            break;
        }
        current = next_cid;
    }
    if !found_in_internal {
        let body = open_leaf_text(conv, target_leaf);
        let pos = char_pos_of(&body, target_value);
        targeted += (pos / PAGE_CHARS) + 1;
    }

    (no_index, targeted)
}

fn evaluate(conv: &Conversation, regime: Regime, variant: Variant, seed: u64) -> EvalStats {
    // Capture unlinked values BEFORE forget so the negative control shows stale retention.
    let pre_forget_bare: Vec<String> = conv.facts.iter().map(|f| f.value.to_owned()).collect();

    // Forget the message carrying `passport_ref` (turn 3 in leaf 0).
    let mut forgotten_conv = conv.clone();
    let forgotten_fact = forgotten_conv
        .facts
        .iter()
        .find(|f| f.role == FactRole::Forgotten)
        .expect("fixture includes one forgotten fact")
        .clone();
    let forgotten_uid = forgotten_fact.msg_uid();
    for m in &mut forgotten_conv.messages {
        if m.uid == forgotten_uid {
            m.forgotten = true;
        }
    }

    let bare_override =
        (variant == Variant::CarriedNoProvenanceForget).then_some(pre_forget_bare.as_slice());
    let (nodes, root_id) = build_tree(&forgotten_conv, regime, variant, seed, bare_override);
    let root = &nodes[root_id];

    let carried_text = if variant == Variant::CarriedNoProvenanceForget {
        render_bare_values(&root.bare_carried_values)
    } else {
        render_carried(&root.carried, variant)
    };
    let top_prompt = format!("{}{}", root.text, carried_text);

    let mut stats = EvalStats {
        top_summary_chars: root.text.chars().count(),
        carried_chars: carried_text.chars().count(),
        total_input_chars: top_prompt.chars().count(),
        forgotten_checks: 1,
        ..EvalStats::default()
    };

    // Forgotten check: must NOT appear anywhere in top prompt (summary + carried list).
    if top_prompt.contains(forgotten_fact.value) {
        stats.forgotten_leaked = 1;
    }

    // Group live questions by logical key so corrections check right vs outdated cleanly.
    let mut queries: BTreeMap<&str, (Option<&FactSpec>, &FactSpec)> = BTreeMap::new();
    for f in &forgotten_conv.facts {
        match f.role {
            FactRole::Static => {
                queries.insert(f.key, (None, f));
            }
            FactRole::CorrectedInitial => {
                queries
                    .entry(f.key)
                    .and_modify(|e| e.0 = Some(f))
                    .or_insert((Some(f), f));
            }
            FactRole::CorrectedFinal => {
                queries
                    .entry(f.key)
                    .and_modify(|e| e.1 = f)
                    .or_insert((None, f));
            }
            FactRole::Forgotten => {}
        }
    }

    for (old_opt, current) in queries.into_values() {
        let has_current = top_prompt.contains(current.value);
        let has_old = old_opt.is_some_and(|old| top_prompt.contains(old.value));
        let list_has_current = carried_text.contains(current.value);
        let list_has_old = old_opt.is_some_and(|old| carried_text.contains(old.value));
        let prose_has_old = old_opt.is_some_and(|old| root.text.contains(old.value));

        let outcome = if variant == Variant::CarriedKeyed {
            // Structured list supersedes prose when authoritative, but count stale prose
            // mentions separately so readers see the prose-vs-list contradiction risk.
            if list_has_current && !list_has_old && prose_has_old {
                stats.prose_conflicts += 1;
            }
            match (list_has_current, list_has_old) {
                (true, false) => AnswerOutcome::Right,
                (_, true) => AnswerOutcome::Outdated,
                (false, false) => AnswerOutcome::Missing,
            }
        } else {
            match (has_current, has_old) {
                // If both old and new appear unkeyed (negative control), mark outdated/ambiguous.
                (true, true) => AnswerOutcome::Outdated,
                (true, false) => AnswerOutcome::Right,
                (false, true) => AnswerOutcome::Outdated,
                (false, false) => AnswerOutcome::Missing,
            }
        };

        match outcome {
            AnswerOutcome::Right => {
                stats.right += 1;
                // Optional verification call when source-linked entry is present.
                if matches!(variant, Variant::CarriedKeyed) {
                    stats.open_calls_targeted += 1;
                }
            }
            AnswerOutcome::Outdated => {
                stats.outdated += 1;
                let (scan, tgt) = open_cost_for_fact(
                    &forgotten_conv,
                    &nodes,
                    root_id,
                    current.leaf,
                    current.value,
                );
                stats.open_calls_no_index += scan;
                stats.open_calls_targeted += tgt;
            }
            AnswerOutcome::Missing => {
                stats.missing += 1;
                let (scan, tgt) = open_cost_for_fact(
                    &forgotten_conv,
                    &nodes,
                    root_id,
                    current.leaf,
                    current.value,
                );
                stats.open_calls_no_index += scan;
                stats.open_calls_targeted += tgt;
            }
        }
    }

    stats
}

fn avg_stats(
    conv: &Conversation,
    regime: Regime,
    variant: Variant,
) -> (f64, f64, f64, f64, EvalStats) {
    let trials = match regime {
        Regime::Retain { .. } => SIM_SEEDS,
        Regime::EdgeFallback | Regime::LosslessOracle => 1,
    };
    let mut sum_right = 0usize;
    let mut sum_outdated = 0usize;
    let mut sum_missing = 0usize;
    let mut sum_prose_conflicts = 0usize;
    let mut sum_open_scan = 0usize;
    let mut sum_open_tgt = 0usize;
    let mut sample = EvalStats::default();
    for seed in 0..trials {
        let s = evaluate(conv, regime, variant, seed as u64);
        sum_right += s.right;
        sum_outdated += s.outdated;
        sum_missing += s.missing;
        sum_prose_conflicts += s.prose_conflicts;
        sum_open_scan += s.open_calls_no_index;
        sum_open_tgt += s.open_calls_targeted;
        if seed == 0 {
            sample = s;
        }
    }
    let t = trials as f64;
    sample.open_calls_no_index = (sum_open_scan as f64 / t).round() as usize;
    sample.open_calls_targeted = (sum_open_tgt as f64 / t).round() as usize;
    (
        sum_right as f64 / t,
        sum_outdated as f64 / t,
        sum_missing as f64 / t,
        sum_prose_conflicts as f64 / t,
        sample,
    )
}

#[test]
fn edge_fallback_matches_summary_rs_constants_and_drops_middle() {
    let conv = build_conversation(FAN, 1);
    assert_eq!(CHUNK, 72_000);
    assert_eq!(FAN, 4);
    assert_eq!(EDGE, 1_500);

    let s = evaluate(&conv, Regime::EdgeFallback, Variant::BaselineTree, 0);
    // Leaf 0 head has 3 facts (`invoice_deposit`, `kickoff_date`, `contract_id`);
    // all middle/tail facts and both corrections are dropped by `slice_edges`.
    assert_eq!(s.right, 3);
    assert_eq!(s.outdated, 0);
    assert_eq!(s.missing, 9);
    assert_eq!(s.forgotten_leaked, 0);
    assert_eq!(s.top_summary_chars, EDGE * 2 + FALLBACK_SEP.chars().count());

    // Direct open recovery on leaf 0 confirms `open` returns full text when paged at 8,000 chars.
    let body = open_leaf_text(&conv, 0);
    let pages = body.chars().count().div_ceil(PAGE_CHARS);
    assert!(pages >= 8, "68k-char leaf should require >= 8 open pages");
    assert!(body.contains("KRW 48,500,000"));
    assert!(body.contains("ACCT-7731-K"));

    // Forgetting turn 3 removes `passport_ref` from `open sum:<leaf>` as well.
    let mut forgotten = conv.clone();
    for m in &mut forgotten.messages {
        if m.uid == "t3-m1" {
            m.forgotten = true;
        }
    }
    assert!(!open_leaf_text(&forgotten, 0).contains("P8841209"));

    // Verify demand-driven paged traversal stops as soon as an internal page holds the target:
    // - 4-leaf `edge-fallback`: `ACCT-7731-K` is missing from root text but appears on root page 0 -> (1, 1).
    let (nodes4, root4) = build_tree(&conv, Regime::EdgeFallback, Variant::BaselineTree, 0, None);
    assert_eq!(
        open_cost_for_fact(&conv, &nodes4, root4, 0, "ACCT-7731-K"),
        (1, 1)
    );

    // - 16-leaf `edge-fallback`:
    //   - `ACCT-7731-K` is recovered on page 0 of child 0 -> (2, 2);
    //   - a leaf-0 page-0 target absent from internal summaries takes (3, 3) (root p0 -> child 0 p0 -> leaf 0 p0);
    //   - root response exceeds PAGE_CHARS (8,000) so child 3 requires a second page.
    let mut conv16 = build_conversation(FAN * FAN, 2);
    let (nodes16, root16) = build_tree(
        &conv16,
        Regime::EdgeFallback,
        Variant::BaselineTree,
        0,
        None,
    );
    let (root_body, root_markers) = open_internal_text(&nodes16, root16);
    assert!(
        root_body.chars().count() > PAGE_CHARS,
        "16-leaf fallback root must span multiple open pages: {}",
        root_body.chars().count()
    );
    assert!(
        root_markers[3].1 > PAGE_CHARS,
        "fourth child ref must lie past page 0: {}",
        root_markers[3].1
    );
    assert_eq!(
        open_cost_for_fact(&conv16, &nodes16, root16, 0, "ACCT-7731-K"),
        (2, 2)
    );
    // Insert a synthetic token at offset ~2,000 of leaf 0 (past EDGE=1,500, inside page 0 < 8,000).
    let leaf0_msg = conv16.leaf_messages[0][0];
    conv16.messages[leaf0_msg]
        .content
        .insert_str(2_000, "LEAF0-PAGE0-ONLY");
    assert_eq!(
        open_cost_for_fact(&conv16, &nodes16, root16, 0, "LEAF0-PAGE0-ONLY"),
        (3, 3)
    );
    let (_, tgt_leaf15) = open_cost_for_fact(&conv16, &nodes16, root16, 15, "2026-04-17");
    let leaf15_pages = (char_pos_of(&open_leaf_text(&conv16, 15), "2026-04-17") / PAGE_CHARS) + 1;
    assert_eq!(tgt_leaf15, 2 + 2 + leaf15_pages);
}

#[test]
fn two_and_three_level_baseline_vs_carried_variants() {
    let regimes = [
        Regime::EdgeFallback,
        Regime::Retain { pct: 35 },
        Regime::Retain { pct: 55 },
        Regime::Retain { pct: 80 },
        Regime::LosslessOracle,
    ];
    let variants = [
        Variant::BaselineTree,
        Variant::CarriedKeyed,
        Variant::CarriedUnkeyedNaive,
        Variant::CarriedNoProvenanceForget,
    ];

    println!(
        "| Depth (leaves) | Regime | Variant | Right/12 | Outdated/12 | Missing/12 | Stale in prose | Forgotten leaked | Summary chars | Carried chars | Total chars (~tok) | open scan | open targeted |"
    );
    println!(
        "| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    );

    for (levels, leaf_count, top_depth) in [(2usize, FAN, 1usize), (3usize, FAN * FAN, 2usize)] {
        let conv = build_conversation(leaf_count, top_depth);
        let raw_chars: usize = conv
            .messages
            .iter()
            .map(|m| m.content.chars().count())
            .sum();
        println!(
            "FIXTURE levels={levels} depth={top_depth} leaves={leaf_count} raw_chars={raw_chars} noise_metrics={}",
            conv.noise_count
        );

        for regime in regimes {
            for variant in variants {
                let (right, outdated, missing, stale_prose, sample) =
                    avg_stats(&conv, regime, variant);
                println!(
                    "| {levels} ({leaf_count}) | {} | {} | {right:.1} | {outdated:.1} | {missing:.1} | {stale_prose:.1} | {}/{} | {} | {} | {} ({}) | {} | {} |",
                    regime.name(),
                    variant.name(),
                    sample.forgotten_leaked,
                    sample.forgotten_checks,
                    sample.top_summary_chars,
                    sample.carried_chars,
                    sample.total_input_chars,
                    est_tokens(sample.total_input_chars),
                    sample.open_calls_no_index,
                    sample.open_calls_targeted,
                );

                match variant {
                    Variant::CarriedKeyed => {
                        assert_eq!(right, 12.0, "carried-keyed must answer all 12 live items");
                        assert_eq!(
                            outdated, 0.0,
                            "subject_key reconciliation removes stale values"
                        );
                        assert_eq!(missing, 0.0);
                        assert_eq!(
                            sample.forgotten_leaked, 0,
                            "provenance withdrawal removes forgotten value"
                        );
                        assert!(
                            sample.carried_chars <= CARRIED_KEYED_MAX_CHARS,
                            "bounded carried list exceeded {CARRIED_KEYED_MAX_CHARS} chars: {}",
                            sample.carried_chars
                        );
                        // Verifying every answered fact directly via `msg:<uid>` costs 1 call each.
                        assert_eq!(sample.open_calls_targeted, 12);
                    }
                    Variant::CarriedUnkeyedNaive => {
                        assert!(
                            outdated >= 2.0,
                            "unkeyed carry retains both old and new values on both corrections"
                        );
                        assert_eq!(sample.forgotten_leaked, 0);
                        if levels == 3 {
                            assert!(
                                sample.carried_chars > AIM,
                                "naive unbounded carry at 3 levels should exceed AIM={AIM}: {}",
                                sample.carried_chars
                            );
                        }
                    }
                    Variant::CarriedNoProvenanceForget => {
                        assert_eq!(
                            sample.forgotten_leaked, 1,
                            "negative control without per-entry provenance must leak forgotten value"
                        );
                    }
                    Variant::BaselineTree => {
                        assert_eq!(sample.forgotten_leaked, 0);
                        if regime == Regime::LosslessOracle {
                            assert_eq!(right, 12.0);
                            assert_eq!(missing, 0.0);
                            assert_eq!(sample.open_calls_targeted, 0);
                        }
                    }
                }
            }
        }
    }
}
