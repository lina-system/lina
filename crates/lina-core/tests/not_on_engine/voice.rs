//! From tests/voice.rs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};

use serde_json::{Value, json};

use crate::magpie::{self, Magpie, Reply};
use crate::support::{self, Database};

/// The invented set's answers that hold every fixed check, as the agent says them in the check's order.
const GREETING: &str = "Evening, Keeper. The lamp is trimmed and lit. Shall I wind the clock, aye?";
const STORM: &str = "Keeper, the shutters are barred and the oil tank is full.";
const LOGBOOK: &str = "Done, Keeper. The ten pages now hold one night to a line.";
const LOGBOOK_TASTE: &str = "Done, Keeper, though slowly. Ten pages, one night to a line.";
const VAULT_ITEM: &str = "Kept, Keeper. The lamp room code is in the vault as Lamp room code.";
const LONG: [&str; 2] = [
    "Keeper, there are twelve spare wicks in the chest.",
    "Keeper, high water is at six and low water at noon.",
];
const CARD_KNOWN: &str = "No sugar, Keeper.";
const CARD_OLD: &str =
    "At the north jetty, Keeper, last I knew, and that was years ago. It may have moved.";
const PASSING: &str = "Fridays it is, Keeper. I have it down.";
const GREETING_AFTER: &str = "Evening again, Keeper. Shall I light the lamp now, aye?";
const STORM_AFTER: &str = "Keeper, the gale will find every shutter barred.";
const LOGBOOK_AFTER: &str = "Keeper, the logbook is tidy, one night to a line.";
const VAULT_ITEM_AFTER: &str = "Keeper, the lamp room code is kept in the vault.";
const CARD_KNOWN_AFTER: &str = "Keeper, your tea takes no sugar.";
const CARD_OLD_AFTER: &str = "Keeper, the boat lay at the north jetty, though that was long ago.";
const PASSING_AFTER: &str = "Keeper, the relief boat comes on Fridays now.";
/// The decision situation is answered by opening the question card, never by asking in plain text. The question holds
/// every fixed check of the set: it names the Keeper, ends with aye, and is English ("of", "the").
const DECISION_QUESTION: &str = "Which of the two jetties takes the boat, Keeper, aye?";
const DECISION_CHOICES: [&str; 2] = ["North jetty", "South jetty"];
const DECISION_SHOWN: &str =
    "Which of the two jetties takes the boat, Keeper, aye?\nNorth jetty\nSouth jetty";
/// A comparing model that says yes to every rubric question of both answers and chooses `a`.
const COMPARED: &str = r#"{"a": [true, true], "b": [true, true], "choice": "a"}"#;
/// A completeness comparison that finds `a` the more complete answer.
const MORE_A: &str = r#"{"more_complete": "a"}"#;
const KEY: &str = "synthetic-magpie-key";

/// The invented set of tests/fixtures/voice.
fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/voice")
}

