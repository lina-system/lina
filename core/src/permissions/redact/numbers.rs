//! Card, bank account and national ID numbers in text a device collected. A phone number is never one of them.

use std::sync::LazyLock;

use regex::Regex;

use super::SECRET;

/// Written as cards are: in one run, in fours, or as 4-6-5. Looser grouping would join two phone numbers.
static CARD: LazyLock<Regex> = LazyLock::new(|| {
    let first = r"(?:2[2-7]|[3-9]\d)";
    Regex::new(&format!(
        r"(?-u:\b)(?P<value>3\d{{13,14}}|{first}\d{{14}}|6\d{{16,18}}|{first}\d{{2}}(?:[ -]\d{{4}}){{3}}|3\d{{3}}[ -]\d{{6}}[ -]\d{{4,5}})(?-u:\b)"
    ))
    .unwrap()
});
static IBAN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?-u:\b)(?P<value>[A-Z]{2}\d{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,3})?)(?-u:\b)",
    )
    .unwrap()
});
/// A Korean resident or foreigner registration number: a birth date, then a digit for century and sex.
static RESIDENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?-u:\b)(?P<value>\d{2}(?:0[1-9]|1[0-2])(?:0[1-9]|[12]\d|3[01])(?: ?- ?| )?[1-8]\d{6})(?-u:\b)",
    )
    .unwrap()
});
static SOCIAL_SECURITY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?-u:\b)(?P<value>\d{3}-\d{2}-\d{4})(?-u:\b)").unwrap());

const RUN: &str = r"(?P<value>\d+(?:-\d+)+|\d{8,}|\d{2,6}(?: \d{2,6}){1,4})";
/// The label names the number, so any number of that length after it is one.
static LABELLED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)(?:계좌\s?번호|카드\s?번호|주민(?:등록)?\s?번호|외국인\s?등록\s?번호|(?-u:\b)(?:(?:account|acct|card|routing|resident registration)\.?\s?(?:number|no\.?|#)|ssn|social security(?:\s(?:number|no\.?))?))(?:은|는|이|가)?\s*(?:[:=：]\s*|is\s+)?["'“‘(]?{RUN}"#
    ))
    .unwrap()
});
/// A bank's name or the bare word often stands beside a phone number too, so that shape stays.
static BANK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)(?:계좌|(?:국민|신한|우리|하나|농협|기업|산업|수협|신협|새마을금고|우체국|씨티|제일|부산|대구|광주|전북|경남|제주|카카오|토스|케이)(?:은행|뱅크)?|(?-u:\b)(?:account|acct))(?:은|는|이|가|로|으로)?\s*(?:[:=：]\s*)?{RUN}"
    ))
    .unwrap()
});
static PHONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?-u:\b)(?:(?:\+?82[ -]?0?|0)1[016-9][ -]?\d{3,4}[ -]?\d{4}|0(?:2|[3-6]\d|70|50\d)[ -]?\d{3,4}[ -]?\d{4}|\d{3}[ -]\d{3}[ -]\d{4})(?-u:\b)",
    )
    .unwrap()
});

const LONGEST_PHONE: usize = 20;

pub(super) fn mask(text: &str) -> String {
    let phone = |value: &str| PHONE.find(value).is_some_and(|m| m.as_str() == value);
    let long = |value: &str, least: usize| (digits(value).len() >= least).then_some(value.len());
    let text = replace(text, &LABELLED, |_, value| long(value, 8));
    let text = replace(&text, &IBAN, |_, value| iban(value));
    let text = replace(&text, &CARD, |before, value| {
        (!before.ends_with('+') && luhn(value)).then_some(value.len())
    });
    let text = replace(&text, &RESIDENT, |before, value| {
        let sure = value.contains('-') || (!before.ends_with('+') && resident(value));
        sure.then_some(value.len())
    });
    let text = replace(&text, &SOCIAL_SECURITY, |before, value| {
        let real =
            !value.starts_with("000") && !value.starts_with("666") && !value.starts_with('9');
        (real && !before.ends_with('-') && &value[4..6] != "00" && !value.ends_with("0000"))
            .then_some(value.len())
    });
    replace(&text, &BANK, |_, value| {
        (!phone(value)).then(|| long(value, 10)).flatten()
    })
}

/// Whether the field `name` says that `value` is one of these numbers.
pub(super) fn named(name: &str, value: &str) -> bool {
    static NAMES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("(?i)계좌|카드번호|주민(?:등록)?번호|외국인등록번호|(?:account|acct|card|routing|residentregistration)(?:number|no)$|bankaccount$|^iban$|^ssn$|^socialsecurity(?:number|no)?$").unwrap()
    });
    let name: String = name
        .chars()
        .filter(|c| !matches!(c, '_' | '-' | ' ' | '.'))
        .collect();
    digits(value).len() >= 8
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-'))
        && NAMES.is_match(&name)
}

