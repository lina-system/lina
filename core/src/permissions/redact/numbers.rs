//! The common forms of card, bank account and national ID numbers in text a device collected. A number in a phone's
//! shape stays.

use std::iter::successors;
use std::sync::LazyLock;

use regex::{Captures, Regex};

use super::SECRET;

/// In one run, in fours, or as 4-6-5. One separator throughout, so two phone numbers side by side are not a card. No
/// card starts with 20 or 21, so a row of years is not one either. A Korean card for domestic use starts with 9.
static CARD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?-u:\b)(?:(?:2[2-7]|[3-689]\d)\d{14}|3[47]\d{13}|(?:2[2-7]|[3-689]\d)\d{2}(?:(?: \d{4}){3}|(?:-\d{4}){3})|3[47]\d{2}(?: \d{6} \d{5}|-\d{6}-\d{5}))(?-u:\b)",
    )
    .unwrap()
});
static IBAN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?-u:\b)[A-Z]{2}\d{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,3})?(?-u:\b)").unwrap()
});
/// A Korean resident or foreigner registration number (a birth date, then a digit for century and sex), or a US social
/// security number.
static NATIONAL_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:^|[^-+0-9A-Za-z])(?P<value>\d{2}(?:0[1-9]|1[0-2])(?:0[1-9]|[12]\d|3[01]) ?- ?[1-8]\d{6}|\d{3}-\d{2}-\d{4})(?-u:\b)",
    )
    .unwrap()
});
/// A number right after a label that names it, or after a bank's name.
static LABELLED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:(?:계좌|카드|주민(?:등록)?|외국인\s?등록)\s?번호",
        r"|(?-u:\b)(?:(?:account|acct|card|routing)\s?(?:number|no\.?|#)|ssn|social security(?:\s?number)?)",
        r"|(?P<bank>계좌|[가-힣]*(?:은행|뱅크)|국민|신한|우리|하나|기업|농협|카카오|토스|(?-u:\b)(?:account|acct)))",
        r"(?:은|는|이|가|로|으로)?[\x22']?\s*(?:[:=：]\s*|is\s+)?[\x22'“‘]?(?P<value>\d+(?:-\d+)+|\d{8,})",
    ))
    .unwrap()
});
/// Korean mobile, landline and service numbers, and the North American form.
static PHONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:(?:(?:(?:00)?82-?0?|0)1[016-9]|0(?:2|[3-6]\d|70|50\d))-?\d{3,4}-?\d{4}|1[568]\d{2}-\d{4}|\d{3}-\d{3}-\d{4})$",
    )
    .unwrap()
});

pub(super) fn mask(text: &str) -> String {
    let text = labelled(text);
    let text = checked(&text, &IBAN, iban);
    let text = checked(&text, &CARD, luhn);
    replace(&text, &NATIONAL_ID, |_| true)
}

fn labelled(text: &str) -> String {
    replace(text, &LABELLED, |caps| {
        // A date often follows a bank's name, so a number there has to be longer.
        let least = if caps.name("bank").is_some() { 10 } else { 8 };
        digits(&caps["value"]).len() >= least && !PHONE.is_match(&caps["value"])
    })
}

/// Whether the field `name` labels `value` as one of these numbers.
pub(super) fn named(name: &str, value: &str) -> bool {
    let mut words = String::new();
    let mut lower = false;
    for c in name.chars() {
        if lower && c.is_uppercase() {
            words.push(' ');
        }
        lower = c.is_lowercase();
        words.push(if matches!(c, '_' | '-' | '.') { ' ' } else { c });
    }
    // An array is often named in the plural.
    let name = words.strip_suffix('s').unwrap_or(&words);
    // A label inside the value hides its own number only, not the whole field.
    labelled(&format!("{name}: {value}")) != format!("{name}: {}", labelled(value))
}

/// Masks each number `pattern` finds whose check digits hold. An ordinary group, such as a year or a currency, can stand
/// beside it and be part of the match, so the match is also tried without its last groups and from each later group on.
fn checked(text: &str, pattern: &Regex, holds: fn(&str) -> bool) -> String {
    const GAPS: [char; 2] = [' ', '-'];
    let mut masked = String::new();
    let (mut copied, mut at) = (0, 0);
    while let Some(found) = pattern.find_at(text, at) {
        let mut shorter = successors(Some(found.as_str()), |value| {
            value.rfind(GAPS).map(|end| &value[..end])
        });
        if let Some(value) = shorter.find(|value| holds(value)) {
            // Two numbers that share a group become one mask.
            if found.start() >= copied {
                masked.push_str(&text[copied..found.start()]);
                masked.push_str(SECRET);
            }
            copied = copied.max(found.start() + value.len());
        }
        let next = found.as_str().find(GAPS);
        at = next.map_or(found.end(), |gap| found.start() + gap + 1);
    }
    masked.push_str(&text[copied..]);
    masked
}

