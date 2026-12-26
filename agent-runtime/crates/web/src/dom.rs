//! Zero-copy HTML5-compatible preorder arena parser.
//!
//! Text slices and already-lowercase names/attributes borrow directly from the
//! input `&str`. Only entity-decoded text, uppercased tag/attribute names,
//! CRLF-normalized slices, and text merged across comments spill into one
//! shared `decoded` buffer. All attributes live in one flat `Vec<Attr>`.

use std::{
	borrow::Cow,
	collections::{HashMap, HashSet},
	ops::Range,
};

/// Maximum open-tag depth before nesting is flattened.
pub const MAX_DEPTH: usize = 256;

const POOL_BIT: u32 = 1 << 31;
const OFFSET_MASK: u32 = POOL_BIT - 1;
const MAX_SOURCE: usize = POOL_BIT as usize;
const MAX_ENTITY_NAME: usize = 32;

/// Slice into either `Doc::source` (high bit clear) or `Doc::decoded` (high bit
/// set).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
	start: u32,
	end:   u32,
}

impl Span {
	const EMPTY: Self = Self { start: 0, end: 0 };

	const fn src(start: usize, end: usize) -> Self {
		Self { start: start as u32, end: end as u32 }
	}

	const fn pool(start: usize, end: usize) -> Self {
		Self { start: (start as u32) | POOL_BIT, end: end as u32 }
	}

	const fn is_empty(self) -> bool {
		(self.start & OFFSET_MASK) == self.end
	}

	const fn is_pool(self) -> bool {
		(self.start & POOL_BIT) != 0
	}
}

#[derive(Clone, Copy)]
struct Attr {
	name:  Span,
	value: Span,
}

#[derive(Clone, Copy)]
enum RawNode {
	Text(Span),
	Tag { name: Span, attrs_start: u32, attrs_end: u32, children_end: u32 },
}

/// Preorder HTML document arena.
pub struct Doc<'a> {
	source:  Cow<'a, str>,
	decoded: String,
	attrs:   Vec<Attr>,
	nodes:   Vec<RawNode>,
}

impl Default for Doc<'_> {
	fn default() -> Self {
		Self {
			source:  Cow::Borrowed(""),
			decoded: String::new(),
			attrs:   Vec::new(),
			nodes:   Vec::new(),
		}
	}
}

/// Borrowed view of one node in a [`Doc`].
#[derive(Clone, Copy)]
pub enum Node<'a> {
	/// Decoded character data.
	Text(&'a str),
	/// An HTML element with attributes and contiguous descendants range.
	Tag(Element<'a>),
}

/// Borrowed handle to one element in a [`Doc`].
#[derive(Clone, Copy)]
pub struct Element<'a> {
	doc:          &'a Doc<'a>,
	index:        u32,
	name:         Span,
	attrs_start:  u32,
	attrs_end:    u32,
	children_end: u32,
}

impl<'a> Element<'a> {
	/// Lowercase HTML tag name.
	#[inline]
	pub fn name(&self) -> &'a str {
		self.doc.resolve(self.name)
	}

	/// Arena index of this element.
	#[inline]
	pub const fn index(self) -> usize {
		self.index as usize
	}

	/// Contiguous preorder range of all descendants.
	#[inline]
	pub const fn children(self) -> Range<usize> {
		self.index as usize + 1..self.children_end as usize
	}

	/// Exclusive end index of this element's subtree.
	#[inline]
	pub const fn end(self) -> usize {
		self.children_end as usize
	}

	/// Attribute value by lowercase name, including empty values.
	#[inline]
	pub fn attr(&self, key: &str) -> Option<&'a str> {
		let attrs = &self.doc.attrs[self.attrs_start as usize..self.attrs_end as usize];
		for attr in attrs {
			if self.doc.resolve(attr.name) == key {
				return Some(self.doc.resolve(attr.value));
			}
		}
		None
	}

	/// Whether an attribute is present, regardless of its value.
	#[inline]
	pub fn has_attr(&self, key: &str) -> bool {
		let attrs = &self.doc.attrs[self.attrs_start as usize..self.attrs_end as usize];
		attrs.iter().any(|attr| self.doc.resolve(attr.name) == key)
	}

	/// Whether this element has any attributes.
	#[inline]
	pub const fn has_attrs(self) -> bool {
		self.attrs_start != self.attrs_end
	}

	/// Iterate `(name, value)` attributes in source order.
	#[inline]
	pub fn attrs(self) -> impl Iterator<Item = (&'a str, &'a str)> {
		let doc = self.doc;
		doc.attrs[self.attrs_start as usize..self.attrs_end as usize]
			.iter()
			.map(move |attr| (doc.resolve(attr.name), doc.resolve(attr.value)))
	}
}

