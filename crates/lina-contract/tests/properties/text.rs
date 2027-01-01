// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! JSON, hex, ids and digests: what is written reads back, and nothing else is read.

use std::collections::BTreeSet;
use std::fmt::Write;

use lina_contract::digest::{blocks, sha256};
use lina_contract::hex::{hex, unhex};
use lina_contract::json::Json;
use lina_contract::uuid::Uuid;

use crate::Random;

fn value(random: &mut Random, depth: usize) -> Json {
    match random.below(if depth == 0 { 5 } else { 7 }) {
        0 => Json::Null,
        1 => Json::Bool(random.below(2) == 0),
        2 => Json::Int(random.word() as i64 >> random.below(64)),
        3 => {
            let any = f64::from_bits(random.word());
            Json::Float(random.pick(&[any, any, 1e300, f64::INFINITY, f64::NAN]))
        }
        4 => Json::Text(random.text(8)),
        5 => Json::List(
            (0..random.below(5))
                .map(|_| value(random, depth - 1))
                .collect(),
        ),
        _ => {
            let names: BTreeSet<_> = (0..random.below(5)).map(|_| random.text(3)).collect();
            let fields = names
                .into_iter()
                .map(|name| (name, value(random, depth - 1)));
            Json::Object(fields.collect())
        }
    }
}

