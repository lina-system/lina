//! `SentencePiece` BPE inference over an embedded `ModelProto` or Hugging Face
//! `tokenizer.json` BPE table (the Gemma family's format): identity
//! normalization with spaces stored as `▁`, frozen `USER_DEFINED` / added
//! pieces matched leftmost-longest, rank-ordered merges and byte fallback. No
//! dummy prefix, trimming or Unicode normalization; callers apply any text
//! rules first. Used by [`super::gemma3`], [`super::gemma4`], and
//! [`super::gemini4`].

use std::{
	borrow::Cow,
	cell::RefCell,
	cmp::Reverse,
	collections::{BinaryHeap, HashMap, HashSet},
	fmt,
};

use aho_corasick::{AhoCorasick, MatchKind};
use prost::Message;
use serde::{
	Deserialize, Deserializer,
	de::{self, MapAccess, SeqAccess, Visitor},
};

use crate::{
	utils::Fx,
	utok::bpe::{self, ShortKey},
};

type FxMap<K, V> = HashMap<K, V, Fx>;

const SCRATCH_CAP_LIMIT: usize = 16 * 1024;

// Only the inference vocabulary is read; each asset's trainer/normalizer
// flags are fixed by its pinned hash.
#[derive(Message)]
struct ModelProto {
	#[prost(message, repeated, tag = "1")]
	pieces: Vec<Piece>,
}

#[derive(Message)]
struct Piece {
	#[prost(string, tag = "1")]
	text:  String,
	#[prost(float, tag = "2")]
	score: f32,
	#[prost(int32, optional, tag = "3")]
	kind:  Option<i32>, // proto2 default: NORMAL (1)
}

/// A decoded `SentencePiece` BPE vocabulary.
pub(super) struct Spm {
	/// Short pieces (≤15 bytes) stored inline as packed keys to avoid pointer
	/// chasing on the merge hot path.
	short:            FxMap<ShortKey, (u32, u32)>,
	/// Longer pieces (>15 bytes).
	long:             FxMap<Box<str>, (u32, u32)>,
	/// Fast single-byte ASCII id table (`u32::MAX` when absent).
	ascii_id:         [u32; 128],
	/// Fast 2-byte ASCII pair merge rank table (`u32::MAX` when unmergeable).
	ascii_pair:       Box<[u32]>,
	special:          AhoCorasick,
	special_ids:      Vec<u32>,
	/// Common first byte of all `special` tokens, allowing a cheap byte scan to
	/// skip Aho-Corasick when no added token can start in the input.
	special_trigger:  Option<u8>,
	/// True when no mergeable token mixes `\n` with any other byte, so runs of
	/// `\n` and non-`\n` can be merged independently in L1-sized chunks.
	split_on_newline: bool,
	bytes:            [u32; 256],
}

impl Spm {
	fn build(
		normal: FxMap<Box<str>, (u32, u32)>,
		special: Vec<Box<str>>,
		special_ids: Vec<u32>,
		bytes: &[u32; 256],
	) -> Self {
		let split_on_newline = normal.iter().all(|(k, &(rank, _))| {
			rank == u32::MAX
				|| !k.as_bytes().contains(&b'\n')
				|| k.as_bytes().iter().all(|&b| b == b'\n')
		});
		let mut ascii_id = [u32::MAX; 128];
		let mut ascii_pair = vec![u32::MAX; 128 * 128].into_boxed_slice();
		let mut short = FxMap::with_capacity_and_hasher(normal.len(), Fx::default());
		let mut long = FxMap::default();
		for (k, val) in normal {
			match *k.as_bytes() {
				[b] if b < 128 => ascii_id[usize::from(b)] = val.1,
				[b0, b1] if b0 < 128 && b1 < 128 => {
					ascii_pair[(usize::from(b0) << 7) | usize::from(b1)] = val.0;
				},
				_ => {},
			}
			if let Some(sk) = bpe::pack(k.as_bytes()) {
				short.insert(sk, val);
			} else {
				long.insert(k, val);
			}
		}
		let special_trigger = special
			.first()
			.and_then(|s| s.as_bytes().first().copied())
			.filter(|&first| special.iter().all(|s| s.as_bytes().first() == Some(&first)));
		let special = AhoCorasick::builder()
			.match_kind(MatchKind::LeftmostLongest)
			.build(special.iter().map(|s| s.as_bytes()))
			.expect("invalid user-defined symbols");
		Self {
			short,
			long,
			ascii_id,
			ascii_pair,
			special,
			special_ids,
			special_trigger,
			split_on_newline,
			bytes: *bytes,
		}
	}

