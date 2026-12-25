use crate::{contract, declared};
use serde_json::{Value, json};

fn validator(file: &str, mut schema: Value) -> jsonschema::Validator {
    schema["components"] = contract(file)["components"].clone();
    jsonschema::draft7::new(&schema).unwrap()
}

#[test]
fn coverage_separates_missing_proof_from_a_verified_empty_pass() {
    let response = declared("channels", "GET /channels/coverage", 200).unwrap();
    let schema = validator(
        "channels",
        response["content"]["application/json"]["schema"].clone(),
    );
    let valid = |channels: Value| schema.is_valid(&json!({"channels": channels}));
    let mut read = json!({
        "status":"read", "last_success":"2026-01-01T00:00:00Z", "last_pass_items":0,
        "completed_through":1767225600, "in_progress":false, "last_gap":null
    });
    assert!(valid(json!({})));
    assert!(valid(
        json!({"calendar":read,"mail":{"status":"uncollected"}})
    ));
    for status in ["unknown", "failed", "uncollected"] {
        assert!(valid(
            json!({"calendar":{"status":status},"mail":{"status":status}})
        ));
        assert!(!valid(
            json!({"mail":{"status":status,"last_success":read["last_success"]}})
        ));
    }
    for key in [
        "account",
        "credential",
        "pending_ids",
        "syncToken",
        "pageToken",
    ] {
        let mut leaking = read.clone();
        leaking[key] = json!("private");
        assert!(!valid(json!({"calendar":leaking})));
        assert!(!valid(json!({"mail":leaking})));
    }
    read["status"] = json!("failed");
    read["last_gap"] = json!({"kind":"unknown_history","after":1,"before":2});
    assert!(valid(json!({"calendar":read})));
    assert!(!valid(json!({"mail":read})));
    read["status"] = json!("read");
    read["completed_through"] = Value::Null;
    read["in_progress"] = json!(true);
    read["last_gap"] = json!({"kind":"unavailable","after":null,"before":2,"count":1});
    assert!(valid(json!({"mail":read})));
    assert!(!valid(json!({"calendar":read})));
    read["last_gap"]["count"] = json!(0);
    assert!(!valid(json!({"mail":read})));
}

#[test]
fn calendar_settings_allow_only_a_specific_calendar_and_a_vault_reference() {
    let settings = validator("platform", json!({"$ref":"#/components/schemas/Settings"}));
    let accepts =
        |reader: Value| settings.is_valid(&json!({"channel_readers":{"calendar":reader}}));
    assert!(accepts(
        json!({"account":"team@example.test","item":"Calendar","field":"access"})
    ));
    for invalid in [
        "", " ", "primary", "Primary", ".", "..", "events", "a/b", "a\\b", "a b",
    ] {
        assert!(
            !accepts(json!({"account":invalid,"item":"Calendar"})),
            "{invalid:?}"
        );
    }
    assert!(!accepts(
        json!({"account":"team@example.test","token":"inline"})
    ));
    assert!(!accepts(
        json!({"account":"team@example.test","item":"Calendar","token":"inline"})
    ));
}
