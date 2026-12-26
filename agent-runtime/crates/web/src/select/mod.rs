//! Content selection over the shared HTML arena: the reader pipeline and the
//! Lynx-complete visible selection (see [`pipeline`]).

mod pipeline;
mod rules;

use std::{
	cell::{Cell, Ref, RefCell},
	ops::Range,
	sync::atomic::{AtomicU64, Ordering},
};

pub use self::pipeline::{full, is_hidden, reader};
use crate::dom::{Doc, Element, Node};

static NEXT_MASK_ID: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_mask_id() -> u64 {
	NEXT_MASK_ID.fetch_add(1, Ordering::Relaxed)
}

/// Compact bitset tracking dropped nodes (8x smaller than `Vec<bool>`).
#[derive(Default)]
pub struct Mask {
	words: Vec<u64>,
	len:   usize,
	id:    u64,
	ver:   u64,
}

impl Clone for Mask {
	fn clone(&self) -> Self {
		Self { words: self.words.clone(), len: self.len, id: next_mask_id(), ver: 0 }
	}
}

impl Mask {
	pub fn new(len: usize) -> Self {
		Self { words: vec![0; len.div_ceil(64)], len, id: next_mask_id(), ver: 0 }
	}

	#[inline]
	pub fn from_bools(bools: &[bool]) -> Self {
		let mut m = Self::new(bools.len());
		for (i, &b) in bools.iter().enumerate() {
			if b {
				m.words[i >> 6] |= 1u64 << (i & 63);
			}
		}
		m
	}

	#[inline]
	pub fn get(&self, index: usize) -> bool {
		if index >= self.len {
			return false;
		}
		(self.words[index >> 6] & (1u64 << (index & 63))) != 0
	}

	#[inline]
	pub fn set(&mut self, index: usize, value: bool) {
		if index >= self.len {
			return;
		}
		let bit = 1u64 << (index & 63);
		let word = &mut self.words[index >> 6];
		let was = (*word & bit) != 0;
		if was != value {
			*word ^= bit;
			self.ver = self.ver.wrapping_add(1);
		}
	}

	#[inline]
	pub fn set_logged(&mut self, index: usize, value: bool, log: &mut Vec<(usize, bool)>) {
		if index >= self.len {
			return;
		}
		let bit = 1u64 << (index & 63);
		let word = &mut self.words[index >> 6];
		let was = (*word & bit) != 0;
		if was != value {
			log.push((index, was));
			*word ^= bit;
			self.ver = self.ver.wrapping_add(1);
		}
	}

	#[inline]
	pub fn revert(&mut self, log: &mut Vec<(usize, bool)>) {
		if !log.is_empty() {
			for (index, was) in log.drain(..).rev() {
				let bit = 1u64 << (index & 63);
				if was {
					self.words[index >> 6] |= bit;
				} else {
					self.words[index >> 6] &= !bit;
				}
			}
			self.ver = self.ver.wrapping_add(1);
		}
	}

	#[inline]
	pub fn revert_to(&mut self, log: &mut Vec<(usize, bool)>, saved_ver: u64) {
		for (index, was) in log.drain(..).rev() {
			let bit = 1u64 << (index & 63);
			if was {
				self.words[index >> 6] |= bit;
			} else {
				self.words[index >> 6] &= !bit;
			}
		}
		self.ver = saved_ver;
	}

	#[inline]
	pub fn next_set(&self, from: usize, limit: usize) -> usize {
		let limit = limit.min(self.len);
		if from >= limit {
			return limit;
		}
		let mut wi = from >> 6;
		let mut w = self.words[wi] & (!0u64 << (from & 63));
		loop {
			if w != 0 {
				return ((wi << 6) + w.trailing_zeros() as usize).min(limit);
			}
			wi += 1;
			if wi >= self.words.len() || (wi << 6) >= limit {
				return limit;
			}
			w = self.words[wi];
		}
	}

	#[inline]
	pub const fn ver(&self) -> u64 {
		self.ver
	}

	#[inline]
	pub const fn cache_key(&self) -> (u64, u64) {
		(self.id, self.ver)
	}

	#[inline]
	pub const fn empty_mask() -> Self {
		Self { words: Vec::new(), len: 0, id: 0, ver: 0 }
	}
}

/// Selection into the original HTML arena.
pub struct Selection {
	/// Root slice of nodes to visit (`0..0` when no content survived).
	pub root:             Range<usize>,
	/// Effective bitset mask. Dropped tags also exclude their entire subtree.
	pub dropped:          Mask,
	/// Informational flag kept for the writers' tests; selections here leave it
	/// `false`.
	pub recoverable_only: bool,
}

const NO_PARENT: u32 = u32::MAX;

#[inline]
pub(crate) fn end(doc: &Doc<'_>, index: usize) -> usize {
	doc.end(index)
}

#[inline]
fn walk<'a>(
	doc: &'a Doc<'a>,
	dropped: &'a Mask,
	range: Range<usize>,
) -> impl Iterator<Item = (usize, Node<'a>)> {
	let mut index = range.start;
	let stop = range.end.min(doc.len());
	std::iter::from_fn(move || {
		while index < stop {
			let current = index;
			if dropped.get(current) {
				index = doc.end(current);
			} else {
				index += 1;
				return Some((current, doc.node(current)));
			}
		}
		None
	})
}

/// Fast prefix-sum cache over a preorder arena (O(1) `raw_len`, `nonws`, and
/// `link_chars` for any range under `(mask.id, mask.ver)`).
#[derive(Default)]
struct Summary {
	key:   (u64, u64),
	valid: bool,
	raw:   Vec<u32>,
	nonws: Vec<u32>,
	link:  Vec<u32>,
}

#[inline]
pub(super) fn first_nonws_byte(text: &str) -> u8 {
	for b in text.bytes() {
		if b < 128 {
			if !b.is_ascii_whitespace() {
				return b.to_ascii_lowercase();
			}
		} else {
			return text.chars().find(|ch| !ch.is_whitespace()).map_or(0, |ch| {
				if ch.is_ascii() {
					(ch as u8).to_ascii_lowercase()
				} else {
					0xff
				}
			});
		}
	}
	0
}

pub(super) fn build_next_byte(doc: &Doc<'_>, dropped: Option<&Mask>) -> Vec<u8> {
	let n = doc.len();
	let mut next_byte = vec![0u8; n];
	let mut i = 0;
	while i < n {
		if dropped.is_some_and(|m| m.get(i)) {
			i = doc.end(i);
			continue;
		}
		if let Some(text) = doc.text(i) {
			next_byte[i] = first_nonws_byte(text);
		}
		i += 1;
	}
	let mut cur = 0u8;
	for b in next_byte.iter_mut().rev() {
		if *b != 0 {
			cur = *b;
		} else {
			*b = cur;
		}
	}
	next_byte
}

impl Summary {
	/// Build prefix sums for `dropped` directly from `full` using pure integer
	/// deltas and `next_set` bit-scans (never re-reads text or attributes).
	fn build_from_full(&mut self, full: &Self, doc: &Doc<'_>, dropped: &Mask) {
		let n = doc.len();
		self.raw.clear();
		self.nonws.clear();
		self.link.clear();
		self.raw.reserve(n + 1);
		self.nonws.reserve(n + 1);
		self.link.reserve(n + 1);
		self.raw.push(0);
		self.nonws.push(0);
		self.link.push(0);
		let mut r_drop = 0u32;
		let mut nw_drop = 0u32;
		let mut lk_drop = 0u32;
		let mut i = 0;
		while i < n {
			if dropped.get(i) {
				let e = doc.end(i);
				let r = full.raw[i] - r_drop;
				let nw = full.nonws[i] - nw_drop;
				let lk = full.link[i] - lk_drop;
				r_drop += full.raw[e] - full.raw[i];
				nw_drop += full.nonws[e] - full.nonws[i];
				lk_drop += full.link[e] - full.link[i];
				let fill = e - i;
				self.raw.resize(self.raw.len() + fill, r);
				self.nonws.resize(self.nonws.len() + fill, nw);
				self.link.resize(self.link.len() + fill, lk);
				i = e;
			} else {
				let stop = dropped.next_set(i, n);
				let raw_s = &full.raw[i + 1..=stop];
				let nw_s = &full.nonws[i + 1..=stop];
				let lk_s = &full.link[i + 1..=stop];
				self.raw.extend(raw_s.iter().map(|&v| v - r_drop));
				self.nonws.extend(nw_s.iter().map(|&v| v - nw_drop));
				self.link.extend(lk_s.iter().map(|&v| v - lk_drop));
				i = stop;
			}
		}
		self.key = dropped.cache_key();
		self.valid = true;
	}