impl Doc<'_> {
	/// Number of nodes in preorder.
	#[inline]
	pub const fn len(&self) -> usize {
		self.nodes.len()
	}

	/// Whether the document has no nodes.
	#[inline]
	pub const fn is_empty(&self) -> bool {
		self.nodes.is_empty()
	}

	/// Byte length of the underlying HTML source.
	#[inline]
	pub fn source_len(&self) -> usize {
		self.source.len()
	}

	#[inline]
	fn resolve(&self, span: Span) -> &str {
		if span.is_pool() {
			&self.decoded[(span.start & OFFSET_MASK) as usize..span.end as usize]
		} else {
			&self.source[span.start as usize..span.end as usize]
		}
	}

	/// Borrow node at `index`, panicking if out of bounds.
	#[inline]
	pub fn node(&self, index: usize) -> Node<'_> {
		match self.nodes[index] {
			RawNode::Text(span) => Node::Text(self.resolve(span)),
			RawNode::Tag { name, attrs_start, attrs_end, children_end } => Node::Tag(Element {
				doc: self,
				index: index as u32,
				name,
				attrs_start,
				attrs_end,
				children_end,
			}),
		}
	}

	/// Borrow node at `index` if in bounds.
	#[inline]
	pub fn get(&self, index: usize) -> Option<Node<'_>> {
		(index < self.nodes.len()).then(|| self.node(index))
	}

	/// Borrow element at `index` if it is a tag.
	#[inline]
	pub fn tag(&self, index: usize) -> Option<Element<'_>> {
		match *self.nodes.get(index)? {
			RawNode::Tag { name, attrs_start, attrs_end, children_end } => Some(Element {
				doc: self,
				index: index as u32,
				name,
				attrs_start,
				attrs_end,
				children_end,
			}),
			RawNode::Text(_) => None,
		}
	}

	/// Borrow text at `index` if it is a text node.
	#[inline]
	pub fn text(&self, index: usize) -> Option<&str> {
		match *self.nodes.get(index)? {
			RawNode::Text(span) => Some(self.resolve(span)),
			RawNode::Tag { .. } => None,
		}
	}

	/// Exclusive end index of node `index` (skipping all descendants for tags).
	#[inline]
	pub fn end(&self, index: usize) -> usize {
		match self.nodes[index] {
			RawNode::Text(_) => index + 1,
			RawNode::Tag { children_end, .. } => children_end as usize,
		}
	}

	/// Iterate over all nodes in preorder.
	#[inline]
	pub fn iter(&self) -> impl Iterator<Item = Node<'_>> {
		self.iter_range(0..self.nodes.len())
	}

	/// Iterate over nodes in `range` in preorder.
	#[inline]
	pub fn iter_range(&self, range: Range<usize>) -> impl Iterator<Item = Node<'_>> {
		let end = range.end.min(self.nodes.len());
		(range.start..end).map(|i| self.node(i))
	}

	/// Whether node `index` is a text node.
	#[inline]
	pub fn is_text(&self, index: usize) -> bool {
		matches!(self.nodes[index], RawNode::Text(_))
	}

	/// True if `range` holds a single text node; returns its slice.
	#[inline]
	pub fn single_text(&self, range: Range<usize>) -> Option<&str> {
		if range.len() == 1 {
			self.text(range.start)
		} else {
			None
		}
	}
}

impl<'a> IntoIterator for &'a Doc<'a> {
	type IntoIter = std::iter::Map<Range<usize>, Box<dyn FnMut(usize) -> Node<'a> + 'a>>;
	type Item = Node<'a>;

	fn into_iter(self) -> Self::IntoIter {
		let doc = self;
		(0..self.nodes.len()).map(Box::new(move |i| doc.node(i)))
	}
}

/// Fast zero-alloc ASCII case-insensitive substring check.
#[inline]
pub(crate) fn contains_ascii_icase(haystack: &str, needle_lower: &str) -> bool {
	let h = haystack.as_bytes();
	let n = needle_lower.as_bytes();
	if n.is_empty() {
		return true;
	}
	if n.len() > h.len() {
		return false;
	}
	let first = n[0];
	let first_up = first.to_ascii_uppercase();
	let mut i = 0;
	let limit = h.len() - n.len() + 1;
	while i < limit {
		let off = if first == first_up {
			memchr::memchr(first, &h[i..limit])
		} else {
			memchr::memchr2(first, first_up, &h[i..limit])
		};
		let Some(pos) = off else { return false };
		let at = i + pos;
		if h[at..at + n.len()].eq_ignore_ascii_case(n) {
			return true;
		}
		i = at + 1;
	}
	false
}

/// Fast zero-alloc check whether `haystack`, with ASCII whitespace ignored,
/// contains lowercase ASCII `needle_nospace_lower`.
pub(crate) fn contains_nospace_ascii_icase(haystack: &str, needle_nospace_lower: &str) -> bool {
	let h = haystack.as_bytes();
	let n = needle_nospace_lower.as_bytes();
	if n.is_empty() {
		return true;
	}
	let first = n[0];
	let first_up = first.to_ascii_uppercase();
	let mut i = 0;
	while i < h.len() {
		let off = if first == first_up {
			memchr::memchr(first, &h[i..])
		} else {
			memchr::memchr2(first, first_up, &h[i..])
		};
		let Some(pos) = off else { return false };
		let start = i + pos;
		let mut hi = start + 1;
		let mut ni = 1;
		while ni < n.len() && hi < h.len() {
			let b = h[hi];
			if b.is_ascii_whitespace() {
				hi += 1;
				continue;
			}
			if b.to_ascii_lowercase() != n[ni] {
				break;
			}
			hi += 1;
			ni += 1;
		}
		if ni == n.len() {
			return true;
		}
		i = start + 1;
	}
	false
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RawKind {
	ScriptData,
	Rawtext,
	Rcdata,
	Plaintext,
}

const OPEN_BUCKETS: usize = 11;
const NO_BUCKET: u8 = u8::MAX;

#[inline]
fn open_bucket(name: &str) -> u8 {
	match name {
		"p" => 0,
		"h1" | "h2" | "h3" | "h4" | "h5" | "h6" => 1,
		"li" | "lh" => 2,
		"dt" | "dd" => 3,
		"td" | "th" => 4,
		"tr" => 5,
		"caption" | "colgroup" => 6,
		"option" => 7,
		"select" => 8,
		"head" => 9,
		"thead" | "tbody" | "tfoot" => 10,
		_ => NO_BUCKET,
	}
}

struct Parser<'s> {
	source:        &'s str,
	bytes:         &'s [u8],
	decoded:       String,
	attrs:         Vec<Attr>,
	nodes:         Vec<RawNode>,
	open:          Vec<(usize, u8)>,
	open_counts:   [u16; OPEN_BUCKETS],
	open_mask:     u16,
	last_was_text: bool,
	suspense_open: Vec<(usize, Option<usize>)>,
	suspense:      Vec<Range<usize>>,
}

impl<'s> Parser<'s> {
	fn new(source: &'s str) -> Self {
		// Rough estimate: ~1 node per 32 bytes keeps reallocs to ~0-1 on typical
		// HTML.
		let est_nodes = (source.len() / 32).clamp(16, 65_536);
		let est_attrs = est_nodes;
		Self {
			source,
			bytes: source.as_bytes(),
			decoded: String::new(),
			attrs: Vec::with_capacity(est_attrs),
			nodes: Vec::with_capacity(est_nodes),
			open: Vec::with_capacity(32),
			open_counts: [0; OPEN_BUCKETS],
			open_mask: 0,
			last_was_text: false,
			suspense_open: Vec::new(),
			suspense: Vec::new(),
		}
	}