/// Masks the `value` that ends each match `hides` agrees to.
fn replace(text: &str, pattern: &Regex, hides: impl Fn(&Captures) -> bool) -> String {
    let masked = pattern.replace_all(text, |caps: &Captures| {
        let before = caps[0].strip_suffix(&caps["value"]);
        match before.filter(|_| hides(caps)) {
            Some(before) => format!("{before}{SECRET}"),
            None => caps[0].to_owned(),
        }
    });
    masked.into_owned()
}

fn digits(text: &str) -> Vec<u32> {
    text.chars().filter_map(|c| c.to_digit(10)).collect()
}

pub(crate) fn luhn(text: &str) -> bool {
    let numbers = digits(text);
    let sum: u32 = numbers
        .iter()
        .rev()
        .enumerate()
        .map(|(at, &d)| match (at % 2, d * 2) {
            (1, doubled) if doubled > 9 => doubled - 9,
            (1, doubled) => doubled,
            _ => d,
        })
        .sum();
    (13..=19).contains(&numbers.len()) && sum.is_multiple_of(10)
}

/// The check digits of an account number, which has at least 15 characters.
fn iban(value: &str) -> bool {
    let compact = value.replace(' ', "");
    if compact.len() < 15 {
        return false;
    }
    let rest = compact[4..].chars().chain(compact[..4].chars());
    let left = rest
        .filter_map(|c| c.to_digit(36))
        .fold(0, |left, d| (left * if d > 9 { 100 } else { 10 } + d) % 97);
    left == 1
}

#[cfg(test)]
mod tests {
    use super::super::{SECRET, captured, captured_json, stored, stored_json};
    use serde_json::json;

    #[test]
    fn each_category_is_masked_and_only_the_number_goes() {
        let cases = [
            ("password: hunter2", "password: {S}"),
            ("비밀번호는 hunter2야", "비밀번호는 {S}야"),
            ("Paid with 4111 1111 1111 1111 today", "Paid with {S} today"),
            ("카드4111-1111-1111-1111로 결제", "카드{S}로 결제"),
            ("5555555555554444", "{S}"),
            ("9410-1234-5678-9010 일시불", "{S} 일시불"),
            ("9410123456789010", "{S}"),
            ("Amex 3782 822463 10005.", "Amex {S}."),
            ("계좌번호: 110-234-567890 김하나", "계좌번호: {S} 김하나"),
            ("신한 110-234-567890 으로 보내줘", "신한 {S} 으로 보내줘"),
            ("국민은행 12345678901234", "국민은행 {S}"),
            ("계좌번호 123-10-1234-5678", "계좌번호 {S}"),
            ("account number is 12345678", "account number is {S}"),
            ("IBAN GB82 WEST 1234 5698 7654 32 PAID", "IBAN {S} PAID"),
            // An ordinary group beside the number is not part of it.
            ("Exp 2029 4111 1111 1111 1111 CVC", "Exp 2029 {S} CVC"),
            ("Order 5678 4111 1111 1111 1111", "Order 5678 {S}"),
            ("ES91 2100 0418 4502 0005 1332 EUR", "{S} EUR"),
            ("BE68 5390 0754 7034 EUR", "{S} EUR"),
            ("SE45 5000 0000 0583 9825 7466 SEK", "{S} SEK"),
            ("ES91 2100 0418 4502 0005 1332 1250 EUR", "{S} 1250 EUR"),
            ("주민번호 900101-1234567", "주민번호 {S}"),
            ("외국인 900101-5234567 등록", "외국인 {S} 등록"),
            ("주민등록번호는 9001011234567", "주민등록번호는 {S}"),
            ("SSN 078-05-1120 on file", "SSN {S} on file"),
        ];
        for (text, masked) in cases {
            assert_eq!(captured(text), masked.replace("{S}", SECRET), "{text}");
        }
    }

