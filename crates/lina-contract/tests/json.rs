// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use lina_contract::json::Json;

/// What both parsers gave before they became one: the one of the app API and the one of `lina-channels`.
#[test]
fn edge_cases_keep_their_value_and_output_bytes() {
    let nested = |depth| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let objects = |depth| format!("{}1{}", "{\"a\":".repeat(depth), "}".repeat(depth));
    let (lists, objects_in) = (nested(33), objects(32));
    let same = |text: &str| Some(text.to_owned());
    for (text, written) in [
        (lists.as_str(), same(&lists)),
        (&nested(34), None),
        (&objects_in, same(&objects_in)),
        (&objects(33), None),
        (r#"{"b":1,"a":2}"#, same(r#"{"b":1,"a":2}"#)),
        (r#"{"a":1,"\u0061":2}"#, None),
        (r#"[{"a":1},{"a":1}]"#, same(r#"[{"a":1},{"a":1}]"#)),
        ("9223372036854775807", same("9223372036854775807")),
        ("-9223372036854775808", same("-9223372036854775808")),
        ("9223372036854775808", same("9223372036854776000")),
        ("12345678901234567890", same("12345678901234567000")),
        ("1.0", same("1")),
        ("1e3", same("1000")),
        ("-0", same("0")),
        ("1e999", None),
        ("+1", None),
        (
            r#""\"\\\/\b\f\n\r\t""#,
            same(r#""\"\\/\u0008\u000c\u000a\u000d\u0009""#),
        ),
        (r#""\ud55c\uD83D\uDE00""#, same("\"한😀\"")),
        (r#""\udc00""#, None),
        (r#""\ud83dx""#, None),
        (r#""\x""#, None),
        ("\"\u{7f}\u{2028}é\"", same("\"\u{7f}\u{2028}é\"")),
        (" [ 1 , 2 ]\r\n", same("[1,2]")),
        ("\u{feff}1", None),
    ] {
        assert_eq!(
            Json::parse(text).map(|json| json.to_string()),
            written,
            "{text}"
        );
    }
}