	#[inline]
	fn resolve(&self, span: Span) -> &str {
		if span.is_pool() {
			&self.decoded[(span.start & OFFSET_MASK) as usize..span.end as usize]
		} else {
			&self.source[span.start as usize..span.end as usize]
		}
	}

	fn lower_span(&mut self, start: usize, end: usize) -> Span {
		let slice = &self.bytes[start..end];
		if slice.iter().any(u8::is_ascii_uppercase) {
			let pool_start = self.decoded.len();
			for &b in slice {
				self.decoded.push(b.to_ascii_lowercase() as char);
			}
			Span::pool(pool_start, self.decoded.len())
		} else {
			Span::src(start, end)
		}
	}

	/// Decode HTML5 character references and normalize CRLF/CR/NUL into
	/// `decoded`, returning a zero-copy source `Span` when no transformation is
	/// needed.
	fn decode_span(
		&mut self,
		start: usize,
		end: usize,
		decode_entities: bool,
		in_attr: bool,
		nul_to_fffd: bool,
	) -> Span {
		if start == end {
			return Span::EMPTY;
		}
		let raw = &self.bytes[start..end];
		let needs_work = if decode_entities {
			memchr::memchr3(b'&', b'\r', 0, raw).is_some()
		} else {
			memchr::memchr2(b'\r', 0, raw).is_some()
		};
		if !needs_work {
			return Span::src(start, end);
		}
		let pool_start = self.decoded.len();
		self.decode_into_pool(start, end, decode_entities, in_attr, nul_to_fffd);
		Span::pool(pool_start, self.decoded.len())
	}

	fn decode_into_pool(
		&mut self,
		start: usize,
		end: usize,
		decode_entities: bool,
		in_attr: bool,
		nul_to_fffd: bool,
	) {
		let bytes = self.bytes;
		let mut i = start;
		while i < end {
			let next = if decode_entities {
				memchr::memchr3(b'&', b'\r', 0, &bytes[i..end])
			} else {
				memchr::memchr2(b'\r', 0, &bytes[i..end])
			};
			let Some(off) = next else {
				self.decoded.push_str(&self.source[i..end]);
				break;
			};
			let at = i + off;
			if at > i {
				self.decoded.push_str(&self.source[i..at]);
			}
			match bytes[at] {
				b'\r' => {
					self.decoded.push('\n');
					i = if at + 1 < end && bytes[at + 1] == b'\n' {
						at + 2
					} else {
						at + 1
					};
				},
				0 => {
					// HTML5 drops NUL in normal text data (html5ever
					// NullCharacterToken ignored) and replaces it with U+FFFD in
					// attributes and raw/RCDATA/script states.
					if nul_to_fffd {
						self.decoded.push('\u{FFFD}');
					}
					i = at + 1;
				},
				b'&' => {
					if let Some((consumed, c1, c2)) = parse_char_ref(&self.source[at..end], in_attr) {
						self.decoded.push(c1);
						if let Some(c2) = c2 {
							self.decoded.push(c2);
						}
						i = at + consumed;
					} else {
						self.decoded.push('&');
						i = at + 1;
					}
				},
				_ => unreachable!(),
			}
		}
	}

	fn push_text(&mut self, start: usize, end: usize, decode_entities: bool, nul_to_fffd: bool) {
		if start >= end {
			return;
		}
		if self.last_was_text
			&& let Some(RawNode::Text(prev)) = self.nodes.last_mut()
		{
			let raw = &self.bytes[start..end];
			let clean = if decode_entities {
				memchr::memchr3(b'&', b'\r', 0, raw).is_none()
			} else {
				memchr::memchr2(b'\r', 0, raw).is_none()
			};
			if !prev.is_pool() && clean && prev.end as usize == start {
				prev.end = end as u32;
				return;
			}
			let old = *prev;
			let pool_start = if old.is_pool() && old.end as usize == self.decoded.len() {
				(old.start & OFFSET_MASK) as usize
			} else {
				let pool_start = self.decoded.len();
				let s = if old.is_pool() {
					self.decoded[(old.start & OFFSET_MASK) as usize..old.end as usize].to_owned()
				} else {
					self.source[old.start as usize..old.end as usize].to_owned()
				};
				self.decoded.push_str(&s);
				pool_start
			};
			if clean {
				self.decoded.push_str(&self.source[start..end]);
			} else {
				self.decode_into_pool(start, end, decode_entities, false, nul_to_fffd);
			}
			if let Some(RawNode::Text(last)) = self.nodes.last_mut() {
				*last = Span::pool(pool_start, self.decoded.len());
			}
			return;
		}
		let span = self.decode_span(start, end, decode_entities, false, nul_to_fffd);
		if !span.is_empty() {
			self.nodes.push(RawNode::Text(span));
			self.last_was_text = true;
		}
	}

	fn close(&mut self, index: usize) {
		self.last_was_text = false;
		let end = self.nodes.len() as u32;
		for (i, bucket) in self.open.drain(index..) {
			if bucket != NO_BUCKET {
				let c = &mut self.open_counts[bucket as usize];
				*c -= 1;
				if *c == 0 {
					self.open_mask &= !(1 << bucket);
				}
			}
			if let RawNode::Tag { children_end, .. } = &mut self.nodes[i] {
				*children_end = end;
			}
		}
	}

	fn find_open(&self, match_mask: u16, scope: &[&str]) -> Option<usize> {
		if (self.open_mask & match_mask) == 0 {
			return None;
		}
		for (i, &(node_idx, bucket)) in self.open.iter().enumerate().rev() {
			if bucket != NO_BUCKET && (match_mask & (1 << bucket)) != 0 {
				return Some(i);
			}
			if !scope.is_empty() {
				let RawNode::Tag { name, .. } = self.nodes[node_idx] else {
					unreachable!()
				};
				if scope.contains(&self.resolve(name)) {
					break;
				}
			}
		}
		None
	}