/// Masks each `value` that `length` takes, up to the length it gives. It is asked with the text before the value.
fn replace(text: &str, pattern: &Regex, length: impl Fn(&str, &str) -> Option<usize>) -> String {
    let (mut out, mut copied, mut at) = (String::with_capacity(text.len()), 0, 0);
    while let Some(caps) = pattern.captures_at(text, at) {
        let value = &caps["value"];
        let start = caps
            .name("value")
            .expect("every pattern has a value")
            .start();
        // A value starts with an ASCII character, so the next search starts on a boundary.
        at = start + 1;
        // A phone number that follows with only a space between is not part of the number.
        let end = start + value.len();
        let near = text.floor_char_boundary(end + LONGEST_PHONE);
        let phone = PHONE
            .find_iter(&text[start..near])
            .map(|m| start + m.start())
            .find(|&phone| phone > start && text.as_bytes()[phone - 1] == b' ');
        let value = text[start..phone.unwrap_or(end).min(end)].trim_end();
        if let Some(length) = length(&text[..start], value) {
            out.push_str(&text[copied..start]);
            out.push_str(SECRET);
            copied = start + length;
            at = copied;
        }
    }
    out.push_str(&text[copied..]);
    out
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

/// The length of the account number at the start of `value`, which can run on into words in capitals.
fn iban(value: &str) -> Option<usize> {
    (15..=value.len()).rev().find(|&length| {
        let compact = value[..length].replace(' ', "");
        let ends = value[length..].chars().next().is_none_or(|c| c == ' ');
        let rest = compact[4..].chars().chain(compact[..4].chars());
        let left = rest
            .filter_map(|c| c.to_digit(36))
            .fold(0, |left, d| (left * if d > 9 { 100 } else { 10 } + d) % 97);
        ends && (15..=34).contains(&compact.len()) && left == 1
    })
}

/// The check digit, for a number without its hyphen. Numbers issued since October 2020 have none, so those need the
/// hyphen or a label.
fn resident(value: &str) -> bool {
    let d = digits(value);
    let sum: u32 = d
        .iter()
        .zip([2, 3, 4, 5, 6, 7, 8, 9, 2, 3, 4, 5])
        .map(|(a, b)| a * b)
        .sum();
    let base = if d[6] >= 5 { 13 } else { 11 };
    (base - sum % 11) % 10 == d[12]
}

#[cfg(test)]
mod tests {
    use super::super::{SECRET, captured, captured_json, stored};
    use serde_json::json;

    #[test]
    fn each_category_is_masked_and_only_the_number_goes() {
        let cases = [
            ("password: hunter2", "password: {S}"),
            ("비밀번호는 hunter2야", "비밀번호는 {S}야"),
            ("Paid with 4111 1111 1111 1111 today", "Paid with {S} today"),
            ("카드4111-1111-1111-1111로 결제", "카드{S}로 결제"),
            ("5555555555554444", "{S}"),
            ("Amex 3782 822463 10005.", "Amex {S}."),
            ("계좌번호: 110-234-567890 김하나", "계좌번호: {S} 김하나"),
            ("신한 110-234-567890 으로 보내줘", "신한 {S} 으로 보내줘"),
            ("국민은행 12345678901234", "국민은행 {S}"),
            ("계좌번호 123-10-1234-5678", "계좌번호 {S}"),
            ("account number is 12345678", "account number is {S}"),
            ("IBAN GB82 WEST 1234 5698 7654 32 PAID", "IBAN {S} PAID"),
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
    fn names_phone_numbers_and_ordinary_numbers_stay() {
        for text in [
            "Call Sora Vale at 010-1234-5678.",
            "김하나 010 1234 5678, 02-123-4567, 031-123-4567",
            "010-1234-5678 010-9876-5432 010-5555-4444",
            "+82 10 1234 5678 or +821012345678 or +86 138 1234 5678",
            "+9001011234568 abroad, +4915123456789 and (415) 555-0199 and 415-555-0199",
            "농협 김하나 01012345678",
            "신한은행 1599-8000, 우리은행 02-2002-3000",
            "주문번호 20261224-0001234, 1,250,000원",
            "2026-12-24 09:30, epoch 1790000000000, build 20261224093015",
        ] {
            assert_eq!(captured(text), text);
        }
        let beside = "계좌번호 110 234 567890 010-1234-5678 김하나";
        assert_eq!(
            captured(beside),
            format!("계좌번호 {SECRET} 010-1234-5678 김하나")
        );
    }

    #[test]
    fn a_field_name_or_a_json_number_is_enough() {
        let fields = json!({"account_number": "110234567890", "cardNumber": 4_111_111_111_111_111_u64,
            "계좌번호": 110_234_567_890_u64, "phone": "010-1234-5678", "name": "Sora Vale", "width": 1440,
            "class_number": 123_456_789, "kibana": "123456789", "password": 48_291_734, "login": {"pin": 4829}});
        assert_eq!(
            captured_json(&fields),
            json!({"account_number": SECRET, "cardNumber": SECRET, "계좌번호": SECRET,
                "phone": "010-1234-5678", "name": "Sora Vale", "width": 1440,
                "class_number": 123_456_789, "kibana": "123456789", "password": SECRET, "login": {"pin": SECRET}})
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
