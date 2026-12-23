//! The common forms of card, bank account and national ID numbers in text a device collected. A number in a phone's
//! shape stays.

use std::sync::LazyLock;

use regex::{Captures, Regex};

use super::SECRET;

/// In one run, in fours, or as 4-6-5. One separator throughout, so two phone numbers side by side are not a card.
static CARD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?-u:\b)(?P<value>[2-6]\d{15}|3[47]\d{13}|[2-6]\d{3}(?:(?: \d{4}){3}|(?:-\d{4}){3})|3[47]\d{2}(?: \d{6} \d{5}|-\d{6}-\d{5}))(?-u:\b)",
    )
    .unwrap()
});
static IBAN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?-u:\b)(?P<value>[A-Z]{2}\d{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,3})?)(?-u:\b)",
    )
    .unwrap()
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
        r"(?:은|는|이|가|로|으로)?\s*(?:[:=：]\s*|is\s+)?(?P<value>\d+(?:-\d+)+|\d{8,})",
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
    let text = replace(&text, &IBAN, |caps| iban(&caps["value"]));
    let text = replace(&text, &CARD, |caps| luhn(&caps["value"]));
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
    let name = name.replace(['_', '-', '.'], " ");
    // A label inside the value hides its own number only, not the whole field.
    labelled(&format!("{name}: {value}")) != format!("{name}: {}", labelled(value))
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

/// The check digits of an account number.
fn iban(value: &str) -> bool {
    let compact = value.replace(' ', "");
    let rest = compact[4..].chars().chain(compact[..4].chars());
    let left = rest
        .filter_map(|c| c.to_digit(36))
        .fold(0, |left, d| (left * if d > 9 { 100 } else { 10 } + d) % 97);
    left == 1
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
            "계좌번호 010-1234-5678, 국민은행 01012345678, 카카오뱅크 821012345678",
            "account number: 010-1234-5678, account +82 10-1234-5678, card no. 02-123-4567",
            "2345-6789 3456-7895",
            "+82 10 1234 5678 or +821012345678 or +86 138 1234 5678",
            "+82-10-1234-5678 and 0082-10-1234-5678 and +46-123-45-6789",
            "+9001011234568 abroad, +4915123456789 and (415) 555-0199 and 415-555-0199",
            "농협 김하나 01012345678",
            "신한은행 1599-8000, 우리은행 02-2002-3000",
            "주문번호 20261224-0001234, 1,250,000원",
            "2026-12-24 09:30, epoch 1790000000000, build 20261224093015",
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
    fn a_label_inside_a_field_hides_only_its_number() {
        let fields = json!({"title": "송금 계좌번호 110-234-567890 김하나"});
        let title = format!("송금 계좌번호 {SECRET} 김하나");
        assert_eq!(captured_json(&fields), json!({"title": title}));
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