	/// Decode a zstd-compressed `ModelProto`. NORMAL scores must not increase
	/// in ID order, so a min-heap by score rank is `SentencePiece`'s max-heap
	/// by score.
	///
	/// # Panics
	/// On a corrupt asset, unordered scores, an unsupported piece kind or an
	/// incomplete byte-fallback table.
	pub(super) fn load(compressed: &[u8]) -> Self {
		let raw = zstd::decode_all(compressed).expect("invalid compressed SentencePiece model");
		let proto = ModelProto::decode(&*raw).expect("invalid SentencePiece ModelProto");
		drop(raw);
		let mut normal = FxMap::with_capacity_and_hasher(proto.pieces.len(), Fx::default());
		let mut special = Vec::new();
		let mut special_ids = Vec::new();
		let mut bytes = [u32::MAX; 256];
		let mut prev_score = f32::INFINITY;
		let mut rank = 0u32;
		for (id, piece) in proto.pieces.into_iter().enumerate() {
			let id = u32::try_from(id).expect("vocabulary fits u32");
			match piece.kind.unwrap_or(1) {
				1 | 4 => {
					// Literal ASCII spaces cannot occur in normalized text. Store ▁
					// as ASCII space in lookup keys instead of expanding spaces on
					// every call.
					if piece.text.contains(' ') {
						continue;
					}
					let key = if piece.text.contains('▁') {
						piece.text.replace('▁', " ")
					} else {
						piece.text
					};
					if piece.kind == Some(4) {
						special.push(key.into_boxed_str());
						special_ids.push(id);
					} else {
						assert!(piece.score <= prev_score, "unordered BPE scores");
						if piece.score < prev_score {
							rank += 1;
							prev_score = piece.score;
						}
						normal.insert(key.into_boxed_str(), (rank, id));
					}
				},
				2 | 3 | 5 => {}, // UNKNOWN, CONTROL and UNUSED are not ordinary vocabulary.
				6 => {
					let byte = u8::from_str_radix(&piece.text[3..5], 16).expect("invalid byte piece");
					bytes[usize::from(byte)] = id;
				},
				_ => panic!("unsupported SentencePiece piece kind"),
			}
		}
		assert!(!bytes.contains(&u32::MAX), "incomplete byte fallback");
		Self::build(normal, special, special_ids, &bytes)
	}