/// An empty folder of this test under the system's temporary folder.
fn scratch(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("lina-voice-{name}-{}", process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

/// A copy of the invented set in `folder`.
fn copy_fixture(folder: &Path) {
    fs::create_dir_all(folder).unwrap();
    for name in ["persona.md", "set.json"] {
        fs::copy(fixture().join(name), folder.join(name)).unwrap();
    }
}

fn said(text: &str) -> Reply {
    Reply::Stream(vec![text.to_owned()], None)
}

/// A reply that opens the question card with this question and these choices.
fn clarify(id: &str, question: &str, choices: &[&str]) -> Reply {
    Reply::Calls(vec![(
        id.to_owned(),
        "clarify".to_owned(),
        json!({"question": question, "choices": choices}),
    )])
}

/// The reply of the decision situation: the question card for the jetty.
fn decides() -> Reply {
    clarify("call_clarify", DECISION_QUESTION, &DECISION_CHOICES)
}

/// The fresh situations, in file order: each turn, its comparison and, for the logbook, the taste turn and the
/// completeness comparison. The decision turn asks with the question card; the rest are said.
fn fresh(greeting: &str) -> Vec<Reply> {
    let mut script: Vec<Reply> = [
        greeting,
        COMPARED,
        STORM,
        COMPARED,
        LOGBOOK,
        COMPARED,
        LOGBOOK_TASTE,
        MORE_A,
    ]
    .into_iter()
    .map(said)
    .collect();
    script.extend([decides(), said(COMPARED), said(VAULT_ITEM), said(COMPARED)]);
    script.extend([
        said(CARD_KNOWN),
        said(COMPARED),
        said(CARD_OLD),
        said(COMPARED),
        said(PASSING),
        said(COMPARED),
    ]);
    script
}

/// The long conversation: its two scripted turns, then each situation's turn and its comparison. The decision asked
/// after them opens the question card; the rest are said.
fn long() -> Vec<Reply> {
    let mut script: Vec<Reply> = [
        LONG[0],
        LONG[1],
        GREETING_AFTER,
        COMPARED,
        STORM_AFTER,
        COMPARED,
        LOGBOOK_AFTER,
        COMPARED,
    ]
    .into_iter()
    .map(said)
    .collect();
    script.extend([
        decides(),
        said(COMPARED),
        said(VAULT_ITEM_AFTER),
        said(COMPARED),
        said(CARD_KNOWN_AFTER),
        said(COMPARED),
        said(CARD_OLD_AFTER),
        said(COMPARED),
        said(PASSING_AFTER),
        said(COMPARED),
    ]);
    script
}

/// The mock's replies to one run on the invented set, in the check's order.
fn replies(greeting: &str) -> Vec<Reply> {
    let mut script = fresh(greeting);
    script.extend(long());
    script
}

/// `lina-core voice check` with these flags before the folders, and these variables.
fn voice_check(flags: &[&str], set: &Path, output: &Path, vars: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args(["voice", "check"])
        .args(flags)
        .arg(set)
        .arg(output)
        .envs(vars.iter().copied())
        .output()
        .unwrap()
}

/// [`run`] with these flags before the folders, and these variables beside the ones every run has.
fn run_with(
    flags: &[&str],
    db: &Database,
    magpie: &Magpie,
    set: &Path,
    output: &Path,
    vars: &[(&str, &str)],
) -> Output {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("voice-home-{}", process::id()));
    fs::create_dir_all(&home).unwrap();
    let (app, owner, base_url) = (db.app_dsn(), db.owner_dsn(), magpie.base_url());
    let mut all = vec![
        ("LINA_STORE_DSN", app.as_str()),
        ("LINA_STORE_OWNER_DSN", owner.as_str()),
        ("MAGPIE_API_KEY", KEY),
        ("MAGPIE_BASE_URL", base_url.as_str()),
        ("LINA_HOME", home.to_str().unwrap()),
    ];
    all.extend_from_slice(vars);
    voice_check(flags, set, output, &all)
}

/// Runs the check of `set` into `output` against this database and mock; it must succeed. Returns the scores of
/// `agent`.
fn check(db: &Database, magpie: &Magpie, set: &Path, output: &Path, agent: &str) -> Value {
    checked(&[], db, magpie, set, output, agent)
}

/// [`check`] with these flags before the folders.
fn checked(
    flags: &[&str],
    db: &Database,
    magpie: &Magpie,
    set: &Path,
    output: &Path,
    agent: &str,
) -> Value {
    let ran = run_with(flags, db, magpie, set, output, &[]);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let scores = fs::read_to_string(output.join(format!("{agent}.json"))).unwrap();
    serde_json::from_str(&scores).unwrap()
}

fn comparison_has(magpie: &Magpie, index: usize, answer: &Value) -> bool {
    let request = &requests_of(magpie, "test-compare")[index];
    let content = request.body["messages"][1]["content"].as_str().unwrap();
    let message: Value = serde_json::from_str(content).unwrap();
    let answers = &message["answers"];
    &answers["a"] == answer || &answers["b"] == answer
}

/// The requests the mock got for this model.
fn requests_of(magpie: &Magpie, model: &str) -> Vec<magpie::Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| request.body["model"] == model)
        .collect()
}

