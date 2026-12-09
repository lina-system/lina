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
/// A comparing model that says yes to every rubric question of both answers and chooses `a`.
const COMPARED: &str = r#"{"a": [true, true], "b": [true, true], "choice": "a"}"#;
/// A completeness comparison that finds `a` the more complete answer.
const MORE_A: &str = r#"{"more_complete": "a"}"#;
/// The replies that come before the long conversation's: each fresh situation's turn and comparison, and the taste.
const FRESH: usize = 18;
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

/// The requests the mock got for this model.
fn requests_of(magpie: &Magpie, model: &str) -> Vec<magpie::Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| request.body["model"] == model)
        .collect()
}

/// lina#369: the engine stores a prompt of 0 tokens for a reply that reports no usage, where this loop stores none,
/// so the compaction trigger reads 0 instead of the last reported prompt and the long conversation compacts once, not
/// twice.
#[test]
fn the_long_conversations_compressions_are_counted_with_the_turn_of_the_first() {
    let db = support::database("voice_compressions");
    let mut script = replies(GREETING);
    // The first scripted turn answers at more than the tail of the set's 2,000-token window, 1,500 characters, and
    // reports a prompt at its trigger, 1,500 tokens: the second turn starts with the summary call. The tail of the eight
    // situations moves the cut once more, at the last turn.
    script[FRESH] = Reply::Stream(
        vec!["Keeper, one more wick. ".repeat(100)],
        Some(json!({"prompt_tokens": 1_600})),
    );
    script.insert(FRESH + 1, said("Keeper counted the wicks."));
    let count = script.len();
    let magpie = Magpie::start(script);
    let folder = scratch("compressions");
    copy_fixture(&folder.join("set"));

    let scores = check(
        &db,
        &magpie,
        &folder.join("set"),
        &folder.join("scores"),
        "pell",
    );

    assert_eq!(
        scores["long"],
        json!({"compressions": 2, "first": 2, "broken": []})
    );
    let turns = requests_of(&magpie, "test-model");
    let second = turns[11].body["messages"][0]["content"].as_str().unwrap();
    assert!(second.contains("Keeper counted the wicks."), "{second}");
    assert_eq!(magpie.requests().len(), count);
    fs::remove_dir_all(folder).unwrap();
}