	/// Decode a zstd-compressed Hugging Face `tokenizer.json` BPE vocabulary
	/// (used by Gemma 4) directly into the fast [`Spm`] tables without pulling
	/// in the `tokenizers` crate.
	///
	/// # Panics
	/// On a corrupt asset or incomplete byte-fallback table.
	pub(super) fn load_hf_bpe(compressed: &[u8]) -> Self {
		let raw = zstd::decode_all(compressed).expect("invalid compressed Gemma 4 zstd frame");
		let parsed: HfTokenizer =
			serde_json::from_slice(&raw).expect("invalid embedded Gemma 4 tokenizer.json");
		drop(raw);

		let HfTokenizer { added_tokens, model } = parsed;
		let HfBpeModel { vocab, merges } = model;
		let mut special = Vec::with_capacity(added_tokens.len());
		let mut special_ids = Vec::with_capacity(added_tokens.len());
		let mut special_set = HashSet::with_capacity_and_hasher(added_tokens.len(), Fx::default());
		for tok in added_tokens {
			if tok.content.contains(' ') {
				continue;
			}
			let key = normalize_spiece(&tok.content).into_owned().into_boxed_str();
			special.push(key);
			special_ids.push(tok.id);
			special_set.insert(tok.id);
		}

		let mut normal = FxMap::with_capacity_and_hasher(vocab.entries.len(), Fx::default());
		for (key, id) in vocab.entries {
			if special_set.contains(&id) {
				continue;
			}
			if let Some(&rank) = merges.0.get(key.as_ref()) {
				normal.insert(key, (rank, id));
			} else if key.chars().nth(1).is_none() {
				// Single-char pieces stay in `normal` so the final emit loop
				// resolves them directly without byte fallback.
				normal.insert(key, (u32::MAX, id));
			}
		}
		assert!(!vocab.bytes.contains(&u32::MAX), "incomplete byte fallback");
		Self::build(normal, special, special_ids, &vocab.bytes)
	}

	/// Emit the ids of `text`, already normalized (spaces as ASCII space).
	pub(super) fn for_each_id(&self, text: &str, mut emit: impl FnMut(u32)) {
		thread_local! {
			static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch::default());
		}
		SCRATCH.with_borrow_mut(|scratch| {
			let check_special = self
				.special_trigger
				.is_none_or(|b| text.as_bytes().contains(&b));
			if check_special {
				let mut pos = 0;
				for m in self.special.find_iter(text.as_bytes()) {
					self.ordinary_chunked(&text[pos..m.start()], scratch, &mut emit);
					emit(self.special_ids[m.pattern().as_usize()]);
					pos = m.end();
				}
				self.ordinary_chunked(&text[pos..], scratch, &mut emit);
			} else {
				self.ordinary_chunked(text, scratch, &mut emit);
			}
			scratch.trim();
		});
	}

	fn ordinary_chunked(&self, text: &str, scratch: &mut Scratch, emit: &mut impl FnMut(u32)) {
		if !self.split_on_newline {
			self.ordinary(text, scratch, emit);
			return;
		}
		let bytes = text.as_bytes();
		let mut i = 0;
		while i < bytes.len() {
			let is_nl = bytes[i] == b'\n';
			let mut j = i + 1;
			while j < bytes.len() && (bytes[j] == b'\n') == is_nl {
				j += 1;
			}
			self.ordinary(&text[i..j], scratch, emit);
			i = j;
		}
	}

	#[inline]
	fn lookup(&self, piece: &str) -> Option<&(u32, u32)> {
		match bpe::pack(piece.as_bytes()) {
			Some(key) => self.short.get(&key),
			None => self.long.get(piece),
		}
	}

	#[inline]
	fn pair_rank(&self, piece: &str) -> u32 {
		if let &[b0, b1] = piece.as_bytes()
			&& b0 < 128
			&& b1 < 128
		{
			return self.ascii_pair[(usize::from(b0) << 7) | usize::from(b1)];
		}
		self.lookup(piece).map_or(u32::MAX, |&(rank, _)| rank)
	}

	fn ordinary(&self, text: &str, scratch: &mut Scratch, emit: &mut impl FnMut(u32)) {
		if text.is_empty() {
			return;
		}
		if let &[b] = text.as_bytes()
			&& b < 128
		{
			let id = self.ascii_id[usize::from(b)];
			if id != u32::MAX {
				emit(id);
				return;
			}
		}
		assert!(u32::try_from(text.len()).is_ok(), "input exceeds u32 offset range");
		let Scratch { symbols, agenda } = scratch;
		symbols.clear();
		agenda.clear();
		symbols.reserve(text.len().min(SCRATCH_CAP_LIMIT) + 1);
		for (i, (start, _)) in text.char_indices().enumerate() {
			let i = i as u32;
			symbols.push(Symbol { start: start as u32, prev: i.wrapping_sub(1), next: i + 1 });
		}
		let end = symbols.len() as u32;
		symbols[0].prev = end;
		symbols.push(Symbol { start: text.len() as u32, prev: end, next: end });

		let offer =
			|symbols: &[Symbol], agenda: &mut BinaryHeap<Reverse<(u32, u32, u32)>>, left: u32| {
				let right = symbols[left as usize].next;
				if right == end {
					return;
				}
				let start = symbols[left as usize].start as usize;
				let stop = symbols[symbols[right as usize].next as usize].start as usize;
				let rank = self.pair_rank(&text[start..stop]);
				if rank != u32::MAX {
					agenda.push(Reverse((rank, left, stop as u32)));
				}
			};
		for left in 0..end - 1 {
			offer(symbols, agenda, left);
		}
		while let Some(Reverse((_, left, stop))) = agenda.pop() {
			let right = symbols[left as usize].next;
			if right == end || symbols[symbols[right as usize].next as usize].start != stop {
				continue;
			}
			let next = symbols[right as usize].next;
			symbols[next as usize].prev = left;
			symbols[left as usize].next = next;
			symbols[right as usize].next = end; // retire this symbol and its pending pairs
			offer(symbols, agenda, symbols[left as usize].prev);
			offer(symbols, agenda, left);
		}

		let mut i = 0usize;
		let end = end as usize;
		while i < end {
			let next = symbols[i].next as usize;
			let start = symbols[i].start as usize;
			let stop = symbols[next].start as usize;
			let piece = &text[start..stop];
			let bytes = piece.as_bytes();
			if let &[b] = bytes
				&& b < 128
				&& self.ascii_id[usize::from(b)] != u32::MAX
			{
				emit(self.ascii_id[usize::from(b)]);
			} else if let Some(&(_, id)) = self.lookup(piece) {
				emit(id);
			} else {
				// Unknown unmerged scalars fall back to the bytes of normalized
				// UTF-8.
				let surface = if bytes == b" " {
					"▁".as_bytes()
				} else {
					bytes
				};
				for &byte in surface {
					emit(self.bytes[usize::from(byte)]);
				}
			}
			i = next;
		}
	}
}