	fn comment(&mut self, start: usize, end: usize) {
		let text = &self.source[start..end];
		let parent = self.open.last().map(|&(idx, _)| idx);
		if text == "/$" {
			if let Some((b_start, opened)) = self.suspense_open.pop()
				&& opened == parent
			{
				self.suspense.push(b_start..self.nodes.len());
			}
		} else if text.starts_with('$') {
			self.suspense_open.push((self.nodes.len(), parent));
		}
	}

	fn start_tag(
		&mut self,
		name_span: Span,
		attrs_start: u32,
		attrs_end: u32,
		self_closing: bool,
	) -> Option<RawKind> {
		self.last_was_text = false;
		let (bucket, implicit, void_tag, raw) = {
			let name = self.resolve(name_span);
			let bucket = open_bucket(name);
			let implicit: Option<(u16, &[&str])> = match name {
				"li" | "lh" => Some((1 << 2, &["ul", "ol", "dir", "menu"])),
				"dt" | "dd" => Some((1 << 3, &["dl", "dlc"])),
				"thead" | "tbody" | "tfoot" | "colgroup" | "caption" => {
					Some(((1 << 4) | (1 << 5) | (1 << 6) | (1 << 10), &["table"]))
				},
				"tr" => Some(((1 << 4) | (1 << 5) | (1 << 6), &["table"])),
				"th" | "td" => Some((1 << 4, &["tr", "table"])),
				"option" => Some((1 << 7, &["select"])),
				"select" | "input" | "button" | "textarea" | "form" | "script" => Some((1 << 8, &[])),
				"body" => Some((1 << 9, &["html"])),
				"h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
					Some(((1 << 0) | (1 << 1), &["table", "li", "td", "th"]))
				},
				"p" | "hr" | "div" | "center" | "table" | "dl" | "dlc" | "ol" | "ul" | "menu"
				| "dir" | "pre" | "blockquote" | "bq" => Some((1 << 0, &["table", "li", "td", "th"])),
				_ => None,
			};
			let void_tag = self_closing
				|| matches!(
					name,
					"area"
						| "base"
						| "basefont"
						| "bgsound"
						| "br"
						| "col"
						| "embed"
						| "frame"
						| "hr"
						| "hy"
						| "shy"
						| "tab"
						| "img"
						| "input"
						| "isindex"
						| "keygen"
						| "link"
						| "meta"
						| "param"
						| "source"
						| "track"
						| "wbr"
				);
			let raw = match name {
				"script" => Some(RawKind::ScriptData),
				"style" | "xmp" | "listing" => Some(RawKind::Rawtext),
				"plaintext" => Some(RawKind::Plaintext),
				"textarea" | "title" | "math" => Some(RawKind::Rcdata),
				_ => None,
			};
			(bucket, implicit, void_tag, raw)
		};
		if let Some((match_mask, scope)) = implicit {
			while let Some(i) = self.find_open(match_mask, scope) {
				self.close(i);
			}
		}
		let i = self.nodes.len();
		// Flatten past MAX_DEPTH; raw-text elements still open (depth grows by at
		// most 1).
		let void = void_tag || (raw.is_none() && self.open.len() >= MAX_DEPTH);
		self.nodes.push(RawNode::Tag {
			name: name_span,
			attrs_start,
			attrs_end,
			children_end: (i + 1) as u32,
		});
		if void {
			None
		} else {
			if bucket != NO_BUCKET {
				self.open_counts[bucket as usize] += 1;
				self.open_mask |= 1 << bucket;
			}
			self.open.push((i, bucket));
			raw
		}
	}

	fn parse(&mut self) {
		let bytes = self.bytes;
		let len = bytes.len();
		let mut i = 0;
		let mut raw_mode: Option<(RawKind, Span)> = None;

		while i < len {
			if let Some((kind, tag_span)) = raw_mode {
				if kind == RawKind::Plaintext {
					self.push_text(i, len, false, true);
					break;
				}
				let decode_ent = kind == RawKind::Rcdata;
				let mut p = i;
				let mut closed = None;
				if kind == RawKind::ScriptData {
					#[derive(Clone, Copy, PartialEq, Eq)]
					enum ScriptState {
						Normal,
						Escaped,
						DoubleEscaped,
					}
					let mut state = ScriptState::Normal;
					while p < len {
						let at = if state == ScriptState::Normal {
							let Some(off) = memchr::memchr(b'<', &bytes[p..]) else {
								break;
							};
							p + off
						} else {
							let Some(off) = memchr::memchr2(b'<', b'-', &bytes[p..]) else {
								break;
							};
							p + off
						};
						if bytes[at] == b'-' {
							let mut q = at + 1;
							while q < len && bytes[q] == b'-' {
								q += 1;
							}
							if q - at >= 2 && q < len && bytes[q] == b'>' {
								state = ScriptState::Normal;
								p = q + 1;
							} else {
								p = q;
							}
							continue;
						}
						if state == ScriptState::Normal && bytes[at..].starts_with(b"<!--") {
							p = at + 4;
							if bytes[p..].starts_with(b"--") {
								let mut q = p + 2;
								while q < len && bytes[q] == b'-' {
									q += 1;
								}
								if q < len && bytes[q] == b'>' {
									p = q + 1;
								} else {
									state = ScriptState::Escaped;
									p = q;
								}
							} else {
								state = ScriptState::Escaped;
							}
							continue;
						}
						if state == ScriptState::Escaped
							&& at + 7 <= len
							&& bytes[at + 1..at + 7].eq_ignore_ascii_case(b"script")
							&& (at + 7 == len
								|| matches!(
									bytes[at + 7],
									b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/' | b'>'
								)) {
							state = ScriptState::DoubleEscaped;
							p = at + 7;
							continue;
						}
						if at + 8 <= len
							&& bytes[at + 1] == b'/'
							&& bytes[at + 2..at + 8].eq_ignore_ascii_case(b"script")
							&& (at + 8 == len
								|| matches!(
									bytes[at + 8],
									b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/' | b'>'
								)) {
							if state == ScriptState::DoubleEscaped {
								state = ScriptState::Escaped;
								p = at + 8;
								continue;
							}
							if let Some(next_i) = skip_tag_attrs(bytes, at + 8) {
								if at > i {
									self.push_text(i, at, false, true);
								}
								closed = Some(next_i);
							}
							break;
						}
						p = at + 1;
					}
				} else {
					let tag_name = self.resolve(tag_span).as_bytes();
					while p < len {
						let Some(off) = memchr::memchr(b'<', &bytes[p..]) else {
							break;
						};
						let lt = p + off;
						if lt + 2 < len && bytes[lt + 1] == b'/' {
							let after_slash = lt + 2;
							if after_slash + tag_name.len() <= len
								&& bytes[after_slash..after_slash + tag_name.len()]
									.eq_ignore_ascii_case(tag_name)
							{
								let after = after_slash + tag_name.len();
								if after == len {
									break;
								}
								if matches!(
									bytes[after],
									b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/' | b'>'
								) {
									if let Some(next_i) = skip_tag_attrs(bytes, after) {
										if lt > i {
											self.push_text(i, lt, decode_ent, true);
										}
										closed = Some(next_i);
									}
									break;
								}
							}
						}
						p = lt + 1;
					}
				}
				if let Some(next_i) = closed {
					let name = self.resolve(tag_span);
					let found = self
						.open
						.iter()
						.enumerate()
						.rev()
						.find_map(|(pos, &(idx, _))| {
							let RawNode::Tag { name: n, .. } = self.nodes[idx] else {
								return None;
							};
							(self.resolve(n) == name).then_some(pos)
						});
					if let Some(pos) = found {
						self.close(pos);
					}
					i = next_i;
					raw_mode = None;
				} else {
					self.push_text(i, len, decode_ent, true);
					break;
				}
				continue;
			}

			// Normal HTML data state: SIMD scan to next '<'.
			let Some(off) = memchr::memchr(b'<', &bytes[i..]) else {
				self.push_text(i, len, true, false);
				break;
			};
			let lt = i + off;
			if lt > i {
				self.push_text(i, lt, true, false);
			}
			if lt + 1 >= len {
				self.push_text(lt, len, true, false);
				break;
			}
			match bytes[lt + 1] {
				b'!' => {
					if bytes[lt + 2..].starts_with(b"--") {
						let c_start = lt + 4;
						if bytes[c_start..].starts_with(b">") {
							self.comment(c_start, c_start);
							i = c_start + 1;
						} else if bytes[c_start..].starts_with(b"->") {
							self.comment(c_start, c_start);
							i = c_start + 2;
						} else {
							let mut p = c_start;
							let (c_end, next_i) = loop {
								let Some(d) = memchr::memchr(b'-', &bytes[p..]) else {
									break (len, len);
								};
								let at = p + d;
								if at + 2 < len && bytes[at + 1] == b'-' && bytes[at + 2] == b'>' {
									break (at, at + 3);
								}
								if at + 3 < len
									&& bytes[at + 1] == b'-'
									&& bytes[at + 2] == b'!'
									&& bytes[at + 3] == b'>'
								{
									break (at, at + 4);
								}
								p = at + 1;
							};
							self.comment(c_start, c_end);
							i = next_i;
						}
					} else {
						// DOCTYPE or bogus comment: skip to '>'.
						i = memchr::memchr(b'>', &bytes[lt + 2..]).map_or(len, |g| lt + 2 + g + 1);
					}
				},
				b'?' => {
					i = memchr::memchr(b'>', &bytes[lt + 2..]).map_or(len, |g| lt + 2 + g + 1);
				},
				b'/' => {
					if lt + 2 >= len {
						self.push_text(lt, len, true, false);
						break;
					}
					if bytes[lt + 2].is_ascii_alphabetic() {
						let name_start = lt + 2;
						let mut p = name_start + 1;
						while p < len
							&& !matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/' | b'>')
						{
							p += 1;
						}
						let name_span = self.lower_span(name_start, p);
						if let Some(gt) = skip_tag_attrs(bytes, p) {
							let found = {
								let name = self.resolve(name_span);
								self
									.open
									.iter()
									.enumerate()
									.rev()
									.find_map(|(pos, &(idx, _))| {
										let RawNode::Tag { name: n, .. } = self.nodes[idx] else {
											return None;
										};
										(self.resolve(n) == name).then_some(pos)
									})
							};
							if let Some(pos) = found {
								self.close(pos);
							}
							i = gt;
						} else {
							// Unclosed end tag at EOF (including an unclosed
							// quoted attribute containing `>`) is ignored in
							// HTML5.
							i = len;
						}
					} else if bytes[lt + 2] == b'>' {
						i = lt + 3;
					} else {
						// Bogus comment `</...`
						i = memchr::memchr(b'>', &bytes[lt + 2..]).map_or(len, |g| lt + 2 + g + 1);
					}
				},
				b if b.is_ascii_alphabetic() => {
					let name_start = lt + 1;
					let mut p = name_start + 1;
					while p < len
						&& !matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/' | b'>')
					{
						p += 1;
					}
					let name_span = self.lower_span(name_start, p);
					let attrs_start = self.attrs.len() as u32;
					let mut self_closing = false;
					let mut closed = false;
					while p < len {
						while p < len && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c') {
							p += 1;
						}
						if p >= len {
							break;
						}
						match bytes[p] {
							b'>' => {
								p += 1;
								closed = true;
								break;
							},
							b'/' => {
								p += 1;
								if p < len && bytes[p] == b'>' {
									self_closing = true;
									p += 1;
									closed = true;
									break;
								}
							},
							_ => {
								let an_start = p;
								p += 1;
								while p < len
									&& !matches!(
										bytes[p],
										b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/' | b'=' | b'>'
									) {
									p += 1;
								}
								let an_end = p;
								while p < len && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
								{
									p += 1;
								}
								let val_span = if p < len && bytes[p] == b'=' {
									p += 1;
									while p < len
										&& matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
									{
										p += 1;
									}
									if p >= len {
										Span::EMPTY
									} else if bytes[p] == b'"' || bytes[p] == b'\'' {
										let q = bytes[p];
										p += 1;
										let v_start = p;
										if let Some(off) = memchr::memchr(q, &bytes[p..]) {
											let v_end = p + off;
											p = v_end + 1;
											self.decode_span(v_start, v_end, true, true, true)
										} else {
											p = len;
											closed = false;
											break;
										}
									} else {
										let v_start = p;
										while p < len
											&& !matches!(
												bytes[p],
												b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'>'
											) {
											p += 1;
										}
										let v_end = p;
										self.decode_span(v_start, v_end, true, true, true)
									}
								} else {
									Span::EMPTY
								};
								let attr_name = self.lower_span(an_start, an_end);
								let dup = {
									let n = self.resolve(attr_name);
									self.attrs[attrs_start as usize..]
										.iter()
										.any(|a| self.resolve(a.name) == n)
								};
								if !dup {
									self.attrs.push(Attr { name: attr_name, value: val_span });
								}
							},
						}
					}
					if closed {
						let attrs_end = self.attrs.len() as u32;
						if let Some(raw) = self.start_tag(name_span, attrs_start, attrs_end, self_closing)
						{
							raw_mode = Some((raw, name_span));
						}
						i = p;
					} else {
						// Truncated start tag at EOF: html5ever drops it.
						self.attrs.truncate(attrs_start as usize);
						i = len;
					}
				},
				_ => {
					self.push_text(lt, lt + 1, true, false);
					i = lt + 1;
				},
			}
		}
		self.close(0);
	}
}

