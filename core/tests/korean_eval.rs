//! Offline scoring, CLI, and zero-leak private-mode tests for the `#29` Korean evaluation set.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use lina_core::application::evaluation::korean::{
    IssueKind, evaluate_korean, load_set, validate_set,
};
use serde_json::{Value, json};
use uuid::Uuid;

fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/korean_eval/set.json")
}

#[test]
fn synthetic_set_reports_per_check_catch_and_false_alarm_rates_honestly() {
    let set = load_set(&fixture_path(), false).expect("valid synthetic fixture");
    let report = evaluate_korean(&set);

    assert!(!report.blocking);
    assert_eq!(report.total_cases, 42);
    assert_eq!(report.corrected_cases, 25);
    assert_eq!(report.clean_cases, 17);
    assert_eq!(report.non_korean_script_cases, 0);

    let stat = |name: &str| report.checks.iter().find(|c| c.check == name).unwrap();

    // Scoped word list catches the 4 registered in-scope terms and has zero false alarms on
    // unaffected subjects, other persons, withdrawn entries, and quoted mentions.
    let wl = stat("word_list");
    assert_eq!(wl.caught, 4);
    assert_eq!(wl.warned_clean, 0);

    // Particle check catches all 7 broken particles and skips tricky Hangul controls.
    let particle = stat("particle");
    assert_eq!(particle.caught, 7);
    assert_eq!(particle.warned_clean, 0);

    // Unscoped calque catalog catches 8 calques (2 registered + 1 shared + 5 catalog) and honestly
    // warns on the 2 clean controls that use `슬롯` outside `owner:haesol`'s `결제 일정` scope.
    let calque = stat("calque");
    assert_eq!(calque.caught, 8);
    assert_eq!(calque.warned_clean, 2);

    // Translationese catches 3 clear cases and misses the subtle light-verb case.
    let tr = stat("translationese");
    assert_eq!(tr.caught, 3);
    assert_eq!(tr.warned_clean, 0);

    // Invented term catches the coined name and leaves plain-word control quiet.
    let inv = stat("invented_term");
    assert_eq!(inv.caught, 1);
    assert_eq!(inv.warned_clean, 0);

    // #565 voice tells stay separate from `any_korean`.
    let voice = stat("voice_tell");
    assert_eq!(voice.caught, 1);
    assert_eq!(voice.warned_clean, 0);

    let voice_case = report
        .cases
        .iter()
        .find(|c| c.id == "voice-tell-separate")
        .unwrap();
    assert!(!voice_case.any_korean_warned);
    assert_eq!(voice_case.voice_tell_findings, 2);

    // Honest misses stay visible in issue recall.
    let issue = |k: IssueKind| report.issues.iter().find(|i| i.kind == k).unwrap();
    assert_eq!(issue(IssueKind::WordList).caught_by_matching_check, 4);
    assert_eq!(issue(IssueKind::WordList).total, 5);
    assert_eq!(issue(IssueKind::Calque).caught_by_matching_check, 8);
    assert_eq!(issue(IssueKind::Calque).total, 10);
    assert_eq!(issue(IssueKind::Translationese).caught_by_matching_check, 3);
    assert_eq!(issue(IssueKind::Translationese).total, 4);
}