struct Symbol {
	start: u32,
	prev:  u32,
	next:  u32,
}

// Candidate order: highest score, then leftmost symbol. The end offset
// distinguishes stale candidates if either half was subsequently extended.
#[derive(Default)]
struct Scratch {
	symbols: Vec<Symbol>,
	agenda:  BinaryHeap<Reverse<(u32, u32, u32)>>,
}

impl Scratch {
	fn trim(&mut self) {
		if self.symbols.capacity() > SCRATCH_CAP_LIMIT {
			self.symbols.clear();
			self.symbols.shrink_to(SCRATCH_CAP_LIMIT);
		}
		if self.agenda.capacity() > SCRATCH_CAP_LIMIT {
			self.agenda.clear();
			self.agenda.shrink_to(SCRATCH_CAP_LIMIT);
		}
	}
}

#[inline]
fn normalize_spiece(s: &str) -> Cow<'_, str> {
	if s.contains('▁') {
		Cow::Owned(s.replace('▁', " "))
	} else {
		Cow::Borrowed(s)
	}
}

#[inline]
fn push_normalized_spiece(out: &mut String, s: &str) {
	if s.contains('▁') {
		for (i, part) in s.split('▁').enumerate() {
			if i > 0 {
				out.push(' ');
			}
			out.push_str(part);
		}
	} else {
		out.push_str(s);
	}
}

#[inline]
fn parse_byte_piece(s: &str) -> Option<u8> {
	let hex = s.strip_prefix("<0x")?.strip_suffix('>')?;
	(hex.len() == 2)
		.then(|| u8::from_str_radix(hex, 16).ok())
		.flatten()
}