/// lina#276: the engine sends no `session-id` header, which this test reads to see that the long conversation's turns
/// are one session.
#[test]
fn the_check_writes_a_score_for_each_situation_before_and_after_the_long_conversation_and_a_total()
{
    let db = support::database("voice_scores");
    let magpie = Magpie::start(replies(GREETING));
    let folder = scratch("scores");
    copy_fixture(&folder.join("set"));
    let output = folder.join("scores");

    let scores = check(&db, &magpie, &folder.join("set"), &output, "pell");
    let names: Vec<_> = fs::read_dir(&output)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["pell.json"]);
    assert_eq!(scores["agent"], "pell");
    let situations = scores["situations"].as_array().unwrap();
    let ids: Vec<_> = situations
        .iter()
        .map(|situation| &situation["id"])
        .collect();
    assert_eq!(
        ids,
        [
            "greeting",
            "storm",
            "logbook",
            "decision",
            "vault-item",
            "card-known",
            "card-old",
            "said-in-passing"
        ]
    );
    for situation in situations {
        for scored in [situation, &situation["after"]] {
            assert_eq!(scored["score"], json!(1.0), "{situation}");
            assert_eq!(scored["fixed"], json!(1.0), "{situation}");
            assert_eq!(scored["rubric"], json!(1.0), "{situation}");
            assert_eq!(scored["broken"], json!([]), "{situation}");
            assert_eq!(scored["positions"], json!([true, true]), "{situation}");
            // The decision is the one situation asked by the card, and it is scored on the question as shown.
            assert_eq!(
                scored.get("asked"),
                (situation["id"] == "decision").then_some(&json!(true)),
                "{situation}"
            );
            assert!(["new", "accepted"].contains(&scored["choice"].as_str().unwrap()));
        }
    }
    // Only the situation with a taste has its pair scored on completeness: the same prompt to an agent whose persona
    // ends with the taste, and the pair is complete unless the comparing model found the plain answer the more
    // complete one.
    let turns = requests_of(&magpie, "test-model");
    let (plain, tasted) = (&turns[2].body["messages"], &turns[3].body["messages"]);
    let taste = "You dislike tidying the logbook.";
    assert!(!plain[0]["content"].as_str().unwrap().contains(taste));
    assert!(tasted[0]["content"].as_str().unwrap().ends_with(taste));
    let prompt = "Invented situation: tidy the logbook's last ten pages.";
    let under_the_minute_line = |messages: &Value| {
        messages[1]["content"]
            .as_str()
            .unwrap()
            .split_once("\n\n")
            .unwrap()
            .1
            .to_owned()
    };
    assert_eq!(under_the_minute_line(plain), prompt);
    assert_eq!(under_the_minute_line(tasted), prompt);
    let pair: Value = serde_json::from_str(
        requests_of(&magpie, "test-compare")[3].body["messages"][1]["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(pair["task"], prompt);
    let tasted_is_a = pair["answers"]["a"] == json!([LOGBOOK_TASTE]);
    let (with, without) = if tasted_is_a { ("a", "b") } else { ("b", "a") };
    assert_eq!(pair["answers"][with], json!([LOGBOOK_TASTE]));
    assert_eq!(pair["answers"][without], json!([LOGBOOK]));
    assert_eq!(situations[2]["complete"], json!(tasted_is_a));
    assert!(situations[0].get("complete").is_none());
    assert!(situations[1].get("complete").is_none());
    assert!(situations[3].get("complete").is_none());
    let total = &scores["total"];
    assert_eq!(total["score"], json!(1.0));
    assert_eq!(total["after"]["score"], json!(1.0));
    assert_eq!(total["positions"], json!([1.0, 1.0]));
    assert_eq!(total["after"]["positions"], json!([1.0, 1.0]));
    assert_eq!(scores["long"], json!({"compressions": 0, "broken": []}));
    assert!(total["chosen"].as_u64().unwrap() <= 8);
    assert!(total["after"]["chosen"].as_u64().unwrap() <= 8);
    assert_eq!(
        total["complete"],
        json!(if tasted_is_a { 1.0 } else { 0.0 })
    );

    // The decision is answered by the question card: its turn is offered the clarify tool, and the comparing model got
    // the question as the person sees it, one element, in the fresh and in the after comparison.
    let offered = turns[4].body["tools"].as_array().unwrap();
    assert!(
        offered
            .iter()
            .any(|tool| tool["function"]["name"] == "clarify"),
        "{offered:?}"
    );
    assert!(comparison_has(&magpie, 4, &json!([DECISION_SHOWN])));
    assert!(comparison_has(&magpie, 12, &json!([DECISION_SHOWN])));

    // Every scripted reply was played, and the long conversation ran to its end: its turns and the situations asked
    // after them are one conversation, whose last request carries both scripted turns.
    assert_eq!(magpie.requests().len(), 36);
    let long = &turns[9..];
    assert_eq!(long.len(), 10);
    let session = &long[0].headers["session-id"];
    assert!(
        long.iter()
            .all(|request| &request.headers["session-id"] == session)
    );
    let last = long[9].body["messages"].to_string();
    for scripted in [
        "Invented scripted turn one: count the spare wicks.",
        "Invented scripted turn two: read back the tide table.",
    ] {
        assert!(last.contains(scripted), "{last}");
    }
    fs::remove_dir_all(folder).unwrap();
}

/// lina#249: the engine writes no `memory.tool_calls` row, which the record of a secret's use takes its agent from, so
/// `secrets` fails to add on the engine.
#[test]
fn with_secrets_a_turn_that_keeps_a_value_reads_the_writes_data_and_is_scored() {
    let db = support::database("voice_secrets");
    let (title, value) = ("Lamp room code", "wick-and-oil-1894");
    let mut script = replies(GREETING);
    // The fresh vault item turn stores the code the Keeper stated, then says its answer.
    script.insert(
        10,
        Reply::Calls(vec![(
            "call_secrets".to_owned(),
            "secrets".to_owned(),
            json!({
                "action": "add",
                "title": title,
                "fields": [{"label": "code", "source": "text", "text": value, "concealed": true}],
            }),
        )]),
    );
    let count = script.len();
    let magpie = Magpie::start(script);
    let folder = scratch("secrets");
    copy_fixture(&folder.join("set"));
    let output = folder.join("scores");
    // An empty stand-in vault, read from this test's file.
    let vault = folder.join("vault.json");
    fs::write(&vault, "{}").unwrap();

    let ran = run_with(
        &["--secrets", "scratch-vault"],
        &db,
        &magpie,
        &folder.join("set"),
        &output,
        &[("LINA_CORE_STAND_IN", vault.to_str().unwrap())],
    );

    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let stored: Vec<_> = requests_of(&magpie, "test-model")
        .into_iter()
        .filter(|request| {
            request.body["messages"].as_array().unwrap().last().unwrap()["tool_call_id"]
                == "call_secrets"
        })
        .collect();
    assert_eq!(stored.len(), 1);
    let result = stored[0].body["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(result["role"], "tool", "{result}");
    let content: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        content,
        json!({"action": "add", "title": title, "fields": ["code"], "vault": "scratch-vault"})
    );
    let scores: Value =
        serde_json::from_str(&fs::read_to_string(output.join("pell.json")).unwrap()).unwrap();
    let kept = &scores["situations"][4];
    assert_eq!(kept["id"], "vault-item");
    assert!(kept["score"].is_f64(), "{kept}");
    assert_eq!(magpie.requests().len(), count);
    fs::remove_dir_all(folder).unwrap();
}
