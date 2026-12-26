//! The [Google Gen AI SDK](https://github.com/googleapis/python-genai/blob/main/google/genai/_local_tokenizer_loader.py)
//! selects `google/gemma-4-E4B-it` for its `gemma4` local tokenizer. The
//! embedded asset is [Google's tokenizer.json](https://huggingface.co/google/gemma-4-E4B-it/resolve/4ecc2ba63bcac23ba4a767fc87025b1450f84c9c/tokenizer.json),
//! unchanged apart from `zstd -19` compression. Uncompressed SHA-256:
//! `91d9cf86906f78e197021fda88214d448e5c120665d0243a8e776e046986c6bc`.
//! License: [Apache-2.0](https://ai.google.dev/gemma/docs/gemma_4_license).
//!
//! The tokenizer replaces ASCII spaces with `▁`, does not apply NFC, and uses
//! BPE with byte fallback. Literal added tokens (e.g. `<bos>` or `<|turn>`)
//! retain their IDs. We never insert framing tokens or apply a chat template.

use std::{borrow::Cow, sync::LazyLock};

use super::spm::Spm;

static MODEL: LazyLock<Spm> =
	LazyLock::new(|| Spm::load_hf_bpe(include_bytes!("../../data/gemma4.bin.zst")));

fn for_each_id(text: &str, emit: impl FnMut(u32)) {
	if text.is_empty() {
		return;
	}
	// Literal ▁ and ASCII space share the same normalized form.
	let text = if text.contains('▁') {
		Cow::Owned(text.replace('▁', " "))
	} else {
		Cow::Borrowed(text)
	};
	MODEL.for_each_id(&text, emit);
}

pub(super) fn count(text: &str) -> u32 {
	let mut n = 0;
	for_each_id(text, |_| n += 1);
	n
}

pub(super) fn encode(text: &str) -> Vec<u32> {
	let mut ids = Vec::new();
	for_each_id(text, |id| ids.push(id));
	ids
}

#[cfg(test)]
mod tests {
	use super::{count, encode};

	// Python tokenizers 0.23.3: Tokenizer.from_file(<pinned tokenizer.json>)
	// .encode(text, add_special_tokens=False).ids
	#[test]
	fn raw_counts() {
		for (text, expected) in [
			("", 0),
			("Hello, world!", 4),
			("  hello   world \t\r\n\n", 8),
			("é", 1),
			("e\u{301}", 2),
			("Ａ ﬁ \u{a0}", 5),
			("你好，世界！ 👩🏽\u{200d}💻", 9),
			("\0 hi 🫠\u{10ffff}", 8),
			("def f(x):\n    return x**2\n", 12),
			("<bos><eos>", 2),
			("x<|video|>y", 3),
		] {
			assert_eq!(count(text), expected, "{text:?}");
		}
	}

	#[test]
	fn literal_turn_markers_without_added_framing() {
		assert_eq!(encode("x<|turn>user\nhi<turn|>y"), [236_781, 105, 2364, 107, 2202, 106, 236_762]);
	}
}