	#[inline]
	fn raw(&self, range: Range<usize>) -> usize {
		let s = range.start.min(self.raw.len() - 1);
		let e = range.end.min(self.raw.len() - 1);
		(self.raw[e] - self.raw[s]) as usize
	}

	#[inline]
	fn nonws(&self, range: Range<usize>) -> usize {
		let s = range.start.min(self.nonws.len() - 1);
		let e = range.end.min(self.nonws.len() - 1);
		(self.nonws[e] - self.nonws[s]) as usize
	}

	#[inline]
	fn link_count(&self, range: Range<usize>) -> (usize, usize) {
		let s = range.start.min(self.nonws.len() - 1);
		let e = range.end.min(self.nonws.len() - 1);
		((self.nonws[e] - self.nonws[s]) as usize, (self.link[e] - self.link[s]) as usize)
	}
}

fn raw_link_count_masked(
	doc: &Doc<'_>,
	dropped: Option<&Mask>,
	range: Range<usize>,
) -> (usize, usize) {
	let mut text = 0usize;
	let mut link = 0usize;
	let mut link_stack: Vec<usize> = Vec::new();
	let mut skip_stack: Vec<usize> = Vec::new();
	let mut i = range.start;
	let stop = range.end.min(doc.len());
	while i < stop {
		if dropped.is_some_and(|m| m.get(i)) {
			i = doc.end(i);
			continue;
		}
		while skip_stack.last().is_some_and(|&e| e <= i) {
			skip_stack.pop();
		}
		while link_stack.last().is_some_and(|&e| e <= i) {
			link_stack.pop();
		}
		match doc.node(i) {
			Node::Text(s) if skip_stack.is_empty() => {
				let c = if s.is_ascii() {
					s.bytes().filter(|b| !b.is_ascii_whitespace()).count()
				} else {
					s.chars().filter(|ch| !ch.is_whitespace()).count()
				};
				text += c;
				if !link_stack.is_empty() {
					link += c;
				}
			},
			Node::Tag(tag) => {
				let name = tag.name();
				if matches!(name, "script" | "style" | "template") {
					skip_stack.push(tag.end());
				} else if name == "a" && tag.has_attr("href") {
					link_stack.push(tag.end());
				}
			},
			_ => {},
		}
		i += 1;
	}
	(text, link)
}

#[inline]
fn count_raw_and_nonws(text: &str) -> (u32, u32) {
	let bytes = text.as_bytes();
	if text.is_ascii() {
		let nonws = bytes.iter().filter(|b| !b.is_ascii_whitespace()).count();
		return (bytes.len() as u32, nonws as u32);
	}
	let mut raw = 0u32;
	let mut nonws = 0u32;
	for ch in text.chars() {
		raw += 1;
		if !ch.is_whitespace() {
			nonws += 1;
		}
	}
	(raw, nonws)
}

#[inline]
fn text_len(doc: &Doc<'_>, dropped: &Mask, range: Range<usize>) -> usize {
	let mut size = TextSize::default();
	let mut index = range.start;
	let stop = range.end.min(doc.len());
	while index < stop {
		if dropped.get(index) {
			index = doc.end(index);
			continue;
		}
		if let Some(text) = doc.text(index) {
			size = size.join(TextSize::new(text));
		}
		index += 1;
	}
	size.chars
}

#[inline]
fn text_at_most(doc: &Doc<'_>, dropped: &Mask, range: Range<usize>, limit: usize) -> Option<usize> {
	let mut size = TextSize::default();
	let mut index = range.start;
	let stop = range.end.min(doc.len());
	while index < stop {
		if dropped.get(index) {
			index = doc.end(index);
			continue;
		}
		if let Some(text) = doc.text(index) {
			size = size.join(TextSize::new(text));
			if size.chars > limit {
				return None;
			}
		}
		index += 1;
	}
	Some(size.chars)
}

/// Character count of concatenated, whitespace-normalized text without
/// allocating a string.
#[derive(Clone, Copy, Default)]
struct TextSize {
	chars:          usize,
	leading_space:  bool,
	trailing_space: bool,
}

impl TextSize {
	fn new(text: &str) -> Self {
		if text.is_ascii() {
			let bytes = text.as_bytes();
			if bytes.is_empty() {
				return Self::default();
			}
			let leading_space = bytes[0].is_ascii_whitespace();
			let trailing_space = bytes[bytes.len() - 1].is_ascii_whitespace();
			let mut chars = 0usize;
			let mut in_ws = false;
			let mut seen = false;
			for &b in bytes {
				if b.is_ascii_whitespace() {
					in_ws = seen;
				} else {
					if in_ws {
						chars += 1;
						in_ws = false;
					}
					chars += 1;
					seen = true;
				}
			}
			return Self { chars, leading_space, trailing_space };
		}
		let trimmed = text.trim();
		let mut words = trimmed.split_whitespace();
		let chars = words.next().map_or(0, |word| {
			word.chars().count() + words.map(|word| 1 + word.chars().count()).sum::<usize>()
		});
		Self {
			chars,
			leading_space: text.len() != text.trim_start().len(),
			trailing_space: text.len() != text.trim_end().len(),
		}
	}

	fn join(self, next: Self) -> Self {
		match (self.chars, next.chars) {
			(0, _) => Self { leading_space: self.leading_space || next.leading_space, ..next },
			(_, 0) => Self { trailing_space: self.trailing_space || next.trailing_space, ..self },
			_ => Self {
				chars:          self.chars
					+ next.chars
					+ usize::from(self.trailing_space || next.leading_space),
				leading_space:  self.leading_space,
				trailing_space: next.trailing_space,
			},
		}
	}
}

const FLAG_FRAME: u8 = 1 << 0;
const FLAG_H123: u8 = 1 << 1;
const FLAG_A_PRE_CODE: u8 = 1 << 2;
const FLAG_TABLE_DL_P: u8 = 1 << 3;
const FLAG_A_HREF: u8 = 1 << 4;

struct Tree<'a> {
	doc:           &'a Doc<'a>,
	parents:       Vec<u32>,
	prev_sibling:  Vec<u32>,
	/// Strict-descendant presence bits per element (`FLAG_*`).
	desc_flags:    Vec<u8>,
	/// Nodes strictly enclosed by an `<a href>` ancestor (outside
	/// `script`/`style`/`template`), where `Summary::link` includes that
	/// ancestor's span.
	in_outer_link: Mask,
	/// Nodes strictly enclosed by a `<script>`, `<style>`, or `<template>`
	/// ancestor, where `Summary::nonws`/`link` skipped them globally.
	in_outer_skip: Mask,
	has_select:    bool,
	has_template:  bool,
	full_summary:  Summary,
	full_next:     Vec<u8>,
	/// 2-slot cache prevents thrashing between `controlled`/`narrowed` and
	/// `dropped`.
	caches:        [RefCell<Summary>; 2],
	next_slot:     Cell<usize>,
}

