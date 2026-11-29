use std::collections::HashSet;

use crate::model::ToolCall;

fn py_trim(raw: &str) -> &str {
    raw.trim_matches(|ch: char| ch.is_whitespace() || matches!(ch, '\u{001c}'..='\u{001f}'))
}

fn coalesce(raw: &str) -> &str {
    let value = py_trim(raw);
    if value.is_empty() {
        return "";
    }
    let primary = py_trim(value.split('|').next().unwrap_or_default());
    if primary.is_empty() { value } else { primary }
}

pub(crate) fn normalize(calls: &mut [ToolCall], taken: &mut HashSet<String>) {
    let repair_provider = calls.len() > 1
        && calls
            .iter()
            .all(|c| coalesce(&c.id).starts_with("chatcmpl-tool-"));
    let mut pre_taken = if repair_provider {
        taken.clone()
    } else {
        HashSet::new()
    };
    for (index, call) in calls.iter_mut().enumerate() {
        let primary = coalesce(&call.id);
        let base = if primary.is_empty() {
            short_hash(&format!(
                "{}:{}:{index}",
                call.function.name, call.function.arguments
            ))
        } else {
            primary.to_owned()
        };
        call.id = if repair_provider {
            unique(short_hash(&unique(base, &mut pre_taken)), taken)
        } else {
            unique(base, taken)
        };
    }
}

fn unique(base: String, taken: &mut HashSet<String>) -> String {
    if taken.insert(base.clone()) {
        return base;
    }
    for suffix in 2.. {
        let candidate = format!("{base}_d{suffix}");
        if taken.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!("there are fewer session rows than available suffixes")
}

// Python's deterministic_call_id and parallel provider-ID repair use the first
// six bytes of SHA-256. This private fingerprint needs no new Cargo dependency.
fn short_hash(seed: &str) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut padded = seed.as_bytes().to_vec();
    padded.push(0x80);
    padded.resize((padded.len() + 8).next_multiple_of(64) - 8, 0);
    padded.extend_from_slice(&(seed.len() as u64 * 8).to_be_bytes());
    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (word, bytes) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..64 {
            let (x, y) = (w[i - 15], w[i - 2]);
            let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
            let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for (word, k) in w.into_iter().zip(K) {
            let sum1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let t1 = h
                .wrapping_add(sum1)
                .wrapping_add((e & f) ^ (!e & g))
                .wrapping_add(k)
                .wrapping_add(word);
            let sum0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = sum0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            [a, b, c, d, e, f, g, h] = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }
    format!("call_{:08x}{:04x}", state[0], state[1] >> 16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Function;

    fn make_call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.to_owned(),
            function: Function {
                name: name.to_owned(),
                arguments: arguments.to_owned(),
            },
            ..ToolCall::default()
        }
    }

    #[test]
    fn short_hash_matches_python_sha256_across_block_boundaries() {
        for (len, expected) in [
            (0, "call_e3b0c44298fc"),
            (1, "call_ca978112ca1b"),
            (54, "call_a3f01b693925"),
            (55, "call_9f4390f8d30c"),
            (56, "call_b35439a4ac6f"),
            (57, "call_f13b2d724659"),
            (63, "call_7d3e74a05d7d"),
            (64, "call_ffe054fe7ae0"),
            (65, "call_635361c48bb9"),
            (118, "call_879dc4f05b19"),
            (119, "call_31eba51c313a"),
            (120, "call_2f3d335432c7"),
            (121, "call_e9615320128c"),
            (127, "call_c57e9278af78"),
            (128, "call_6836cf13bac4"),
            (129, "call_c12cb024a2e5"),
        ] {
            assert_eq!(short_hash(&"a".repeat(len)), expected, "len={len}");
        }
        assert_eq!(short_hash("abc"), "call_ba7816bf8f01");
        assert_eq!(
            short_hash(r#"read_file:{"path":"demo"}:0"#),
            "call_ee2ee516cf0c"
        );
        let mixed: String = (0..120u8).map(|i| char::from(b'a' + (i % 26))).collect();
        assert_eq!(short_hash(&mixed), "call_c9512b08619c");
    }

    #[test]
    fn normalize_aligns_with_python_on_pipe_suffixes_and_ascii_separators() {
        let mut taken = HashSet::from(["call_a".to_owned(), "chatcmpl-tool-1".to_owned()]);
        let mut calls = vec![
            make_call("|item", "read_file", "{}"),
            make_call("  |item  ", "read_file", "{}"),
            make_call("\u{001c}call_a\u{001f}|fc_1", "read_file", "{}"),
            make_call("\u{001c}\u{001d}\u{001e}\u{001f}", "read_file", "{}"),
        ];
        normalize(&mut calls, &mut taken);
        let expected_blank = short_hash("read_file:{}:3");
        assert_eq!(
            calls.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["|item", "|item_d2", "call_a_d2", expected_blank.as_str()]
        );

        let mut provider_calls = vec![
            make_call("\u{001f}chatcmpl-tool-1|fc_a", "read_file", "{}"),
            make_call("chatcmpl-tool-2|fc_b", "search_files", "{}"),
        ];
        normalize(&mut provider_calls, &mut taken);
        assert_eq!(
            provider_calls
                .iter()
                .map(|c| c.id.clone())
                .collect::<Vec<_>>(),
            vec![
                short_hash("chatcmpl-tool-1_d2"),
                short_hash("chatcmpl-tool-2"),
            ]
        );
    }
}
