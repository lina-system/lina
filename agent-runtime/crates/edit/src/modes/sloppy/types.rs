//! Internal IR shared by `parse.rs` and `apply.rs`. Every offset is a byte
//! index into the UTF-8 text it was computed against.

use crate::error::EditError;

/// One `*** Edit File: path` target plus its compiled op stream (`«`/`»`
/// lines).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SloppySection {
	pub path:     String,
	pub body:     String,
	pub warnings: Vec<String>,
}

/// One stray sloppy payload region located inside plain prose (UTF-16 offsets
/// because JS slices with them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineSloppyRegion {
	pub start:   usize,
	pub end:     usize,
	pub payload: String,
}

/// Internal op-stream alphabet; the taught surface is the line-header format.
pub mod markers {
	pub const OPEN: &str = "«";
	pub const PUT: &str = "»";
	pub const SELECT_OPEN: &str = "⟪";
	pub const SELECT_CLOSE: &str = "⟫";
	pub const GAP: &str = "…";
	pub const SELECT_DIVIDER: &str = "│";
	pub const ADD: &str = "＋";
	pub const REMOVE: &str = "－";
}

pub const MAX_CANDIDATES: usize = 200;
pub const MAX_COMBINATIONS: usize = 20_000;
pub const PARSE_FAILURE_NOTICE: &str =
	"No operations were applied — the payload did not parse; re-send the full corrected payload.";
pub const PARTIAL_NOTICE: &str = "Rejected the operations below; the payload's other operations \
                                  were applied. Re-send only the rejected operations — the \
                                  applied ones are already in place.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperationRewrite {
	Explicit {
		text: String,
	},
	/// Literal LF-terminated lines inserted beside the matched source line.
	Insert {
		text: String,
		at:   Placement,
	},
	Inline {
		replacements: Vec<String>,
	},
	/// Plans no edit itself; a following [`Self::Paste`] moves the block.
	Cut,
	/// Removes the source cut's lines and inserts them beside this match.
	Paste {
		cut: usize,
		at:  Placement,
	},
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
	Before,
	After,
}

impl Placement {
	pub const fn header(self) -> &'static str {
		match self {
			Self::Before => "*** Insert Before",
			Self::After => "*** Insert After",
		}
	}

	pub const fn paste_header(self) -> &'static str {
		match self {
			Self::Before => "*** Paste Before",
			Self::After => "*** Paste After",
		}
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
	pub block:               bool,
	pub pattern_text:        String,
	pub source_pattern_text: String,
	pub rewrite:             OperationRewrite,
	pub all:                 bool,
	/// Pattern-only deletion justified only when another op re-emits the block.
	pub assumed_deletion:    bool,
	/// Marker-less op read as desired text; a no-op means it already holds.
	pub desired_state:       bool,
	pub recovery_note:       Option<String>,
	pub whitespace_matched:  bool,
}

impl Operation {
	pub(super) fn new(
		pattern_text: impl Into<String>,
		source_pattern_text: impl Into<String>,
		rewrite: OperationRewrite,
		all: bool,
		block: bool,
	) -> Self {
		Self {
			block,
			pattern_text: pattern_text.into(),
			source_pattern_text: source_pattern_text.into(),
			rewrite,
			all,
			assumed_deletion: false,
			desired_state: false,
			recovery_note: None,
			whitespace_matched: false,
		}
	}

	pub(super) fn with_note(mut self, note: Option<String>) -> Self {
		self.recovery_note = note;
		self
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatternToken {
	Literal { text: String, normalized: String },
	Gap { capture_index: usize, line_bounded: bool, block: Option<BlockGap> },
}

/// Authored indentation around a block-range `…` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockGap {
	pub opener_indent: usize,
	pub closer_indent: usize,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct LiteralFallback {
	pub normalized:      String,
	pub selection_start: usize,
	pub selection_end:   usize,
	pub insertion:       bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionPair {
	pub start:           usize,
	pub end:             usize,
	pub capture_indices: Vec<usize>,
	pub line_insertion:  bool,
	pub gap_only:        bool,
}

/// Open-ended `…` edges dropped from the pattern; matching `…` on the same
/// edge of `*** Replace` re-emits nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EdgeGaps {
	pub leading:  bool,
	pub trailing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPattern {
	pub tokens:                   Vec<PatternToken>,
	pub edge_gaps:                EdgeGaps,
	pub selection_start:          usize,
	pub selection_end:            usize,
	pub insertion:                bool,
	pub line_insertion:           bool,
	pub selected_capture_indices: Vec<usize>,
	pub selection_ranges:         Vec<(usize, usize)>,
	pub selection_pairs:          Vec<SelectionPair>,
	pub literal_fallback:         Option<LiteralFallback>,
}

/// Normalized text with per-normalized-byte source byte bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedText {
	pub text:   String,
	pub starts: Vec<usize>,
	pub ends:   Vec<usize>,
}

impl NormalizedText {
	pub(super) fn start_at(&self, offset: usize, fallback: usize) -> usize {
		self.starts.get(offset).copied().unwrap_or(fallback)
	}

	pub(super) fn end_at(&self, offset: usize, fallback: usize) -> usize {
		if offset == 0 {
			0
		} else {
			self.ends.get(offset - 1).copied().unwrap_or(fallback)
		}
	}

	pub(super) fn index_at(&self, raw_offset: usize) -> usize {
		self.starts.partition_point(|&offset| offset < raw_offset)
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Occurrence {
	pub start:             usize,
	pub end:               usize,
	pub distance:          usize,
	pub punctuation_edits: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
	pub start:           usize,
	pub end:             usize,
	pub match_start:     usize,
	pub match_end:       usize,
	pub captures:        Vec<String>,
	pub selection_spans: Vec<(usize, usize)>,
	pub tuple:           Vec<usize>,
	/// Matched via literal fallback: `…` matched verbatim, so replace `…` is
	/// too.
	pub literal_gaps:    bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateResult {
	pub candidates: Vec<Candidate>,
	pub overflow:   bool,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct PlannedEdit {
	pub start:            usize,
	pub end:              usize,
	pub replacement:      String,
	pub operation_number: usize,
}

pub(super) fn line_start(text: &str, offset: usize) -> usize {
	text[..offset].rfind('\n').map_or(0, |at| at + 1)
}

pub(super) fn line_end(text: &str, offset: usize) -> usize {
	text[offset..]
		.find('\n')
		.map_or(text.len(), |at| offset + at)
}

pub(super) fn is_hws(text: &str) -> bool {
	text.bytes().all(|byte| matches!(byte, b' ' | b'\t'))
}

pub(super) fn indent_width(line: &str) -> usize {
	line.len() - line.trim_start_matches([' ', '\t']).len()
}

pub(super) fn json_str(value: &str) -> String {
	serde_json::to_string(value).expect("string serializes")
}

pub(super) fn unquote_json(value: &str, label: &str) -> Result<String, EditError> {
	serde_json::from_str(value).map_err(|err| EditError::parse(format!("Invalid {label}: {err}")))
}

pub(super) fn strip_select_markers(text: &str) -> String {
	text
		.replace(markers::SELECT_OPEN, "")
		.replace(markers::SELECT_CLOSE, "")
}

pub(super) fn push_note(target: &mut Option<String>, note: String) {
	*target = Some(match target.take() {
		Some(prior) => format!("{note}\n{prior}"),
		None => note,
	});
}