#[derive(Deserialize)]
struct HfTokenizer {
	#[serde(default)]
	added_tokens: Vec<HfAddedToken>,
	model:        HfBpeModel,
}

#[derive(Deserialize)]
struct HfAddedToken {
	id:      u32,
	content: String,
}

#[derive(Deserialize)]
struct HfBpeModel {
	vocab:  HfVocab,
	merges: HfMerges,
}

struct HfVocab {
	entries: Vec<(Box<str>, u32)>,
	bytes:   [u32; 256],
}

impl<'de> Deserialize<'de> for HfVocab {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		struct VocabVisitor;
		impl<'de> Visitor<'de> for VocabVisitor {
			type Value = HfVocab;

			fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
				f.write_str("a vocabulary object mapping token strings to u32 ids")
			}

			fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
				let mut entries = Vec::with_capacity(map.size_hint().unwrap_or(262_144));
				let mut bytes = [u32::MAX; 256];
				while let Some((raw_key, id)) = map.next_entry::<Cow<'de, str>, u32>()? {
					if let Some(b) = parse_byte_piece(&raw_key) {
						bytes[usize::from(b)] = id;
						continue;
					}
					if raw_key.contains(' ') {
						continue;
					}
					let key = normalize_spiece(&raw_key).into_owned().into_boxed_str();
					entries.push((key, id));
				}
				Ok(HfVocab { entries, bytes })
			}
		}
		deserializer.deserialize_map(VocabVisitor)
	}
}

struct HfMerges(FxMap<Box<str>, u32>);

impl<'de> Deserialize<'de> for HfMerges {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		struct MergePairSeed<'a>(&'a mut String);
		impl<'de> de::DeserializeSeed<'de> for MergePairSeed<'_> {
			type Value = bool;

			fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<bool, D::Error> {
				struct PairVisitor<'a>(&'a mut String);
				impl<'de> Visitor<'de> for PairVisitor<'_> {
					type Value = bool;

					fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
						f.write_str("a BPE merge pair as [a, b] or \"a b\"")
					}

					fn visit_str<E: de::Error>(self, v: &str) -> Result<bool, E> {
						let Some((a, b)) = v.split_once(' ') else {
							return Err(E::custom("merge string missing space separator"));
						};
						if a.contains(' ') || b.contains(' ') {
							return Ok(false);
						}
						self.0.clear();
						push_normalized_spiece(self.0, a);
						push_normalized_spiece(self.0, b);
						Ok(true)
					}

					fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
						let a: Cow<'de, str> = seq
							.next_element()?
							.ok_or_else(|| de::Error::invalid_length(0, &self))?;
						let b: Cow<'de, str> = seq
							.next_element()?
							.ok_or_else(|| de::Error::invalid_length(1, &self))?;
						if a.contains(' ') || b.contains(' ') {
							return Ok(false);
						}
						self.0.clear();
						push_normalized_spiece(self.0, &a);
						push_normalized_spiece(self.0, &b);
						Ok(true)
					}
				}
				deserializer.deserialize_any(PairVisitor(self.0))
			}
		}

		struct MergesVisitor;
		impl<'de> Visitor<'de> for MergesVisitor {
			type Value = HfMerges;

			fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
				f.write_str("a sequence of BPE merge pairs")
			}

			fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
				let mut ranks = FxMap::with_capacity_and_hasher(262_144, Fx::default());
				let mut scratch = String::with_capacity(64);
				let mut idx = 0u32;
				while let Some(ok) = seq.next_element_seed(MergePairSeed(&mut scratch))? {
					if ok && !ranks.contains_key(scratch.as_str()) {
						ranks.insert(scratch.as_str().into(), idx);
					}
					idx = idx
						.checked_add(1)
						.ok_or_else(|| de::Error::custom("merge count exceeds u32"))?;
				}
				Ok(HfMerges(ranks))
			}
		}
		deserializer.deserialize_seq(MergesVisitor)
	}
}
