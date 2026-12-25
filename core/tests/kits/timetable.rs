//! The timetable kit's contract on a copy of its skill with an invented source. Nothing reaches a network.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use lina_core::goals::kit::Verdict;
use lina_core::goals::kit::timetable::{self, RERUN_LIMIT};
use lina_core::goals::run_skills::Folder;
use lina_core::kits;
use serde_json::{Value, json};
use uuid::Uuid;

fn skills() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox/skills")
}

fn shipped_source() -> Value {
    let path = skills().join("timetable-lookup/references/source.json");
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn uploads(result: &Value) -> BTreeMap<String, Vec<u8>> {
    BTreeMap::from([("timetable.json".to_owned(), result.to_string().into_bytes())])
}

/// The skill as shipped, with `source` as its reviewed source.
fn with_source(source: &Value) -> Folder {
    let root = std::env::temp_dir().join(format!("lina-timetable-{}", Uuid::new_v4().simple()));
    let copy = root.join("timetable-lookup");
    for part in ["scripts", "references"] {
        fs::create_dir_all(copy.join(part)).unwrap();
    }
    let from = skills().join("timetable-lookup");
    fs::copy(from.join("SKILL.md"), copy.join("SKILL.md")).unwrap();
    for script in ["check.mjs", "lookup.mjs", "timetable.mjs", "xlsx.mjs"] {
        let script = Path::new("scripts").join(script);
        fs::copy(from.join(&script), copy.join(&script)).unwrap();
    }
    fs::write(copy.join("references/source.json"), source.to_string()).unwrap();
    let folder = Folder::read(&root).unwrap();
    fs::remove_dir_all(&root).unwrap();
    folder
}

#[test]
fn the_kit_and_its_source_give_the_same_reason_for_being_unavailable() {
    let kit = kits::bundled()
        .iter()
        .find(|kit| kit.kind.as_str() == "timetable")
        .unwrap();
    let permission = &shipped_source()["permission"];
    let stated = kit
        .unavailable
        .as_ref()
        .map(|why| (why.code.as_str(), why.reason.as_str()));
    let recorded = (permission["status"] != "confirmed").then(|| {
        (
            permission["code"].as_str().unwrap(),
            permission["reason"].as_str().unwrap(),
        )
    });
    assert_eq!(stated, recorded);
}

#[tokio::test]
async fn the_core_reruns_the_check_and_never_proves_an_unavailable_lookup() {
    let request = json!({"from": "서울", "to": "부산", "date": "2027-03-08", "after": "08:00", "before": "09:00"});
    let source = json!({
        "operator": "가상철도", "page": "https://timetable.example/plans", "host": "timetable.example",
        "permission": {"status": "confirmed"},
        "workbook": {
            "title": "가상 시간표", "url": "https://timetable.example/plan.xlsx", "sha256": "0".repeat(64),
            "reference_date": "2027-03-01", "effective_from": "2027-03-01", "effective_to": "2027-03-07"
        }
    });
    let mut origin = source["workbook"].clone();
    origin["operator"] = source["operator"].clone();
    origin["page"] = source["page"].clone();
    let answer = |result: &str| json!({"result": result, "request": request, "source": origin, "looked_up_at": "2027-03-02T09:00:00.000Z"});

    let reviewed = with_source(&source);
    let honest = uploads(&answer("outside_coverage"));
    assert_eq!(
        timetable::rerun(&reviewed, honest.clone(), RERUN_LIMIT).await,
        Verdict::Passed
    );
    let claimed = timetable::rerun(&reviewed, uploads(&answer("no_match")), RERUN_LIMIT).await;
    assert!(
        matches!(&claimed, Verdict::Failed(why) if why[0].contains("outside_coverage")),
        "{claimed:?}"
    );

    let shipped = timetable::rerun(&Folder::read(&skills()).unwrap(), honest, RERUN_LIMIT).await;
    assert_eq!(
        shipped,
        Verdict::Failed(vec![
            "no answer: unavailable, permission_unconfirmed".into()
        ])
    );
}