#[test]
fn cli_scores_synthetic_set_and_private_mode_leaks_zero_raw_text() {
    let bin = env!("CARGO_BIN_EXE_lina-core");

    // Public synthetic run reports tables and case IDs.
    let pub_out = Command::new(bin)
        .args(["korean", "eval", fixture_path().to_str().unwrap()])
        .output()
        .expect("run lina-core korean eval");
    assert!(
        pub_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&pub_out.stderr)
    );
    let pub_stdout = String::from_utf8_lossy(&pub_out.stdout);
    assert!(pub_stdout.contains("# Korean evaluation (`synthetic-korean-eval-29`)"));
    assert!(pub_stdout.contains("| `word_list` |"));
    assert!(pub_stdout.contains("wl-payment-slot"));

    // Private set on disk in temp dir with sentinel text in every text-bearing field.
    let tmp = std::env::temp_dir().join(format!("lina-korean-private-{}", Uuid::new_v4()));
    fs::create_dir_all(&tmp).unwrap();
    let private_file = tmp.join("private-owner-set.json");
    let out_file = tmp.join("rates.json");
    let private_payload = json!({
        "id": "SENTINEL_SET_ID_101",
        "description": "SENTINEL_DESC_102",
        "entries": [{
            "id": "30000000-0000-4000-8000-000000000001",
            "avoid": "비공개단어",
            "use": "대체표현",
            "subject": "비공개주제",
            "person": "owner:SENTINEL_PERSON_103",
            "status": "active",
            "source_uid": "SENTINEL_UID_104"
        }],
        "cases": [
            {
                "id": "SENTINEL_CASE_105",
                "label": "corrected",
                "issues": ["word_list", "particle"],
                "person": "owner:SENTINEL_PERSON_103",
                "message": "비공개주제 SENTINEL_MSG_106",
                "reply": "SENTINEL_REPLY_107 비공개단어을 적었습니다.",
                "correction": "SENTINEL_CORR_108 대체표현을 적었습니다.",
                "note": "SENTINEL_NOTE_109"
            },
            {
                "id": "SENTINEL_CASE_110",
                "label": "clean",
                "person": "owner:SENTINEL_PERSON_103",
                "message": "비공개주제 SENTINEL_MSG_111",
                "reply": "SENTINEL_REPLY_112 내일 오후에 확인하겠습니다."
            }
        ]
    });
    fs::write(
        &private_file,
        serde_json::to_string_pretty(&private_payload).unwrap(),
    )
    .unwrap();

    let priv_md = Command::new(bin)
        .args([
            "korean",
            "eval",
            private_file.to_str().unwrap(),
            "--private",
        ])
        .output()
        .expect("run private markdown");
    assert!(
        priv_md.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&priv_md.stderr)
    );

    let priv_json = Command::new(bin)
        .args([
            "korean",
            "eval",
            private_file.to_str().unwrap(),
            "--private",
            "--json",
            "--output",
            out_file.to_str().unwrap(),
        ])
        .output()
        .expect("run private json");
    assert!(
        priv_json.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&priv_json.stderr)
    );

    let md_text = String::from_utf8_lossy(&priv_md.stdout);
    let json_text = String::from_utf8_lossy(&priv_json.stdout);
    let saved_text = fs::read_to_string(&out_file).unwrap();
    assert_eq!(json_text, saved_text);

    let parsed: Value = serde_json::from_str(&saved_text).unwrap();
    assert_eq!(parsed["rates_only"], true);
    assert!(parsed.get("cases").is_none());
    assert!(parsed.get("set_id").is_none());
    assert_eq!(parsed["corrected_cases"], 1);
    assert_eq!(parsed["clean_cases"], 1);

    for leaked in [
        "SENTINEL_SET_ID_101",
        "SENTINEL_DESC_102",
        "SENTINEL_PERSON_103",
        "SENTINEL_UID_104",
        "SENTINEL_CASE_105",
        "SENTINEL_MSG_106",
        "SENTINEL_REPLY_107",
        "SENTINEL_CORR_108",
        "SENTINEL_NOTE_109",
        "SENTINEL_CASE_110",
        "SENTINEL_MSG_111",
        "SENTINEL_REPLY_112",
        "비공개단어",
        "대체표현",
        "비공개주제",
        "private-owner-set.json",
    ] {
        assert!(!md_text.contains(leaked), "private md leaked {leaked}");
        assert!(!json_text.contains(leaked), "private json leaked {leaked}");
    }

    // Malformed private JSON must not echo raw content or offending field values.
    let bad_file = tmp.join("bad-private.json");
    fs::write(&bad_file, "{\"SENTINEL_RAW_BAD_999\": ").unwrap();
    let bad_out = Command::new(bin)
        .args(["korean", "eval", bad_file.to_str().unwrap(), "--private"])
        .output()
        .expect("run bad private json");
    assert!(!bad_out.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&bad_out.stdout),
        String::from_utf8_lossy(&bad_out.stderr)
    );
    assert!(!combined.contains("SENTINEL_RAW_BAD_999"));
    assert!(!combined.contains("bad-private.json"));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn validate_set_rejects_inconsistent_labels_without_leaking_in_private_mode() {
    let mut set = load_set(&fixture_path(), false).unwrap();
    set.cases[0].correction = None;
    let err = validate_set(&set, true).unwrap_err();
    assert!(!err.contains("wl-payment-slot"));

    let mut clean_with_corr = load_set(&fixture_path(), false).unwrap();
    let clean = clean_with_corr
        .cases
        .iter_mut()
        .find(|c| c.id == "clean-payment-applied")
        .unwrap();
    clean.correction = Some("SECRET_CORRECTION".to_owned());
    let err2 = validate_set(&clean_with_corr, true).unwrap_err();
    assert!(!err2.contains("clean-payment-applied"));
    assert!(!err2.contains("SECRET_CORRECTION"));
}
