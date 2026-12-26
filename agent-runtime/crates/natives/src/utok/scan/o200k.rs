//! tiktoken `o200k_base` split pattern as a codepoint scanner.
//!
//! Reference (tiktoken-rs 0.7.0 / openai/tiktoken `openai_public`):
//! ```text
//! [^\r\n\p{L}\p{N}]?[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]*[\p{Ll}\p{Lm}\p{Lo}\p{M}]+(?i:'s|'t|'re|'ve|'m|'ll|'d)?
//! |[^\r\n\p{L}\p{N}]?[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]+[\p{Ll}\p{Lm}\p{Lo}\p{M}]*(?i:'s|'t|'re|'ve|'m|'ll|'d)?
//! |\p{N}{1,3}
//! | ?[^\s\p{L}\p{N}]+[\r\n/]*
//! |\s*[\r\n]+
//! |\s+(?!\S)
//! |\s+
//! ```

use xutf::Unit;

use super::{case_word_end, cls, contraction_end, decode_at, digits_end, punct_end, ws_end};

/// End of the piece starting at `pos` (`pos < units.len()`).
#[inline]
pub fn next_piece<U: Unit>(units: &[U], pos: usize) -> usize {
	if let Some(e) = case_word_end(units, pos, cls::in_upper_set, cls::in_lower_set) {
		return contraction_end(units, e);
	}
	if let Some(e) = digits_end(units, pos, 3) {
		return e;
	}
	if let Some(e) = punct_end(units, pos, true) {
		return e;
	}
	if let Some(e) = ws_end(units, pos) {
		return e;
	}
	// Unreachable for real input (the alternates cover every codepoint);
	// isolate one codepoint so the scan always advances.
	pos + decode_at(units, pos).map_or(1, |(_, n)| n)
}
