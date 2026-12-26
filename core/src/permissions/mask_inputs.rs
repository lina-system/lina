//! Runs the shared inputs of `contracts/masking/inputs.json` against [`redact::captured`]. The macOS helper runs its
//! Swift copy of the rules against the same file (`MaskInputTests.swift`).

use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;

use super::redact::{KEY_MASK, SECRET, captured};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    text: Vec<Piece>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Piece {
    Stays(String),
    Hidden { secret: Vec<String> },
    Either { either: String },
}

static INPUTS: LazyLock<Vec<Case>> = LazyLock::new(|| {
    let file = include_str!("../../../contracts/masking/inputs.json");
    serde_json::from_str::<Inputs>(file).unwrap().cases
});

impl Case {
    fn input(&self) -> String {
        let piece = |piece: &Piece| match piece {
            Piece::Stays(text) | Piece::Either { either: text } => text.clone(),
            Piece::Hidden { secret } => secret.concat(),
        };
        self.text.iter().map(piece).collect()
    }

    fn masked(&self, either: bool) -> String {
        let piece = |piece: &Piece| match piece {
            Piece::Stays(text) => text.clone(),
            Piece::Hidden { .. } => SECRET.to_owned(),
            Piece::Either { either: text } => if either { SECRET } else { text }.to_owned(),
        };
        self.text.iter().map(piece).collect()
    }
}

/// `text` with every form of a mask as [`SECRET`], and the masked lines of one key block as one.
fn one_mask(text: &str) -> String {
    static MASK: LazyLock<Regex> = LazyLock::new(|| {
        let key = regex::escape(KEY_MASK);
        Regex::new(&format!(r"«redacted:[^»]*»|\*\*\*|{key}(?:\n{key})*")).unwrap()
    });
    MASK.replace_all(text, SECRET).into_owned()
}

#[test]
fn every_shared_input_is_masked_as_it_says() {
    let wrong: Vec<String> = INPUTS
        .iter()
        .filter_map(|case| {
            let found = one_mask(&captured(&case.input()));
            let right = [true, false].iter().any(|&e| case.masked(e) == found);
            (!right).then(|| format!("{}: {found:?}", case.name))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The push check refuses a file with a finished key in it, so each one is written in parts.
#[test]
fn no_part_of_a_shared_input_is_a_finished_secret() {
    for case in INPUTS.iter() {
        for piece in &case.text {
            if let Piece::Hidden { secret } = piece {
                for part in secret {
                    assert_eq!(&captured(part), part, "{}", case.name);
                }
            }
        }
    }
}