/// A whole `Float` is written like an `Int`, and no JSON number is infinite.
fn same(written: &Json, read: &Json) -> bool {
    match (written, read) {
        (Json::Float(a), Json::Float(b)) => a == b,
        (Json::Float(a), Json::Int(b)) => *a == *b as f64,
        (Json::Float(a), Json::Null) => !a.is_finite(),
        (Json::List(a), Json::List(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Json::Object(a), Json::Object(b)) => {
            let fields = || a.iter().zip(b);
            a.len() == b.len() && fields().all(|(a, b)| a.0 == b.0 && same(&a.1, &b.1))
        }
        _ => written == read,
    }
}

#[test]
fn json_reads_back_what_it_wrote() {
    for seed in 0..50_000 {
        let json = value(&mut Random(seed), 4);
        let text = json.to_string();
        let read = Json::parse(&text);
        assert!(
            read.as_ref().is_some_and(|read| same(&json, read)),
            "{seed}: {text}"
        );
        assert_eq!(read.unwrap().to_string(), text, "{seed}");
        assert!(
            !text.bytes().any(|byte| byte < b' '),
            "{seed}: a line of its own"
        );
    }
}

#[test]
fn every_character_survives_raw_and_escaped() {
    for c in '\0'..=char::MAX {
        let text = Json::Text(format!("a{c}b"));
        assert_eq!(Json::parse(&text.to_string()), Some(text.clone()), "{c:?}");
        let raw = Json::parse(&format!("\"{c}\""));
        let special = c < ' ' || c == '"' || c == '\\';
        assert_eq!(raw, (!special).then(|| Json::Text(c.into())), "{c:?}");
        let units: String = (c.encode_utf16(&mut [0; 2]).iter())
            .map(|unit| format!("\\u{unit:04X}"))
            .collect();
        assert_eq!(Json::parse(&format!("\"a{units}b\"")), Some(text), "{c:?}");
    }
    for half in 0xd800..0xe000 {
        for rest in ["", "x", "\\n", "\\u0041", "\\ud800", "\\u", "한"] {
            let text = format!("\"\\u{half:04x}{rest}\"");
            assert_eq!(Json::parse(&text), None, "{text}");
        }
    }
}

/// The grammar of RFC 8259, section 6, one part after another.
fn is_number(text: &str) -> bool {
    fn digits(text: &str) -> Option<&str> {
        let rest = text.trim_start_matches(|c: char| c.is_ascii_digit());
        (rest.len() < text.len()).then_some(rest)
    }
    let text = text.strip_prefix('-').unwrap_or(text);
    let whole = text.strip_prefix('0').or_else(|| digits(text));
    let fraction = whole.and_then(|rest| rest.strip_prefix('.').map_or(Some(rest), digits));
    let exponent = fraction.and_then(|rest| match rest.strip_prefix(['e', 'E']) {
        Some(rest) => digits(rest.strip_prefix(['+', '-']).unwrap_or(rest)),
        None => Some(rest),
    });
    exponent == Some("")
}

#[test]
fn a_number_is_read_exactly_when_the_grammar_has_it() {
    let mut all = vec![String::new()];
    for length in 1..=6 {
        all = (all.iter())
            .flat_map(|start| "019-+.e".chars().map(move |c| format!("{start}{c}")))
            .collect();
        for text in &all {
            let read = Json::parse(text);
            // `9e99999` is a number that no `f64` holds.
            let fits = text.parse().is_ok_and(f64::is_finite);
            assert_eq!(read.is_some(), is_number(text) && fits, "{length}: {text}");
            if let Some(read) = read {
                assert!(same(&Json::Float(text.parse().unwrap()), &read), "{text}");
            }
        }
    }
}

#[test]
fn broken_json_is_refused_without_a_panic() {
    const TOKENS: [&str; 24] = [
        "{", "}", "[", "]", ",", ":", "\"", "\\", "\\u", "\\ud83d", "\\ude00", "00", "1", "-",
        ".5", "e9", "null", "true", "fals", " ", "\n", "\"a\"", "한", "\0",
    ];
    for seed in 0..300_000 {
        let random = &mut Random(seed);
        let text: String = (0..random.below(12))
            .map(|_| random.pick(&TOKENS))
            .collect();
        if let Some(read) = Json::parse(&text) {
            let again = Json::parse(&read.to_string());
            assert!(
                again.is_some_and(|again| same(&read, &again)),
                "{seed}: {text}"
            );
        }
    }
    for seed in 0..20_000 {
        let random = &mut Random(seed);
        let text = Json::List(vec![value(random, 3)]).to_string();
        let cut = (0..text.len()).filter(|&at| text.is_char_boundary(at));
        let cut = random.pick(&cut.collect::<Vec<_>>());
        assert_eq!(Json::parse(&text[..cut]), None, "{seed}: {text} at {cut}");
    }
    for after in ["x", "1", ",", "]", "\"", "\0", "\u{a0}"] {
        assert_eq!(Json::parse(&format!("[] {after}")), None, "{after:?}");
    }
    for open in ["[", "{\"a\":", "[{\"a\":"] {
        assert_eq!(Json::parse(&open.repeat(1_000_000)), None);
    }
}

#[test]
fn an_object_is_read_exactly_when_no_field_repeats() {
    for seed in 0..20_000 {
        let random = &mut Random(seed);
        let names: Vec<_> = (0..random.below(8)).map(|_| random.below(20)).collect();
        // The same name may be written in two ways.
        let field = |name: &usize| match name % 2 {
            0 => format!("\"{}\":1", char::from(b'a' + *name as u8)),
            _ => format!("\"\\u{:04x}\":1", b'a' as usize + name),
        };
        let again = random.below(2) == 0 && !names.is_empty();
        let mut fields: Vec<_> = names.iter().map(field).collect();
        if again {
            fields.push(format!("\"\\u{:04x}\":1", b'a' as usize + names[0]));
        }
        let unique = names.iter().collect::<BTreeSet<_>>().len() == fields.len();
        let text = format!("{{{}}}", fields.join(","));
        let read = Json::parse(&text);
        assert_eq!(read.is_some(), unique, "{seed}: {text}");
        if let Some(Json::Object(read)) = read {
            let order = names
                .iter()
                .map(|name| char::from(b'a' + *name as u8).to_string());
            assert!(
                read.into_iter().map(|(name, _)| name).eq(order),
                "{seed}: {text}"
            );
        }
    }
}

/// Every text that differs from `text` in one place, by one of these characters or none.
fn damaged(text: &str) -> impl Iterator<Item = String> {
    let places = (0..text.len()).flat_map(|at| {
        ["", "0", "a", "F", "g", "+", "-", " ", "00", "é", "한"].map(|new| (at, new))
    });
    places.map(move |(at, new)| format!("{}{new}{}", &text[..at], &text[at + 1..]))
}

fn all_hex(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[test]
fn a_hash_reads_back_and_only_64_digits_are_one() {
    for seed in 0..200 {
        let random = &mut Random(seed);
        let bytes: Vec<u8> = (0..random.below(100))
            .map(|_| random.word() as u8)
            .collect();
        let plain = bytes.iter().fold(String::new(), |mut text, byte| {
            write!(text, "{byte:02x}").unwrap();
            text
        });
        assert_eq!(hex(&bytes), plain, "{seed}");

        let hash: [u8; 32] = std::array::from_fn(|_| random.word() as u8);
        let text = hex(&hash);
        assert_eq!(unhex(&text), Some(hash), "{seed}");
        assert_eq!(unhex(&text.to_uppercase()), Some(hash), "{seed}");
        for text in damaged(&text) {
            let read = unhex(&text);
            assert_eq!(read.is_some(), text.len() == 64 && all_hex(&text), "{text}");
            assert!(
                read.is_none_or(|read| hex(&read) == text.to_lowercase()),
                "{text}"
            );
        }
    }
}

#[test]
fn an_id_reads_back_and_has_one_short_form() {
    for seed in 0..200 {
        let id = Uuid::derived("id", Uuid::NIL, seed);
        let (text, simple) = (id.to_string(), id.simple());
        assert_eq!(simple, hex(&id.bytes()));
        assert_eq!(text.replace('-', ""), simple);
        assert_eq!((&text[14..15], text.len()), ("4", 36), "a version 4 id");
        assert!("89ab".contains(&text[19..20]), "{text}");
        assert_eq!(Uuid::parse(&text), Some(id));
        assert_eq!(Uuid::parse(&text.to_uppercase()), Some(id));
        assert_eq!(Uuid::from_simple(&simple), Some(id));
        for text in damaged(&text) {
            let digits = text.replace('-', "");
            let hyphens: Vec<_> = text.match_indices('-').map(|(at, _)| at).collect();
            let right = text.len() == 36 && hyphens == [8, 13, 18, 23] && all_hex(&digits);
            let read = Uuid::parse(&text).map(|id| id.to_string());
            assert_eq!(read, right.then(|| text.to_lowercase()), "{text}");
        }
        for text in damaged(&simple) {
            let right = text.len() == 32 && all_hex(&text) && text == text.to_lowercase();
            let read = Uuid::from_simple(&text).map(Uuid::simple);
            assert_eq!(read, right.then(|| text.clone()), "{text}");
        }
    }
    let nil = "00000000-0000-0000-0000-000000000000";
    assert_eq!(
        (Uuid::NIL.to_string().as_str(), Uuid::parse(nil)),
        (nil, Some(Uuid::NIL))
    );
}

#[test]
fn a_digest_is_right_for_every_length_of_the_last_block() {
    let data: Vec<u8> = (0..300).map(|i| i as u8).collect();
    let mut all = vec![];
    for length in 0..data.len() {
        // The mark and the length of the text take nine bytes.
        assert_eq!(blocks(&data[..length]).len(), (length + 9).div_ceil(64));
        all.extend(sha256(&data[..length]));
    }
    // From Python's `hashlib`, over the digests of all 300 lengths.
    assert_eq!(
        hex(&sha256(&all)),
        "df90175783c44235cf6aefd935a2c2747f42399416d16789ece339f1fd26d835"
    );
}