/// Skip HTML5 tag attributes on an end tag until an unquoted `>`, returning
/// the byte offset immediately after `>`, or `None` on EOF (including an
/// unclosed quoted attribute value).
fn skip_tag_attrs(bytes: &[u8], mut p: usize) -> Option<usize> {
	let len = bytes.len();
	while p < len {
		while p < len && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c') {
			p += 1;
		}
		if p >= len {
			return None;
		}
		match bytes[p] {
			b'>' => return Some(p + 1),
			b'/' => {
				p += 1;
				if p < len && bytes[p] == b'>' {
					return Some(p + 1);
				}
			},
			_ => {
				p += 1;
				while p < len
					&& !matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/' | b'=' | b'>')
				{
					p += 1;
				}
				while p < len && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c') {
					p += 1;
				}
				if p < len && bytes[p] == b'=' {
					p += 1;
					while p < len && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c') {
						p += 1;
					}
					if p >= len {
						return None;
					}
					if bytes[p] == b'"' || bytes[p] == b'\'' {
						let q = bytes[p];
						p += 1;
						let off = memchr::memchr(q, &bytes[p..])?;
						p += off + 1;
					} else {
						while p < len
							&& !matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'>')
						{
							p += 1;
						}
					}
				}
			},
		}
	}
	None
}

