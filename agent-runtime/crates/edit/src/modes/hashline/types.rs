//! Pure data types shared across the hashline modules.

pub use crate::store::Clipboard;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Anchor {
	pub line: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cursor {
	Bof,
	Eof,
	BeforeAnchor(Anchor),
	AfterAnchor(Anchor),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedRange {
	pub start: Anchor,
	pub end:   Anchor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteTarget {
	Gap { cursor: Cursor },
	Span { range: ParsedRange },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockMode {
	InsertAfter,
	Cut,
	PasteAfter,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
	Insert {
		cursor:      Cursor,
		text:        String,
		line_num:    u32,
		index:       u32,
		replacement: bool,
		block_start: Option<u32>,
	},
	Delete {
		anchor:        Anchor,
		line_num:      u32,
		index:         u32,
		old_assertion: Option<String>,
	},
	Cut {
		range:    ParsedRange,
		register: Option<String>,
		line_num: u32,
		index:    u32,
	},
	Paste {
		at:          PasteTarget,
		register:    Option<String>,
		line_num:    u32,
		index:       u32,
		block_start: Option<u32>,
	},
	Block {
		anchor:   Anchor,
		payloads: Vec<String>,
		mode:     Option<BlockMode>,
		register: Option<String>,
		line_num: u32,
		index:    u32,
	},
}

impl Edit {
	pub const fn line_num(&self) -> u32 {
		match self {
			Self::Insert { line_num, .. }
			| Self::Delete { line_num, .. }
			| Self::Cut { line_num, .. }
			| Self::Paste { line_num, .. }
			| Self::Block { line_num, .. } => *line_num,
		}
	}

	pub const fn index(&self) -> u32 {
		match self {
			Self::Insert { index, .. }
			| Self::Delete { index, .. }
			| Self::Cut { index, .. }
			| Self::Paste { index, .. }
			| Self::Block { index, .. } => *index,
		}
	}

	pub(crate) const fn set_index(&mut self, value: u32) {
		if let Self::Insert { index, .. } | Self::Delete { index, .. } = self {
			*index = value;
		}
	}

	pub(crate) const fn is_anchor_scoped(&self) -> bool {
		match self {
			Self::Delete { .. }
			| Self::Cut { .. }
			| Self::Block { .. }
			| Self::Paste { at: PasteTarget::Span { .. }, .. } => true,
			Self::Paste { at: PasteTarget::Gap { cursor }, .. } | Self::Insert { cursor, .. } => {
				matches!(cursor, Cursor::BeforeAnchor(_) | Cursor::AfterAnchor(_))
			},
		}
	}

	pub(crate) fn push_anchors(&self, out: &mut Vec<u32>) {
		match self {
			Self::Delete { anchor, .. } | Self::Block { anchor, .. } => out.push(anchor.line),
			Self::Cut { range, .. } | Self::Paste { at: PasteTarget::Span { range }, .. } => {
				out.extend(range.start.line..=range.end.line);
			},
			Self::Paste { at: PasteTarget::Gap { cursor }, .. } | Self::Insert { cursor, .. } => {
				if let Cursor::BeforeAnchor(a) | Cursor::AfterAnchor(a) = cursor {
					out.push(a.line);
				}
			},
		}
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOp {
	Rem,
	Move { dest: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockOpKind {
	Replace,
	InsertAfter,
	Cut,
	PasteAfter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockResolution {
	pub anchor_line: u32,
	pub start:       u32,
	pub end:         u32,
	pub op:          BlockOpKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockSpan {
	pub start: u32,
	pub end:   u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyResult {
	pub text:               String,
	pub first_changed_line: Option<u32>,
	pub warnings:           Vec<String>,
	pub block_resolutions:  Vec<BlockResolution>,
}
