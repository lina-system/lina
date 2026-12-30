// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use lina_contract::hex::{hex, unhex};

#[test]
fn a_hash_survives_and_a_damaged_one_is_refused() {
    let hash = std::array::from_fn(|i| (i * 8) as u8);
    let text = hex(&hash);
    assert!(text.starts_with("0008101820") && text.ends_with("e8f0f8"));
    assert_eq!(unhex(&text), Some(hash));
    assert_eq!(unhex(&text.to_uppercase()), Some(hash));
    for damaged in [
        "",
        &text[1..],
        &text[2..],
        &format!("{text}0"),
        &format!("{text}00"),
        &format!("+8{}", &text[2..]),
        &format!("0g{}", &text[2..]),
        &format!("é{}", &text[2..]),
    ] {
        assert_eq!(unhex(damaged), None, "{damaged}");
    }
}