/// Apply React streaming SSR swaps when Suspense boundaries exist.
fn splice_streamed(
	nodes: Vec<RawNode>,
	source: &str,
	decoded: &str,
	attrs: &[Attr],
	boundaries: &[Range<usize>],
) -> Vec<RawNode> {
	if boundaries.is_empty() {
		return nodes;
	}
	let resolve = |span: Span| -> &str {
		if span.is_pool() {
			&decoded[(span.start & OFFSET_MASK) as usize..span.end as usize]
		} else {
			&source[span.start as usize..span.end as usize]
		}
	};
	let find_attr = |as_: u32, ae: u32, key: &str| -> Option<&str> {
		attrs[as_ as usize..ae as usize]
			.iter()
			.find(|a| resolve(a.name) == key)
			.map(|a| resolve(a.value))
	};
	let mut segments: HashMap<&str, usize> = HashMap::new();
	for (index, node) in nodes.iter().enumerate() {
		if let RawNode::Tag { name, attrs_start, attrs_end, .. } = *node
			&& resolve(name) == "div"
			&& find_attr(attrs_start, attrs_end, "hidden").is_some()
			&& let Some(id) =
				find_attr(attrs_start, attrs_end, "id").and_then(|id| id.strip_prefix("S:"))
		{
			segments.insert(id, index);
		}
	}
	if segments.is_empty() {
		return nodes;
	}
	let mut swaps: HashMap<usize, (usize, usize)> = HashMap::new();
	let mut moved: HashSet<usize> = HashSet::new();
	for boundary in boundaries {
		if let Some(&RawNode::Tag { name, attrs_start, attrs_end, .. }) = nodes.get(boundary.start)
			&& resolve(name) == "template"
			&& let Some(id) =
				find_attr(attrs_start, attrs_end, "id").and_then(|id| id.strip_prefix("B:"))
			&& let Some(&segment) = segments.get(id)
			&& !(boundary.start..boundary.end).contains(&segment)
		{
			swaps.insert(boundary.start, (boundary.end, segment));
			moved.insert(segment);
		}
	}
	if swaps.is_empty() {
		return nodes;
	}
	let mut out = Vec::with_capacity(nodes.len());
	copy_spliced(&nodes, 0..nodes.len(), &swaps, &moved, &mut out);
	out
}

fn copy_spliced(
	old: &[RawNode],
	range: Range<usize>,
	swaps: &HashMap<usize, (usize, usize)>,
	moved: &HashSet<usize>,
	out: &mut Vec<RawNode>,
) {
	let mut index = range.start;
	while index < range.end {
		if let Some(&(stop, segment)) = swaps.get(&index) {
			if let RawNode::Tag { children_end, .. } = old[segment] {
				copy_spliced(old, segment + 1..children_end as usize, swaps, moved, out);
			}
			index = stop.max(index + 1);
			continue;
		}
		match old[index] {
			node @ RawNode::Text(_) => {
				out.push(node);
				index += 1;
			},
			RawNode::Tag { name, attrs_start, attrs_end, children_end } => {
				let end = children_end as usize;
				if moved.contains(&index) {
					index = end;
					continue;
				}
				let at = out.len();
				out.push(RawNode::Tag { name, attrs_start, attrs_end, children_end: (at + 1) as u32 });
				copy_spliced(old, index + 1..end, swaps, moved, out);
				let new_end = out.len() as u32;
				if let RawNode::Tag { children_end, .. } = &mut out[at] {
					*children_end = new_end;
				}
				index = end;
			},
		}
	}
}