    #[test]
    fn a_number_in_quotes_is_masked_by_its_label() {
        for (text, masked) in [
            ("계좌번호: \"110-234-567890\"", "계좌번호: \"{S}\""),
            (
                "{\"계좌번호\": \"110234567890\"}",
                "{\"계좌번호\": \"{S}\"}",
            ),
            ("account number is '12345678'", "account number is '{S}'"),
            ("국민은행 \"12345678901234\"", "국민은행 \"{S}\""),
        ] {
            assert_eq!(captured(text), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "계좌번호: \"010-1234-5678\"",
            "{\"주문번호\": \"20261224000123\"}",
            "\"카드\" 12345678",
            "신한 \"2026-12-24\"",
        ] {
            assert_eq!(captured(text), text);
        }
    }

    #[test]
    fn names_phone_numbers_and_ordinary_numbers_stay() {
        for text in [
            "Call Sora Vale at 010-1234-5678.",
            "김하나 010 1234 5678, 02-123-4567, 031-123-4567",
            "010-1234-5678 010-9876-5432 010-5555-4444",
            "계좌번호 010-1234-5678, 국민은행 01012345678, 카카오뱅크 821012345678",
            "account number: 010-1234-5678, account +82 10-1234-5678, card no. 02-123-4567",
            "2345-6789 3456-7895",
            "+82 10 1234 5678 or +821012345678 or +86 138 1234 5678",
            "+82-10-1234-5678 and 0082-10-1234-5678 and +46-123-45-6789",
            "+9001011234568 abroad, +4915123456789 and (415) 555-0199 and 415-555-0199",
            "농협 김하나 01012345678",
            "신한은행 1599-8000, 우리은행 02-2002-3000",
            "주문번호 20261224-0001234, 1,250,000원",
            "4111 1111 1111 1112 and 2029 5678 1234 5678 9012",
            "ES91 2100 0418 4502 0005 1333 EUR, room AB12 CDEF GHIJ",
            "2026-12-24 09:30, epoch 1790000000000, build 20261224093015",
            "2017 2018 2019 2020",
            "2021 2022 2023 2024 2025 2026",
        ] {
            assert_eq!(captured(text), text);
        }
        let beside = "계좌번호 110-234-567890 010-1234-5678 김하나";
        assert_eq!(
            captured(beside),
            format!("계좌번호 {SECRET} 010-1234-5678 김하나")
        );
    }

    #[test]
    fn a_field_name_or_a_json_number_is_enough() {
        let fields = json!({"account_number": "110234567890", "cardNumber": 4_111_111_111_111_111_u64,
            "계좌번호": 110_234_567_890_u64, "phone": "010-1234-5678", "bank_account": "010-1234-5678", "name": "Sora Vale", "width": 1440,
            "class_number": 123_456_789, "kibana": "123456789", "password": 48_291_734, "login": {"pin": 4829}});
        assert_eq!(
            captured_json(&fields),
            json!({"account_number": SECRET, "cardNumber": SECRET, "계좌번호": SECRET,
                "phone": "010-1234-5678", "bank_account": "010-1234-5678", "name": "Sora Vale", "width": 1440,
                "class_number": 123_456_789, "kibana": "123456789", "password": SECRET, "login": {"pin": SECRET}})
        );
    }

    #[test]
    fn a_compound_name_and_the_name_of_an_array_label_their_numbers() {
        let fields = json!({"account_number": ["110234567890", 110_234_567_891_u64, "010-1234-5678"],
            "bankAccountNumber": "110234567890", "accountNumbers": [["110-234-567890"]], "sizes": [110_234_567, "110234567"],
            "discountNumber": "110234567890"});
        assert_eq!(
            captured_json(&fields),
            json!({"account_number": [SECRET, SECRET, "010-1234-5678"], "bankAccountNumber": SECRET,
                "accountNumbers": [[SECRET]], "sizes": [110_234_567, "110234567"], "discountNumber": "110234567890"})
        );
    }

    #[test]
    fn a_secret_named_field_hides_what_is_under_it_beside_the_numbers() {
        let fields = json!({"password": ["orchard", ["harbor"]], "body": {"pin": 4821, "card": 4_111_111_111_111_111_u64},
            "login": {"password": {"value": "orchard", "set": true}}, "accountNumbers": ["110234567890", "harbor"]});
        assert_eq!(
            captured_json(&fields),
            json!({"password": [SECRET, [SECRET]], "body": {"pin": SECRET, "card": SECRET},
                "login": {"password": {"value": SECRET, "set": true}}, "accountNumbers": [SECRET, "harbor"]})
        );
    }

    #[test]
    fn a_nul_splits_neither_a_field_name_nor_a_number() {
        for given in [
            json!({"account_number": "110\x00234567890"}),
            json!({"account\x00_number": "110234567890"}),
        ] {
            assert_eq!(captured_json(&given), json!({"account_number": SECRET}));
        }
        for mask in [captured_json, stored_json] {
            assert_eq!(
                mask(&json!({"pass\x00word": ["orchard"]})),
                json!({"password": [SECRET]})
            );
        }
    }

    #[test]
    fn a_label_inside_a_field_hides_only_its_number() {
        let fields = json!({"title": "송금 계좌번호 110-234-567890 김하나"});
        let title = format!("송금 계좌번호 {SECRET} 김하나");
        assert_eq!(captured_json(&fields), json!({"title": title}));
    }

    #[test]
    fn two_names_that_mask_to_one_text_keep_both_values() {
        let masked =
            captured_json(&json!({"4111 1111 1111 1111": "first", "5555555555554444": "second"}));
        let fields = masked.as_object().unwrap();
        assert_eq!(
            fields.values().collect::<Vec<_>>(),
            ["first", "second"],
            "{masked}"
        );
        assert!(
            fields.keys().all(|name| name.starts_with(SECRET)),
            "{masked}"
        );
    }

    #[test]
    fn the_masking_other_callers_use_leaves_these_numbers() {
        for text in [
            "4111 1111 1111 1111",
            "계좌번호: 110-234-567890",
            "900101-1234567",
        ] {
            assert_eq!(stored(text), text);
        }
    }
}
