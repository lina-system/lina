// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Random input, the same for every run of a seed, checked against models that are slow and plain.

mod histories;
mod mail;
mod redaction;
mod text;

/// SplitMix64. A failing case names its seed.
struct Random(u64);

impl Random {
    fn word(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut word = self.0;
        word = (word ^ (word >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        word = (word ^ (word >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        word ^ (word >> 31)
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.word() % limit as u64) as usize
    }

    fn pick<T: Clone>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())].clone()
    }

    /// Up to `most` pieces, where a wrong cut or a missing escape shows.
    fn text(&mut self, most: usize) -> String {
        const PIECES: [&str; 20] = [
            "a",
            "0",
            " ",
            "\n",
            "\r\n",
            "\t",
            "\0",
            "\u{1f}",
            "\u{7f}",
            "\"",
            "\\",
            "\\u0041",
            "/",
            "한",
            "\u{1112}\u{1161}",
            "é",
            "😀",
            "\u{2028}",
            "\u{ffff}",
            "\u{10ffff}",
        ];
        (0..self.below(most + 1))
            .map(|_| self.pick(&PIECES))
            .collect()
    }
}