/// HTML5 character reference decoder returning `(bytes_consumed, first_char,
/// second_char)`.
fn parse_char_ref(text: &str, in_attr: bool) -> Option<(usize, char, Option<char>)> {
	let bytes = text.as_bytes();
	if bytes.len() < 2 {
		return None;
	}
	if bytes[1] == b'#' {
		if bytes.len() < 3 {
			return None;
		}
		let (hex, start) = match bytes[2] {
			b'x' | b'X' => (true, 3),
			_ => (false, 2),
		};
		let mut p = start;
		let mut val: u32 = 0;
		while p < bytes.len() {
			let d = if hex {
				match bytes[p] {
					b'0'..=b'9' => u32::from(bytes[p] - b'0'),
					b'a'..=b'f' => u32::from(bytes[p] - b'a' + 10),
					b'A'..=b'F' => u32::from(bytes[p] - b'A' + 10),
					_ => break,
				}
			} else if bytes[p].is_ascii_digit() {
				u32::from(bytes[p] - b'0')
			} else {
				break;
			};
			if val <= 0x10_ffff {
				val = val
					.saturating_mul(if hex { 16 } else { 10 })
					.saturating_add(d);
			}
			p += 1;
		}
		if p == start {
			return None;
		}
		if p < bytes.len() && bytes[p] == b';' {
			p += 1;
		}
		let ch = map_numeric_ref(val);
		return Some((p, ch, None));
	}
	// Named entity: scan ASCII alnum up to MAX_ENTITY_NAME - 1 bytes.
	let mut p = 1;
	let limit = bytes.len().min(MAX_ENTITY_NAME);
	while p < limit && bytes[p].is_ascii_alphanumeric() {
		p += 1;
	}
	if p == 1 {
		return None;
	}
	if p < bytes.len() && bytes[p] == b';' {
		let key = &text[1..=p];
		if let Some(&(first, second)) = html5ever::data::NAMED_ENTITIES.get(key)
			&& first != 0
		{
			let c1 = char::from_u32(first)?;
			let c2 = (second != 0).then(|| char::from_u32(second)).flatten();
			return Some((p + 1, c1, c2));
		}
	}
	// HTML5 legacy semicolonless named references (longest prefix match).
	let mut end = p;
	while end >= 3 {
		let key = &text[1..end];
		if let Some(&(first, second)) = html5ever::data::NAMED_ENTITIES.get(key)
			&& first != 0
		{
			if in_attr
				&& let Some(&next) = bytes.get(end)
				&& (next == b'=' || next.is_ascii_alphanumeric())
			{
				return None;
			}
			let c1 = char::from_u32(first)?;
			let c2 = (second != 0).then(|| char::from_u32(second)).flatten();
			return Some((end, c1, c2));
		}
		end -= 1;
	}
	None
}

const fn map_numeric_ref(code: u32) -> char {
	match code {
		0x00 => '\u{FFFD}',
		0x80 => '\u{20AC}',
		0x82 => '\u{201A}',
		0x83 => '\u{0192}',
		0x84 => '\u{201E}',
		0x85 => '\u{2026}',
		0x86 => '\u{2020}',
		0x87 => '\u{2021}',
		0x88 => '\u{02C6}',
		0x89 => '\u{2030}',
		0x8a => '\u{0160}',
		0x8b => '\u{2039}',
		0x8c => '\u{0152}',
		0x8e => '\u{017D}',
		0x91 => '\u{2018}',
		0x92 => '\u{2019}',
		0x93 => '\u{201C}',
		0x94 => '\u{201D}',
		0x95 => '\u{2022}',
		0x96 => '\u{2013}',
		0x97 => '\u{2014}',
		0x98 => '\u{02DC}',
		0x99 => '\u{2122}',
		0x9a => '\u{0161}',
		0x9b => '\u{203A}',
		0x9c => '\u{0153}',
		0x9e => '\u{017E}',
		0x9f => '\u{0178}',
		0xd800..=0xdfff | 0x11_0000.. => '\u{FFFD}',
		_ => match char::from_u32(code) {
			Some(c) => c,
			None => '\u{FFFD}',
		},
	}
}

/// Parse HTML verbatim into a zero-copy preorder arena borrowing `html`.
///
/// # Errors
/// Returns an error when the input exceeds arena capacity (2 GiB).
pub fn parse(html: &str) -> Result<Doc<'_>, String> {
	if html.len() >= MAX_SOURCE {
		return Err("HTML input exceeds tokenizer capacity".to_owned());
	}
	let mut parser = Parser::new(html);
	parser.parse();
	let nodes =
		splice_streamed(parser.nodes, html, &parser.decoded, &parser.attrs, &parser.suspense);
	Ok(Doc { source: Cow::Borrowed(html), decoded: parser.decoded, attrs: parser.attrs, nodes })
}