impl<'a> Tree<'a> {
	fn new(doc: &'a Doc<'a>) -> Self {
		let n = doc.len();
		let mut stack: Vec<(u32, usize, u8)> = Vec::with_capacity(32);
		let mut last_child: Vec<u32> = Vec::with_capacity(32);
		let mut parents = Vec::with_capacity(n);
		let mut prev_sibling = Vec::with_capacity(n);
		let mut desc_flags = vec![0u8; n];
		let mut in_outer_link = Mask::empty_mask();
		let mut in_outer_skip = Mask::empty_mask();
		let mut root_last = NO_PARENT;
		let mut raw = Vec::with_capacity(n + 1);
		let mut nonws = Vec::with_capacity(n + 1);
		let mut link = Vec::with_capacity(n + 1);
		let mut next_byte = vec![0u8; n];
		raw.push(0);
		nonws.push(0);
		link.push(0);
		let (mut r, mut nw, mut lk) = (0u32, 0u32, 0u32);
		let (mut skip_end, mut link_end) = (0usize, 0usize);
		let mut has_select = false;
		let mut has_template = false;
		for (index, next_b) in next_byte.iter_mut().enumerate() {
			while stack.last().is_some_and(|&(_, end, _)| end <= index) {
				let (p_idx, _, child_bits) = stack.pop().unwrap();
				last_child.pop();
				desc_flags[p_idx as usize] = child_bits;
				if let Some((_, _, parent_bits)) = stack.last_mut() {
					*parent_bits |= child_bits;
				}
			}
			parents.push(stack.last().map_or(NO_PARENT, |&(p, ..)| p));
			let prev = match last_child.last_mut() {
				Some(slot) => std::mem::replace(slot, index as u32),
				None => std::mem::replace(&mut root_last, index as u32),
			};
			prev_sibling.push(prev);
			if index < skip_end {
				if in_outer_skip.len == 0 {
					in_outer_skip = Mask::new(n);
				}
				in_outer_skip.set(index, true);
			}
			if index < link_end {
				in_outer_link.set(index, true);
			}
			match doc.node(index) {
				Node::Text(text) => {
					let (raw_c, nonws_c) = count_raw_and_nonws(text);
					r += raw_c;
					if index >= skip_end {
						nw += nonws_c;
						if index < link_end {
							lk += nonws_c;
						}
					}
					if nonws_c > 0 {
						*next_b = first_nonws_byte(text);
					}
				},
				Node::Tag(tag) => {
					let name = tag.name();
					let mut self_bits = 0u8;
					match name {
						"script" | "style" => skip_end = skip_end.max(tag.end()),
						"template" => {
							has_template = true;
							skip_end = skip_end.max(tag.end());
						},
						"a" => {
							if tag.has_attr("href") {
								self_bits |= FLAG_A_HREF;
								if index >= skip_end && !tag.children().is_empty() {
									if in_outer_link.len == 0 {
										in_outer_link = Mask::new(n);
									}
									link_end = link_end.max(tag.end());
								}
							}
							self_bits |= FLAG_A_PRE_CODE;
						},
						"pre" | "code" => self_bits |= FLAG_A_PRE_CODE,
						"main" | "article" => self_bits |= FLAG_FRAME,
						"h1" => self_bits |= FLAG_FRAME | FLAG_H123,
						"h2" | "h3" => self_bits |= FLAG_H123,
						"table" | "dl" | "p" => self_bits |= FLAG_TABLE_DL_P,
						"select" => has_select = true,
						_ => {},
					}
					if (self_bits & FLAG_FRAME) == 0
						&& tag.has_attrs()
						&& tag.attr("role").is_some_and(|roles| {
							roles
								.split_ascii_whitespace()
								.any(|x| x.eq_ignore_ascii_case("main"))
						}) {
						self_bits |= FLAG_FRAME;
					}
					if let Some((_, _, parent_bits)) = stack.last_mut() {
						*parent_bits |= self_bits;
					}
					if !tag.children().is_empty() {
						stack.push((index as u32, tag.end(), 0));
						last_child.push(NO_PARENT);
					}
				},
			}
			raw.push(r);
			nonws.push(nw);
			link.push(lk);
		}
		while let Some((p_idx, _, child_bits)) = stack.pop() {
			desc_flags[p_idx as usize] = child_bits;
			if let Some((_, _, parent_bits)) = stack.last_mut() {
				*parent_bits |= child_bits;
			}
		}
		let mut cur = 0u8;
		for b in next_byte.iter_mut().rev() {
			if *b != 0 {
				cur = *b;
			} else {
				*b = cur;
			}
		}
		let full_summary = Summary { key: (u64::MAX, u64::MAX), valid: true, raw, nonws, link };
		Self {
			doc,
			parents,
			prev_sibling,
			desc_flags,
			in_outer_link,
			in_outer_skip,
			has_select,
			has_template,
			full_summary,
			full_next: next_byte,
			caches: [RefCell::new(Summary::default()), RefCell::new(Summary::default())],
			next_slot: Cell::new(0),
		}
	}

	#[inline]
	fn full_first_byte(&self, start: usize) -> u8 {
		self.full_next.get(start).copied().unwrap_or(0)
	}

	#[inline]
	fn has_desc(&self, index: usize, flag: u8) -> bool {
		(self.desc_flags[index] & flag) != 0
	}

	#[inline]
	fn parent(&self, index: usize) -> Option<usize> {
		let parent = self.parents[index];
		(parent != NO_PARENT).then_some(parent as usize)
	}

	#[inline]
	fn prev_sib(&self, index: usize) -> Option<usize> {
		let prev = self.prev_sibling[index];
		(prev != NO_PARENT).then_some(prev as usize)
	}

	#[inline]
	fn range(&self, index: usize) -> Range<usize> {
		index..self.doc.end(index)
	}

	#[inline]
	fn tag(&self, index: usize) -> Option<Element<'a>> {
		self.doc.tag(index)
	}

	#[inline]
	fn link_count_with(
		&self,
		sum: &Summary,
		dropped: Option<&Mask>,
		range: Range<usize>,
	) -> (usize, usize) {
		let s = range.start;
		let e = range.end.min(self.doc.len());
		if s >= e {
			return (0, 0);
		}
		if self.in_outer_skip.get(s) {
			return raw_link_count_masked(self.doc, dropped, s..e);
		}
		if !self.in_outer_link.get(s) {
			return sum.link_count(s..e);
		}
		let no_inner_link = if let Some(tag) = self.doc.tag(s)
			&& tag.end() == e
		{
			(tag.name() != "a" || !tag.has_attr("href")) && !self.has_desc(s, FLAG_A_HREF)
		} else if s > 0
			&& let Some(parent) = self.doc.tag(s - 1)
			&& parent.children() == (s..e)
		{
			!self.has_desc(s - 1, FLAG_A_HREF)
		} else {
			false
		};
		if no_inner_link {
			return (sum.nonws(s..e), 0);
		}
		raw_link_count_masked(self.doc, dropped, s..e)
	}

	#[inline]
	fn full_link_count(&self, range: Range<usize>) -> (usize, usize) {
		self.link_count_with(&self.full_summary, None, range)
	}

	#[inline]
	fn summary(&self, dropped: &Mask) -> Ref<'_, Summary> {
		let key = dropped.cache_key();
		for cache in &self.caches {
			if let Ok(r) = cache.try_borrow()
				&& r.valid
				&& r.key == key
			{
				return r;
			}
		}
		let preferred = self.next_slot.get();
		let slot = if let Ok(mut w) = self.caches[preferred].try_borrow_mut() {
			w.build_from_full(&self.full_summary, self.doc, dropped);
			self.next_slot.set(preferred ^ 1);
			preferred
		} else {
			let alt = preferred ^ 1;
			self.caches[alt]
				.borrow_mut()
				.build_from_full(&self.full_summary, self.doc, dropped);
			self.next_slot.set(preferred);
			alt
		};
		self.caches[slot].borrow()
	}

	#[inline]
	fn with_summary<R>(&self, dropped: &Mask, f: impl FnOnce(&Summary) -> R) -> R {
		f(&self.summary(dropped))
	}

	#[inline]
	fn raw_len_for(&self, dropped: &Mask, range: Range<usize>) -> usize {
		self.with_summary(dropped, |s| s.raw(range))
	}

	#[inline]
	fn link_count_for(&self, dropped: &Mask, range: Range<usize>) -> (usize, usize) {
		if dropped.len == 0 {
			return self.full_link_count(range);
		}
		self.with_summary(dropped, |s| self.link_count_with(s, Some(dropped), range))
	}

	#[inline]
	fn nonws_for(&self, dropped: &Mask, range: Range<usize>) -> usize {
		if dropped.len == 0 {
			return self.full_summary.nonws(range);
		}
		self.with_summary(dropped, |s| s.nonws(range))
	}

	/// Show the subtree at `index` as `source` shows it, reopening only the path
	/// to `index`.
	fn restore(&self, dropped: &mut Mask, source: &Mask, index: usize) {
		for i in self.range(index) {
			dropped.set(i, source.get(i));
		}
		let mut path = Vec::new();
		path.push(index);
		let mut topmost = None;
		let mut child = index;
		while let Some(parent) = self.parent(child) {
			path.push(parent);
			if dropped.get(parent) {
				topmost = Some(path.len() - 1);
			}
			child = parent;
		}
		let Some(topmost) = topmost else { return };
		for step in (1..=topmost).rev() {
			let parent = path[step];
			dropped.set(parent, false);
			if let Some(tag) = self.tag(parent) {
				drop_siblings(self.doc, dropped, tag.children(), path[step - 1]);
			}
		}
	}

	fn restore_logged(
		&self,
		dropped: &mut Mask,
		source: &Mask,
		index: usize,
		log: &mut Vec<(usize, bool)>,
	) {
		for i in self.range(index) {
			dropped.set_logged(i, source.get(i), log);
		}
		let mut path = Vec::new();
		path.push(index);
		let mut topmost = None;
		let mut child = index;
		while let Some(parent) = self.parent(child) {
			path.push(parent);
			if dropped.get(parent) {
				topmost = Some(path.len() - 1);
			}
			child = parent;
		}
		let Some(topmost) = topmost else { return };
		for step in (1..=topmost).rev() {
			let parent = path[step];
			dropped.set_logged(parent, false, log);
			if let Some(tag) = self.tag(parent) {
				let mut sib = tag.children().start;
				while sib < tag.end() {
					if sib != path[step - 1] {
						dropped.set_logged(sib, true, log);
					}
					sib = self.doc.end(sib);
				}
			}
		}
	}
}