/// Parse HTML with Lynx `-stdin` line normalization (trimming trailing ASCII
/// whitespace on each line before appending LF, prior to entity decoding).
///
/// # Errors
/// Returns an error when the input exceeds arena capacity (2 GiB).
pub fn parse_stdin(html: &str) -> Result<Doc<'static>, String> {
	if html.len() >= MAX_SOURCE {
		return Err("HTML input exceeds tokenizer capacity".to_owned());
	}
	let mut normalized = String::with_capacity(html.len() + 1);
	for line in html.split_terminator('\n') {
		normalized.push_str(line.trim_ascii_end());
		normalized.push('\n');
	}
	let mut parser = Parser::new(&normalized);
	parser.parse();
	let nodes =
		splice_streamed(parser.nodes, &normalized, &parser.decoded, &parser.attrs, &parser.suspense);
	let decoded = parser.decoded;
	let attrs = parser.attrs;
	Ok(Doc { source: Cow::Owned(normalized), decoded, attrs, nodes })
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn nesting_past_the_limit_flattens_but_keeps_raw_text_raw() {
		let html = format!("{}deep<script><b>code</b></script>tail", "<div>".repeat(MAX_DEPTH + 50));
		let doc = parse(&html).unwrap();
		let texts: Vec<&str> = doc
			.iter()
			.filter_map(|n| match n {
				Node::Text(s) => Some(s),
				Node::Tag(_) => None,
			})
			.collect();
		assert_eq!(texts, ["deep", "<b>code</b>", "tail"]);
		let script = doc
			.iter()
			.find_map(|n| match n {
				Node::Tag(e) if e.name() == "script" => Some(e),
				_ => None,
			})
			.unwrap();
		assert_eq!(script.children().len(), 1);
	}

	#[test]
	fn streamed_segments_replace_their_boundary_once() {
		let html = "<main><p>Intro</p><!--$?--><template \
		            id=\"B:0\"></template><p>Loading</p><!--/$--><p>End</p></main><div hidden \
		            id=\"S:0\"><p>Streamed</p></div><script>$RC(\"B:0\",\"S:0\")</script>";
		let doc = parse(html).unwrap();
		let texts: Vec<&str> = doc
			.iter()
			.filter_map(|node| match node {
				Node::Text(text) => Some(text),
				Node::Tag(_) => None,
			})
			.collect();
		assert_eq!(texts, ["Intro", "Streamed", "End", "$RC(\"B:0\",\"S:0\")"]);
		let main = doc
			.iter()
			.find_map(|n| match n {
				Node::Tag(e) if e.name() == "main" => Some(e),
				_ => None,
			})
			.unwrap();
		assert!(
			doc.iter_range(main.children())
				.any(|node| matches!(node, Node::Text("Streamed")))
		);
		assert!(
			!doc
				.iter()
				.any(|node| matches!(node, Node::Tag(tag) if tag.attr("id") == Some("S:0")))
		);
	}

	#[test]
	fn blocks_nest_in_headings() {
		let doc = parse("<h1><center>Title</center></h1><p>Body").unwrap();
		assert!(doc.iter().any(|node| {
			matches!(node, Node::Tag(tag) if tag.name() == "h1"
				&& doc.iter_range(tag.children())
					.any(|inner| matches!(inner, Node::Text("Title"))))
		}));
		let doc = parse("<h1>One<h2>Two</h2>").unwrap();
		let h1 = doc
			.iter()
			.find_map(|node| match node {
				Node::Tag(tag) if tag.name() == "h1" => Some(tag),
				_ => None,
			})
			.unwrap();
		assert_eq!(h1.children().len(), 1);
	}

	#[test]
	fn nul_stripped_in_text_but_replaced_in_raw_and_attrs() {
		let doc = parse("<p a=\"x\0y\">hello\0world</p><textarea>t\0u</textarea>").unwrap();
		let texts: Vec<&str> = doc
			.iter()
			.filter_map(|n| match n {
				Node::Text(s) => Some(s),
				Node::Tag(_) => None,
			})
			.collect();
		assert_eq!(texts, ["helloworld", "t\u{FFFD}u"]);
		let p = doc
			.iter()
			.find_map(|n| match n {
				Node::Tag(e) if e.name() == "p" => Some(e),
				_ => None,
			})
			.unwrap();
		assert_eq!(p.attr("a"), Some("x\u{FFFD}y"));
	}

	#[test]
	fn script_escaped_comments_follow_html5_rules() {
		for html in [
			"<script><!-- cmt --></script><p>after</p>",
			"<script><!--></script><p>after</p>",
			"<script><!---></script><p>after</p>",
			"<script><!-- unclosed</script><p>after</p>",
			"<script><!--<script></script></script><p>after</p>",
			"<script><!--<script>--></script><p>after</p>",
		] {
			let doc = parse(html).unwrap();
			assert!(doc.iter().any(|n| matches!(n, Node::Text("after"))), "missing after for {html}");
		}
		// Double-escaped inner </script> must not close the outer <script>.
		let nested = parse("<script><!--<script></script>inner</script><p>after</p>").unwrap();
		assert!(
			nested
				.iter()
				.any(|n| matches!(n, Node::Text(s) if s.contains("inner")))
		);
		assert!(nested.iter().any(|n| matches!(n, Node::Text("after"))));
	}

	#[test]
	fn end_tags_ignore_gt_inside_quoted_attributes() {
		for html in [r#"</o e=">>"#, "</e x='>p", r#"</i t=">s"#] {
			let doc = parse(html).unwrap();
			assert!(doc.is_empty(), "expected empty doc for {html:?}, got {} nodes", doc.len());
		}
		let doc = parse(r#"<div>a</div x=">">b"#).unwrap();
		let texts: Vec<&str> = doc
			.iter()
			.filter_map(|n| match n {
				Node::Text(s) => Some(s),
				Node::Tag(_) => None,
			})
			.collect();
		assert_eq!(texts, ["a", "b"]);
		let div = doc
			.iter()
			.find_map(|n| match n {
				Node::Tag(e) if e.name() == "div" => Some(e),
				_ => None,
			})
			.unwrap();
		assert_eq!(div.children().len(), 1);

		let ta_closed = parse(r#"<textarea>in</textarea x=">">out"#).unwrap();
		assert!(ta_closed.iter().any(|n| matches!(n, Node::Text("in"))));
		assert!(ta_closed.iter().any(|n| matches!(n, Node::Text("out"))));

		let ta_unclosed = parse(r#"<textarea>in</textarea x=">a</textarea>"#).unwrap();
		let ta = ta_unclosed
			.iter()
			.find_map(|n| match n {
				Node::Tag(e) if e.name() == "textarea" => Some(e),
				_ => None,
			})
			.unwrap();
		assert_eq!(ta.children().len(), 1);
		assert!(matches!(
			ta_unclosed.text(ta.children().start),
			Some(r#"in</textarea x=">a</textarea>"#)
		));

		let sc_closed = parse(r#"<script>s</script x=">">after"#).unwrap();
		assert!(sc_closed.iter().any(|n| matches!(n, Node::Text("after"))));
	}
}