/// Drop every direct child of `range` except `keep`.
fn drop_siblings(doc: &Doc<'_>, dropped: &mut Mask, range: Range<usize>, keep: usize) {
	let mut index = range.start;
	while index < range.end {
		if index != keep {
			dropped.set(index, true);
		}
		index = doc.end(index);
	}
}

/// Apply a discard pass (outermost matches only); keep it only if strictly
/// more than one seventh of the original text survives.
fn prune_with_backup(
	tree: &Tree<'_>,
	dropped: &mut Mask,
	range: Range<usize>,
	discard: impl FnMut(Element<'_>) -> bool,
) {
	let removed = outermost(tree.doc, dropped, range.clone(), discard);
	apply_with_backup(tree, dropped, range, &removed);
}

/// The outermost selected elements in `range` that `matches` accepts.
fn outermost<'a>(
	doc: &'a Doc<'a>,
	dropped: &Mask,
	range: Range<usize>,
	mut matches: impl FnMut(Element<'a>) -> bool,
) -> Vec<usize> {
	let mut index = range.start;
	let mut found = Vec::new();
	while index < range.end {
		if dropped.get(index) {
			index = doc.end(index);
		} else if let Some(tag) = doc.tag(index)
			&& matches(tag)
		{
			found.push(index);
			index = tag.end();
		} else {
			index += 1;
		}
	}
	found
}

/// Whether dropping `removed` (disjoint subtrees) keeps strictly more than
/// one seventh of the text in `range` — O(1) per subtree via prefix sums.
fn backup_allows(tree: &Tree<'_>, dropped: &Mask, range: Range<usize>, removed: &[usize]) -> bool {
	let original = tree.raw_len_for(dropped, range);
	let lost: usize = removed
		.iter()
		.map(|&index| tree.raw_len_for(dropped, index..tree.doc.end(index)))
		.sum();
	original - lost > original / 7
}

fn apply_with_backup(tree: &Tree<'_>, dropped: &mut Mask, range: Range<usize>, removed: &[usize]) {
	if !removed.is_empty() && backup_allows(tree, dropped, range, removed) {
		for &index in removed {
			dropped.set(index, true);
		}
	}
}

#[cfg(test)]
mod tests {
	use std::fmt::Write as _;

	use super::*;
	use crate::{Hidden, dom::parse};

	fn selected(html: &str, select: impl FnOnce(&Doc<'_>, Hidden) -> Selection) -> String {
		let doc = parse(html).unwrap();
		let selection = select(&doc, Hidden::Drop);
		walk(&doc, &selection.dropped, selection.root)
			.filter_map(|(_, node)| match node {
				Node::Text(text) => Some(text),
				Node::Tag(_) => None,
			})
			.collect::<Vec<_>>()
			.join(" ")
	}

	#[test]
	fn link_count_ignores_enclosing_anchor_ancestor() {
		assert_eq!(selected("<a href><p>><center>o", reader), "> o");
		assert_eq!(selected("<a href><pre>></pre><w>d", reader), "> d");
		assert_eq!(selected("><a href><b id=sidebar>e", reader), "> e");
	}

	#[test]
	fn inline_chrome_anchor_is_dropped_and_heading_survives_hidden_all() {
		assert_eq!(selected("><td><a class=ad>`", reader), ">");
		// 42 collapsed chars (> ORPHAN_LABEL_MAX_CHARS = 40) but only 34 non-ws
		// chars: `drop_orphan_labels` must keep the heading.
		let doc = parse("<t><h2>1. the quick brown fox jumps over lazy dog<h2><textarea>").unwrap();
		let sel = reader(&doc, Hidden::All);
		let out = walk(&doc, &sel.dropped, sel.root)
			.filter_map(|(_, node)| match node {
				Node::Text(text) => Some(text),
				Node::Tag(_) => None,
			})
			.collect::<Vec<_>>()
			.join(" ");
		assert!(out.contains("1. the quick brown fox jumps over lazy dog"), "got {out:?}");
	}

	#[test]
	fn template_and_dropped_markers_match_original_reader_rules() {
		// Dropped `View all` link still marks its parent section as a teaser.
		let teaser = format!(
			"<main><p>{}</p><div><h2>Popular picks</h2><a href=/all hidden>View all</a><p>Card \
			 text</p></div></main>",
			PROSE.repeat(3)
		);
		let out = selected(&teaser, reader);
		assert!(!out.contains("Card text"), "got {out:?}");

		// Spaced orphan label over 40 collapsed chars must stay.
		let spaced = format!(
			"<main><p>{}</p><div><p>{}:</p><button></button></div></main>",
			PROSE.repeat(3),
			vec!["a"; 22].join(" ")
		);
		let out = selected(&spaced, reader);
		assert!(out.contains(':'), "got {out:?}");

		// Under `Hidden::All`, `<template>` text counts in feedback prompts.
		let html = format!(
			"<main><p>{}</p><div><template>Was this page helpful?</template></div></main>",
			PROSE.repeat(3)
		);
		let doc = parse(&html).unwrap();
		let sel = reader(&doc, Hidden::All);
		let out = walk(&doc, &sel.dropped, sel.root)
			.filter_map(|(_, node)| match node {
				Node::Text(text) => Some(text),
				Node::Tag(_) => None,
			})
			.collect::<Vec<_>>()
			.join(" ");
		assert!(!out.contains("helpful"), "got {out:?}");

		// Empty trailing element beside `<template>` must not index past end.
		let doc = parse("<template></template><p></p>").unwrap();
		let _ = reader(&doc, Hidden::All);
		let _ = reader(&doc, Hidden::Drop);
	}

	#[test]
	fn link_count_ignores_enclosing_skip_ancestor() {
		assert_eq!(
			selected(r#"<l><table id=sr-only>></table>><style aria-hidden="true">가"#, reader),
			"> >"
		);
		assert_eq!(
			selected(r#"><l><table class=sr-only>;</table><template aria-hidden="true">."#, reader),
			"> ;"
		);
		assert_eq!(
			selected(r#"<f> <template aria-hidden="true">b</template><o id=sr-only>o"#, reader).trim(),
			"o"
		);
		let doc = parse("><aside><th>><th>f<tr><template><th>[").unwrap();
		let sel = reader(&doc, Hidden::All);
		let out = walk(&doc, &sel.dropped, sel.root)
			.filter_map(|(_, node)| match node {
				Node::Text(text) => Some(text),
				Node::Tag(_) => None,
			})
			.collect::<Vec<_>>()
			.join(" ");
		assert!(out.contains('f') && out.contains('['), "got {out:?}");
	}

	#[test]
	fn previous_element_returns_none_at_document_root() {
		let html = format!("<button></button><d hidden>{}", "a".repeat(80));
		let doc = parse(&html).unwrap();
		let sel = reader(&doc, Hidden::Reachable);
		let out = walk(&doc, &sel.dropped, sel.root)
			.filter_map(|(_, node)| match node {
				Node::Text(text) => Some(text),
				Node::Tag(_) => None,
			})
			.collect::<String>();
		assert_eq!(out, "");

		// `restore_noscript` measures collapsed chars (>= 200), not non-ws chars.
		let body = format!(
			"<body><p>{}</p><noscript><h1>Shell</h1><p>{}</p></noscript></body>",
			"a ".repeat(105),
			"word ".repeat(90)
		);
		let doc = parse(&body).unwrap();
		let sel = reader(&doc, Hidden::Drop);
		let out = walk(&doc, &sel.dropped, sel.root)
			.filter_map(|(_, node)| match node {
				Node::Text(text) => Some(text),
				Node::Tag(_) => None,
			})
			.collect::<String>();
		assert!(!out.contains("Shell"), "got {out:?}");
	}

	const PROSE: &str =
		"The researchers compared notes, checked the evidence, and revised the report. ";

	#[test]
	fn reader_preserves_repeated_code_and_aria_table_cells() {
		let line = "<span>const repeatedValue</span><span> = \
		            veryLongObjectName.</span><span>getImportantValue</span><span>(anotherArgument);\
		            </span>";
		let rail = "<span>First navigation label</span><span>Second navigation \
		            label</span><span>Third navigation label</span><span>Fourth navigation \
		            label</span>";
		let html = format!(
			"<main><h1>Source listing</h1><p>{}</p><div role='table' data-markdown-slug='js'><div \
			 role='row'><code role='cell'>{line}</code></div><div role='row'><code \
			 role='cell'>{line}</code></div><div role='row'><div role='cell'>{line}</div></div><div \
			 role='row'><div \
			 role='cell'>{line}</div></div></div><code>{line}</code><code>{line}</code><div>{rail}</\
			 div><div>{rail}</div></main>",
			PROSE.repeat(4)
		);
		let output = selected(&html, reader);
		assert_eq!(output.matches("getImportantValue").count(), 6, "{output}");
		assert!(!output.contains("First navigation label"), "{output}");
	}

	#[test]
	fn reader_keeps_linked_cards_with_arrow_but_drops_pagers() {
		let html = format!(
			"<main><h1>GPU prices</h1><p>{}</p><h2>Shop by memory</h2><div><a \
			 href='/4gb'><p>Cheapest 4GB GPU</p><p>Example GPU · €659</p><span>See all \
			 GPUs</span><span>→</span></a><a href='/8gb'><p>Cheapest 8GB GPU</p><p>Another GPU · \
			 €437</p><span>See all GPUs</span><span>→</span></a></div><a href='/next'>Next \
			 →</a></main>",
			PROSE.repeat(3)
		);
		let output = selected(&html, reader);
		for text in ["Cheapest 4GB GPU", "Example GPU", "Cheapest 8GB GPU", "Another GPU"] {
			assert!(output.contains(text), "{text} missing from {output}");
		}
		assert!(!output.contains("Next →"), "{output}");
	}

	#[test]
	fn reader_keeps_text_nav_color_utility_but_drops_navigation() {
		let html = format!(
			"<main><h1>Installation</h1><p>{}</p><div class='text-nav text-muted'>Invites are going \
			 out to our mailing list</div><h2>Linux <span class='text-nav'>Server only</span></h2><p \
			 class='text-nav'>Install the server using these instructions.</p><div \
			 class='nav'>Unrelated navigation</div></main>",
			PROSE.repeat(3)
		);
		let output = selected(&html, reader);
		for text in [
			"Invites are going out to our mailing list",
			"Server only",
			"Install the server using these instructions.",
		] {
			assert!(output.contains(text), "{text} missing from {output}");
		}
		assert!(!output.contains("Unrelated navigation"), "{output}");
	}

	#[test]
	fn reader_keeps_login_instructions_next_to_sign_in_actions() {
		let html = format!(
			"<main><h1>First API call</h1><div><div>Log in to the \
			 account</div><div><p>{}</p><div><p>{}</p><div><a href='/register'>Register an \
			 account</a><a href='/login'>Log in now</a></div></div></div></div><p>{}</p></main>",
			PROSE.repeat(2),
			PROSE.repeat(2),
			PROSE.repeat(4)
		);
		let output = selected(&html, reader);
		assert!(output.contains("Log in to the account"), "{output}");
		assert!(output.matches(PROSE.trim()).count() >= 8, "{output}");
		assert!(!output.contains("Register an account"), "{output}");
		assert!(!output.contains("Log in now"), "{output}");
	}

	#[test]
	fn reader_keeps_content_buttons_and_table_rows_with_border_utilities() {
		let html = format!(
			"<main><h1>Models</h1><p>Using an agent instead? <button>Set it up with one \
			 command</button>.</p><ul><li><button popovertarget='details'>Project Alpha</button><div \
			 id='details' popover role='dialog'>Hidden details</div></li></ul><table><tr \
			 class='border-b border-nav'><th>Model</th><th>Speed</th></tr><tr class='border-b \
			 border-nav'><td>Example model</td><td>500</td></tr></table><p>{}</p><button>Copy \
			 page</button></main>",
			PROSE.repeat(4)
		);
		let output = selected(&html, reader);
		for text in ["Set it up with one command", "Project Alpha", "Example model", "500"] {
			assert!(output.contains(text), "{text} missing from {output}");
		}
		for text in ["Hidden details", "Copy page"] {
			assert!(!output.contains(text), "{text} in {output}");
		}
	}

	#[test]
	fn reader_drops_digit_prefixed_footer_chrome() {
		let html = format!(
			"<main><h1>Article</h1><p>{}</p></main><div class='_2016footer2TopWrapper'><p>Footer \
			 copyright and company information</p></div>",
			PROSE.repeat(4)
		);
		let output = selected(&html, reader);
		assert!(output.contains(PROSE.trim()), "{output}");
		assert!(!output.contains("Footer copyright"), "{output}");
	}

	#[test]
	fn reader_drops_news_aside_even_with_non_link_widget_text() {
		let html = format!(
			"<main><article><h1>Article</h1><p>{}</p></article><aside><h2>Latest news</h2><div><a \
			 href='/one'><h2>Unrelated story one</h2></a><a href='/two'><h2>Unrelated story \
			 two</h2></a><a href='/three'><h2>Unrelated story \
			 three</h2></a></div><div>{}</div></aside></main>",
			PROSE.repeat(8),
			"Subscription widget markup and promotional text. ".repeat(20)
		);
		let output = selected(&html, reader);
		assert!(output.contains(PROSE.trim()), "{output}");
		assert!(!output.contains("Unrelated story"), "{output}");
		assert!(!output.contains("Subscription widget"), "{output}");
	}

	#[test]
	fn reader_drops_latest_news_card_section() {
		let html = format!(
			"<main><h1>Article</h1><p>{}</p><div><h2>Latest news</h2><ul><li><a \
			 href='/one'>Unrelated story one</a></li><li><a href='/two'>Unrelated story \
			 two</a></li></ul></div></main>",
			PROSE.repeat(4)
		);
		let output = selected(&html, reader);
		assert!(output.contains(PROSE.trim()), "{output}");
		assert!(!output.contains("Unrelated story"), "{output}");
	}

	#[test]
	fn reader_drops_controls_and_chrome_and_keeps_the_heading() {
		let prose = PROSE.repeat(4);
		let html = format!(
			"<html><head><title>Story - Site</title></head><body><a href='#main'>Skip to \
			 content</a><header><h1>Story</h1><a href='/login'>Sign in</a></header><main \
			 id='main'><p>{prose}</p><button>Copy page</button><img src='s.gif'><p><a \
			 href='/a'>alpha</a> | <a href='/b'>beta</a> | <a href='/c'>gamma</a></p><div \
			 class='page-feedback'>Was this page helpful?</div><a href='/setup' rel='prev'>Previous: \
			 Setup</a></main><div class='site-footer'>Copyright</div></body></html>"
		);
		let output = selected(&html, reader);
		assert!(output.starts_with("Story "), "{output}");
		assert!(output.contains(prose.trim()));
		for noise in ["Skip", "Sign in", "Copy page", "alpha", "helpful", "Previous", "Copyright"] {
			assert!(!output.contains(noise), "{noise} in {output}");
		}
	}

	#[test]
	fn reader_keeps_callouts_and_prose_details_but_not_link_menus() {
		let prose = PROSE.repeat(4);
		let html = format!(
			"<main><p>{prose}</p><aside role='note'><p>Callout \
			 text.</p></aside><details><summary>Deep dive</summary><p>Hidden \
			 explanation.</p></details><details><summary>caches</summary><ul><li><a \
			 href='/x'>Archive</a></li></ul></details></main>"
		);
		let output = selected(&html, reader);
		assert!(output.contains("Callout text."));
		assert!(output.contains("Hidden explanation."));
		assert!(!output.contains("Archive"));
	}

	#[test]
	fn reader_narrows_to_the_story_with_its_heading_standfirst_and_closing_note() {
		let prose = PROSE.repeat(4);
		let html = format!(
			"<html><head><title>Big story | Paper</title></head><body><nav><a \
			 href='/'>Home</a></nav><main><article><h1>Big story</h1><p>The standfirst sums up the \
			 whole story in one long sentence for readers.</p><div \
			 class='article-body'><p>{prose}</p><p>{prose}</p><footer><p>The show streams \
			 now.</p></footer><div><a href='/t/a'>Television</a><a \
			 href='/t/b'>Reviews</a></div></div></article><section><h2>Most viewed</h2><ol><li><a \
			 href='/x'>Other story</a></li></ol></section></main></body></html>"
		);
		let output = selected(&html, reader);
		assert!(output.starts_with("Big story The standfirst"), "{output}");
		assert!(output.contains("The show streams now."));
		for noise in ["Home", "Television", "Most viewed", "Other story"] {
			assert!(!output.contains(noise), "{noise} in {output}");
		}
	}

	#[test]
	fn reader_restores_a_title_without_a_heading() {
		let prose = PROSE.repeat(4);
		let html = format!(
			"<html><title>Slow web pages hurt</title><header><strong>Slow web pages \
			 hurt</strong></header><main><p>{prose}</p><p>{prose}</p></main></html>"
		);
		assert!(selected(&html, reader).starts_with("Slow web pages hurt "));
	}

	#[test]
	fn reader_keeps_comments_that_are_the_page_but_not_comment_forms_or_sign_in_prompts() {
		let html = format!(
			"<main><h1>Thread</h1><p>Which tool should I use?</p><div \
			 class='comment'><p>{PROSE}</p></div><div class='comment'><p>{PROSE}</p></div><div \
			 class='comment'><p>{PROSE}</p></div><form><textarea></textarea><button>Post</button></\
			 form><p>Want to reply? <a href='/login'>Sign in</a></p></main>"
		);
		let output = selected(&html, reader);
		assert_eq!(output.matches(PROSE.trim()).count(), 3, "{output}");
		assert!(!output.contains("Post"));
		assert!(!output.contains("Want to reply"));
	}

	#[test]
	fn reader_drops_a_comment_section_and_a_link_menu_from_an_article() {
		let html = "<article><h1>Estuary monitoring</h1><p>Scientists tracked coastal currents by \
		            measuring the changing salinity of the estuary every six hours.</p><div \
		            class='post-comments'><p>Unrelated reader comments should not become part of \
		            the article.</p></div><ul><li><a href='/'>Home</a></li><li><a \
		            href='/shop'>Shop</a></li><li><a href='/contact'>Contact</a></li></ul><p>During \
		            the dry season the monitoring stations still detected freshwater flowing \
		            seaward below the surface.</p></article>";
		let output = selected(html, reader);
		assert!(output.contains("changing salinity"));
		assert!(output.contains("flowing seaward"));
		assert!(!output.contains("Unrelated reader comments"));
		assert!(!output.contains("Shop"));
		let see_also = html.replace("<ul>", "<h2>See also</h2><ul>");
		assert!(selected(&see_also, reader).contains("Shop"));
	}

	#[test]
	fn reader_keeps_a_data_aside_beside_the_content() {
		let prose = PROSE.repeat(4);
		let html = format!(
			"<nav><a href='/'>Home</a></nav><main><article><h1>pkg</h1><p>{prose}</p></\
			 article><aside><h3>Install</h3><p>npm i \
			 pkg</p><h3>Version</h3><p>1.2.3</p><h3>License</h3><p>MIT</p></aside></main>"
		);
		let output = selected(&html, reader);
		assert!(output.contains("npm i pkg"));
		assert!(output.contains("MIT"));
		assert!(!output.contains("Home"));
	}

	#[test]
	fn reader_prunes_landmarks_unless_they_contain_nearly_everything() {
		let prose = PROSE.repeat(4);
		let html = format!(
			"<header>Site \
			 identity</header><nav>Menu</nav><main>{prose}</main><footer>Copyright</\
			 footer><aside>Sidebar</aside>"
		);
		assert_eq!(selected(&html, reader), prose);
		assert_eq!(selected("<aside>123456</aside><p>x</p>", reader), "123456 x");
	}

	fn page_with(body: &str) -> String {
		format!("<html><body><main><p>{}</p>{body}</main></body></html>", PROSE.repeat(4))
	}

	#[test]
	fn reader_keeps_headings_whatever_their_class_but_drops_permalinks() {
		let output = selected(
			&page_with(
				"<h2 class='anchor anchorTargetStickyNavbar_Vzrq' id='cause'>Cause<a \
				 class='hash-link' href='#cause'>\u{200b}</a></h2><h3 id='fix'>Fix<a \
				 href='#fix'>¶</a></h3>",
			),
			reader,
		);
		assert!(output.contains("Cause"), "{output}");
		assert!(output.contains("Fix"));
		assert!(!output.contains('\u{200b}') && !output.contains('¶'));
	}

	#[test]
	fn reader_drops_tailwind_hidden_unless_a_breakpoint_shows_it() {
		let output = selected(
			&page_with(
				"<div class='status-pill hidden'>reconnecting</div><span class='hidden \
				 md:inline'>Wide label</span>",
			),
			reader,
		);
		assert!(!output.contains("reconnecting"));
		assert!(output.contains("Wide label"));
	}

	#[test]
	fn reader_keeps_visually_hidden_text_that_spells_out_a_glyph_or_shows_responsively() {
		let output = selected(
			&page_with(
				"<p><span aria-hidden='true'>—</span><span class='sr-only'>Policy \
				 unknown</span></p><table><thead class='sr-only \
				 sm:not-sr-only'><tr><th>Parameter</th></tr></thead></table><p>Link<span \
				 class='sr-only'>opens in a new tab</span></p>",
			),
			reader,
		);
		assert!(output.contains("Policy unknown"));
		assert!(output.contains("Parameter"));
		assert!(!output.contains("opens in a new tab"));
	}

	#[test]
	fn reader_opens_collapsed_panels_but_not_hidden_content() {
		let output = selected(
			&page_with(
				"<button id='q1' aria-controls='a1'>Question?</button><div id='a1' role='region' \
				 aria-labelledby='q1' hidden><p>Answer text.</p></div><div role='tabpanel' \
				 hidden><p>Python sample.</p></div><div hidden><p>Secret.</p></div>",
			),
			reader,
		);
		assert!(output.contains("Answer text."));
		assert!(output.contains("Python sample."));
		assert!(!output.contains("Secret."));
	}

	#[test]
	fn reader_drops_a_link_menu_details_entirely() {
		let output = selected(
			&page_with(
				"<details><summary>Table of Contents</summary><ul><li><a \
				 href='#a'>Abstract</a></li></ul></details>",
			),
			reader,
		);
		assert!(!output.contains("Table of Contents"));
	}

	#[test]
	fn reader_drops_link_heavy_landmarks_around_a_short_main() {
		let links = (0..60).fold(String::new(), |mut links, i| {
			let _ = write!(
				links,
				"<li><a href='/doc/{i}'>Reference page number {i} of the manual</a></li>"
			);
			links
		});
		let html = format!("<nav><ul>{links}</ul></nav><main><p>Short body.</p></main>");
		let output = selected(&html, reader);
		assert!(output.contains("Short body."));
		assert!(!output.contains("Reference page"), "{output}");
	}

	#[test]
	fn reader_drops_a_footer_in_main_but_keeps_an_article_footer() {
		let output = selected(
			&page_with(
				"<article><p>Story.</p><footer><p>Streaming now.</p></footer></article><footer>© 2026 \
				 Site</footer>",
			),
			reader,
		);
		assert!(output.contains("Streaming now."));
		assert!(!output.contains("2026 Site"));
	}

	#[test]
	fn reader_keeps_callout_asides_and_admonition_banners() {
		let output = selected(
			&page_with(
				"<div><p>First step.</p><aside class='warning'>Keep this key secret.</aside><p>Second \
				 step.</p></div><div class='pep-banner sticky-banner admonition'><p>This document is \
				 historical.</p></div>",
			),
			reader,
		);
		assert!(output.contains("Keep this key secret."));
		assert!(output.contains("This document is historical."));
	}

	#[test]
	fn reader_keeps_a_comment_thread() {
		let output = selected(
			&page_with(
				"<div id='comments' class='comments'><h4>3 comments:</h4><dl><dt>Ann</dt><dd>First \
				 reply.</dd><dt>Bo</dt><dd>Second reply.</dd><dt>Cy</dt><dd>Third \
				 reply.</dd></dl></div>",
			),
			reader,
		);
		assert!(output.contains("3 comments:"));
		assert!(output.contains("Third reply."));
	}

	#[test]
	fn reader_keeps_a_call_to_action_in_running_prose() {
		let output = selected(
			&page_with(
				"<p>Don't have an account yet? <a href='/join'>Sign up for free</a> and start \
				 building with the API today, in a few minutes.</p>",
			),
			reader,
		);
		assert!(output.contains("Sign up for free"));
	}

	#[test]
	fn reader_drops_feedback_widgets_and_labelled_pagers() {
		let output = selected(
			&page_with(
				"<div class='root_x'><p>Was this page \
				 helpful?</p><button>Yes</button></div><ul><li>Next message: <a href='/3'>Later \
				 subject</a></li></ul><p>Sorted by: [ <a href='d'>date</a> ] [ <a href='t'>thread</a> \
				 ] [ <a href='s'>author</a> ]</p>",
			),
			reader,
		);
		for noise in ["helpful", "Later subject", "thread", "author"] {
			assert!(!output.contains(noise), "{noise} in {output}");
		}
	}

	#[test]
	fn reader_drops_teaser_sections_but_not_document_sections() {
		let html = format!(
			"<html><body><main><article><p>{}</p><h2 id='related-resources'>Related \
			 resources</h2><ul><li><a href='/guide'>Configuration \
			 guide</a></li></ul></article><section><h2>Related posts</h2><a \
			 href='/other'><h3>Another story entirely</h3></a></section></main></body></html>",
			PROSE.repeat(4)
		);
		let output = selected(&html, reader);
		assert!(output.contains("Configuration guide"));
		assert!(!output.contains("Related posts"));
		assert!(!output.contains("Another story"));
	}

	#[test]
	fn reader_drops_an_in_page_table_of_contents_unless_the_text_introduces_it() {
		let list = "<ul><li><a href='#intro'>Introduction to the toolkit</a></li><li><a \
		            href='#usage'>Usage of the main commands</a></li><li><a href='#faq'>Frequently \
		            asked questions</a></li></ul>";
		let sections = format!(
			"<h2 id='intro'>Intro</h2><p>{PROSE}</p><h2 id='usage'>Usage</h2><p>{PROSE}</p><h2 \
			 id='faq'>FAQ</h2><p>{PROSE}</p>"
		);
		let contents = format!("<div class='toc'><p>Contents</p>{list}</div>{sections}");
		let output = selected(&page_with(&contents), reader);
		assert!(!output.contains("Introduction to the toolkit"));
		assert!(!output.contains("Contents"));
		let introduced = format!("<p>The sections are:</p>{list}{sections}");
		assert!(selected(&page_with(&introduced), reader).contains("Introduction to the toolkit"));
	}

	#[test]
	fn reader_falls_back_to_a_noscript_copy_of_an_empty_app_shell() {
		let prose = PROSE.repeat(8);
		let html = format!(
			"<html><body><main \
			 id='app'></main><noscript><h1>Eval</h1><p>{prose}</p></noscript></body></html>"
		);
		assert!(selected(&html, reader).contains(prose.trim()));
		let gate = "<html><body><main id='app'></main><noscript><p>Please enable \
		            JavaScript.</p></noscript></body></html>";
		assert!(!selected(gate, reader).contains("enable"));
	}

	#[test]
	fn reader_drops_menus_top_bars_and_version_badges_by_name() {
		let output = selected(
			&page_with(
				"<div id='menu'><p>Pins and index</p></div><div class='topbar'>MY ACCOUNT</div><span \
				 class='theme-doc-version-badge'>Version: 1.13</span>",
			),
			reader,
		);
		for noise in ["Pins", "MY ACCOUNT", "Version:"] {
			assert!(!output.contains(noise), "{noise} in {output}");
		}
	}

	#[test]
	fn reader_with_reachable_reveals_disclosures_but_not_hidden_chrome() {
		let html = page_with(
			"<details><summary>More</summary><p>Hidden explanation.</p></details><div \
			 style='display:none'><a href='/policy'>Policy and \
			 Safety</a></div><details><summary>caches</summary><ul><li><a \
			 href='/x'>Archive</a></li></ul></details><footer hidden>© 2026 Corp</footer>",
		);
		let doc = parse(&html).unwrap();
		let selection = reader(&doc, Hidden::Reachable);
		let output = walk(&doc, &selection.dropped, selection.root)
			.filter_map(|(_, node)| match node {
				Node::Text(text) => Some(text),
				Node::Tag(_) => None,
			})
			.collect::<String>();
		assert!(output.contains("Hidden explanation."));
		for noise in ["Policy", "Archive", "2026 Corp"] {
			assert!(!output.contains(noise), "{noise} in {output}");
		}
	}

	#[test]
	fn reader_with_reachable_expands_collapsed_content_but_not_collapsed_menus() {
		let html = page_with(
			"<button aria-expanded='false'>Item details</button><div \
			 style='display:none'><table><tr><td>Brand</td><td>Wakefit</td></tr></table></\
			 div><button aria-expanded='false'>Menu</button><div hidden><a href='/a'>Shop</a> <a \
			 href='/b'>Account</a></div><div hidden><p>Access requires \
			 authorization.</p></div><template><p>Template-only claim</p></template>",
		);
		let doc = parse(&html).unwrap();
		let text = |hidden| {
			let selection = reader(&doc, hidden);
			walk(&doc, &selection.dropped, selection.root)
				.filter_map(|(_, node)| match node {
					Node::Text(text) => Some(text),
					Node::Tag(_) => None,
				})
				.collect::<Vec<_>>()
				.join(" ")
		};
		let reachable = text(Hidden::Reachable);
		assert!(reachable.contains("Brand Wakefit"), "{reachable}");
		for chrome in ["Shop", "authorization", "Template-only"] {
			assert!(!reachable.contains(chrome), "{chrome} in {reachable}");
		}
		assert!(!text(Hidden::Drop).contains("Wakefit"));
	}

	#[test]
	fn reader_keeps_trailing_cards_but_drops_trailing_bars_and_links() {
		let output = selected(
			&page_with(
				"<pre>diff body</pre><ul><li><b>Sorted by:</b> <a href='d'>[ date ]</a> <a href='t'>[ \
				 thread ]</a> <a href='s'>[ subject ]</a></li></ul><hr><a href='/list'>More \
				 information about the list</a>",
			),
			reader,
		);
		assert!(!output.contains("[ thread ]"), "{output}");
		assert!(!output.contains("More information"));
		let output = selected(
			&page_with(
				"<p>Last paragraph.</p><div><a href='/a'><div>Embeddings</div><div>A vector \
				 representation of an input.</div></a><a href='/b'><div>Chat</div><div>Replies to \
				 messages.</div></a></div>",
			),
			reader,
		);
		assert!(output.contains("A vector representation of an input."));
	}

	#[test]
	fn reader_drops_a_field_label_with_its_field_but_keeps_other_labels() {
		let output = selected(
			&page_with(
				"<div><span>Version:</span><span><select><option>1.0</option></select></span></\
				 div><label for='c'>Billing cycle</label><select \
				 id='c'><option>Monthly</option></select>",
			),
			reader,
		);
		assert!(!output.contains("Version:"));
		assert!(output.contains("Billing cycle"));
	}

	#[test]
	fn reader_drops_subscription_prompts_and_promo_bars() {
		let html = format!(
			"<html><body><div class='sticky top-0'><p>Enrollment is open! <a href='/course'>Course \
			 page</a></p></div><main><h1>Title</h1><p>{}</p><div class='blog-feeds'><div>Subscribe \
			 to: <a href='/feed'>Posts (Atom)</a></div></div></main></body></html>",
			PROSE.repeat(4)
		);
		let output = selected(&html, reader);
		assert!(!output.contains("Enrollment"), "{output}");
		assert!(!output.contains("Posts (Atom)"));
	}

	#[test]
	fn reader_drops_link_sidebars_but_keeps_prose_sidebars() {
		let output = selected(
			&page_with(
				"<div class='cart-sidebar'><a href='/a'>Europe servers</a> <a href='/b'>Asia \
				 servers</a></div><div class='sidebarSection'><p>Empowering everyone to build \
				 software.</p><a href='/s'>12k stars</a></div>",
			),
			reader,
		);
		assert!(!output.contains("Europe servers"));
		assert!(output.contains("Empowering everyone"));
	}

	#[test]
	fn reader_drops_a_repeated_rail_of_short_labels() {
		let rail = "<div><p>Menu</p><p>Crystal Dumplings</p><p>Har Gao</p><p>Siu Mai</p><p>Xiao \
		            Long Bao</p><p>Pork Gyoza</p></div>";
		let dishes =
			"<h3>Siu Mai</h3><p>Pork and prawn dumplings, steamed to order and served in fours.</p>";
		let output = selected(&page_with(&format!("{rail}{dishes}{rail}")), reader);
		assert_eq!(output.matches("Siu Mai").count(), 1, "{output}");
		assert!(output.contains("Pork and prawn"));
		let output = selected(&page_with(&format!("{rail}{dishes}")), reader);
		assert!(output.contains("Crystal Dumplings"));
	}

	#[test]
	fn reader_keeps_labelled_selects_but_not_pickers() {
		let output = selected(
			&page_with(
				"<form><div><label for='ram'>Memory</label><select id='ram'><option>128 GB \
				 RAM</option></select></div><label>Plan <select><option \
				 selected>Monthly</option></select></label><select><option>Europe</option></\
				 select><label for='v'>Version:</label><select id='v' \
				 name='version'><option>latest</option></select></form><header><label \
				 for='h'>Size</label><select id='h'><option>Large</option></select></header>",
			),
			reader,
		);
		assert!(output.contains("128 GB RAM"), "{output}");
		assert!(output.contains("Monthly"));
		for noise in ["Europe", "latest", "Version:", "Large"] {
			assert!(!output.contains(noise), "{noise} in {output}");
		}
	}

	#[test]
	fn reader_drops_a_bar_parked_off_screen() {
		let output = selected(
			&format!(
				"<html><body><div style='opacity:0;transform:translateY(-100%)'><p>Enrollment is \
				 open! <a href='/course'>Course page</a></p></div><p>{}</p></body></html>",
				PROSE.repeat(4)
			),
			reader,
		);
		assert!(!output.contains("Enrollment"), "{output}");
	}

	#[test]
	fn reader_does_not_narrow_past_a_page_heading_the_title_misses() {
		let rows = (0..40).fold(String::new(), |mut rows, i| {
			let _ = write!(rows, "<tr><td>icon-{i}.svg</td><td>image/svg+xml</td><td>2 kB</td></tr>");
			rows
		});
		let html = format!(
			"<html><head><title>Site</title></head><body><main><header><h1>pkg-name</h1><p>A package \
			 of brand icons.</p></header><main><table><thead \
			 class='hidden'><tr><th>Filename</th></tr></thead><tbody>{rows}</tbody></table></main></\
			 main></body></html>"
		);
		let output = selected(&html, reader);
		for kept in ["pkg-name", "A package of brand icons.", "Filename", "icon-39.svg"] {
			assert!(output.contains(kept), "{kept} missing from {output}");
		}
	}

	#[test]
	fn reader_restores_a_hero_standfirst_and_date_with_its_heading() {
		let html = format!(
			"<html><head><title>Blog</title></head><body><section><div><h1>Incident \
			 report</h1><p>During a routine evaluation the institute identified an incident worth \
			 sharing.</p><div>— Aug 4, \
			 2026</div></div></section><article><p>{}</p></article></body></html>",
			PROSE.repeat(4)
		);
		let output = selected(&html, reader);
		assert!(output.starts_with("Incident report"), "{output}");
		assert!(output.contains("During a routine evaluation"));
		assert!(output.contains("Aug 4, 2026"));
	}

	#[test]
	fn reader_keeps_the_name_of_an_inline_widget_in_a_sentence() {
		let output = selected(
			&page_with(
				"<p>Disable it with <span class='setting'><span class='setting-dropdown'><span \
				 class='setting-link-main'>terminal.shell.enabled</span><button>v</button><span \
				 role='menu'>Open in editor</span></span></span> set to false.</p>",
			),
			reader,
		);
		assert!(output.contains("terminal.shell.enabled"), "{output}");
		assert!(!output.contains("Open in editor"));
	}

	#[test]
	fn reader_keeps_a_link_row_in_an_article_but_not_a_bar_outside() {
		let html = format!(
			"<html><body><div><a href='/'>new</a> | <a href='/past'>past</a> | <a \
			 href='/ask'>ask</a></div><article><p>{}</p><p><a href='/demo'>Demo</a> | <a \
			 href='/repo'>Repository</a> | <a href='/paper'>Paper</a></p></article></body></html>",
			PROSE.repeat(4)
		);
		let output = selected(&html, reader);
		assert!(output.contains("Paper"), "{output}");
		assert!(!output.contains("past"));
	}

	#[test]
	fn reader_restores_a_byline_from_a_post_footer_without_its_share_row() {
		let output = selected(
			&format!(
				"<html><body><article class='post'><p>{}</p><div class='post-footer'><div><span \
				 class='post-author vcard'>Posted by Ann</span> <span class='post-timestamp'>at \
				 09:57</span> <a class='share-button' href='/s'>Share to \
				 X</a></div></div></article></body></html>",
				PROSE.repeat(4)
			),
			reader,
		);
		assert!(output.contains("Posted by Ann"), "{output}");
		assert!(output.contains("at 09:57"));
		assert!(!output.contains("Share to X"));
	}

	#[test]
	fn reader_brings_back_footnotes_the_article_links_to() {
		let html = format!(
			"<html><body><main><article><p>{}<a href='#footnote-1'>1</a></p></article><div \
			 class='notes'><div id='footnote-1'>Prices apply after the \
			 period.</div></div></main></body></html>",
			PROSE.repeat(6)
		);
		assert!(selected(&html, reader).contains("Prices apply after the period."));
	}

	#[test]
	fn reader_drops_labels_left_by_their_controls_and_comment_prompts() {
		let output = selected(
			&page_with(
				"<div><h2>Reply via email to</h2><form><button>Ann</button></form></div><div \
				 class='continue'><a class='comment-reply'>Add \
				 comment</a></div><article><footer><p><span>Filed under:</span> <a \
				 href='/t'>Gemini</a></p><p>Author: Cursor Team</p></footer></article>",
			),
			reader,
		);
		for noise in ["Reply via email", "Add comment", "Filed under:", "Gemini"] {
			assert!(!output.contains(noise), "{noise} in {output}");
		}
		assert!(output.contains("Author: Cursor Team"), "{output}");
	}

	#[test]
	fn reader_keeps_text_tab_labels_but_not_button_tabs() {
		let output = selected(
			&page_with(
				"<ul role='tablist'><li role='tab'>200</li><li role='tab'>404</li></ul><div \
				 role='tabpanel'><p>Successful response.</p></div><div role='tablist'><button \
				 role='tab'>Python</button></div>",
			),
			reader,
		);
		assert!(output.contains("404"), "{output}");
		assert!(!output.contains("Python"));
	}

	#[test]
	fn reader_drops_view_all_card_grids_polls_but_not_label_hidden_fields() {
		let output = selected(
			&page_with(
				"<div class='field field--label-hidden'><p>Supported models list.</p></div><div><div \
				 class='d-flex'><h2>More Restaurants</h2><a href='/r'>View All</a></div><div><h3><a \
				 href='/x'>Other place</a></h3><p>An excerpt about the other place and its \
				 food…</p></div></div><div class='block-poll'><h2>Which brand is \
				 easiest?</h2><p>Dell</p></div>",
			),
			reader,
		);
		assert!(output.contains("Supported models list."));
		for noise in ["More Restaurants", "Other place", "Which brand"] {
			assert!(!output.contains(noise), "{noise} in {output}");
		}
	}

	#[test]
	fn reader_drops_image_maps_but_leaves_other_alt_less_images_to_the_writer() {
		let html = page_with(
			"<img src='diagram.png'><img src='s.gif' height='1' width='40'><img src='nav.gif' \
			 usemap='#nav' ismap>",
		);
		let doc = parse(&html).unwrap();
		let selection = reader(&doc, Hidden::Drop);
		let shown: Vec<&str> = walk(&doc, &selection.dropped, selection.root)
			.filter_map(|(_, node)| match node {
				Node::Tag(tag) if tag.name() == "img" => tag.attr("src"),
				_ => None,
			})
			.collect();
		assert_eq!(shown, ["diagram.png", "s.gif"]);
	}

	#[test]
	fn full_keeps_every_visible_landmark() {
		let output = selected("<nav>Menu</nav><main>Body</main><footer>Copyright</footer>", full);
		assert_eq!(output, "Menu Body Copyright");
	}

	#[test]
	fn reader_all_drops_sign_in_links_inside_template() {
		let doc = parse("<ul>lead <template><a title=\"t&amp;1\">Sign in ").unwrap();
		let selection = reader(&doc, Hidden::All);
		let out = crate::write::markdown::write(&doc, &selection, None, true);
		assert_eq!(out, "");
	}
}
