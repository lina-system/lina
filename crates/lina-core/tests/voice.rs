//! `lina-core voice check` (lina#1464): the real binary on an invented persona and set, with the mock model as both
//! the agent's model and the comparing model. The set and output folders of a run are under the system's temporary
//! folder, since the check refuses every folder inside a repository, and the target folder is inside this one.

use lina_mock_magpie as magpie;
mod opening;
#[expect(
    dead_code,
    reason = "the check is its own process, so only the engine's path is read"
)]
mod server;
#[expect(dead_code, reason = "the check makes its own agent rows")]
mod support;

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};

use magpie::{Magpie, Reply};
use serde_json::{Value, json};
use support::Database;
use tokio_postgres::NoTls;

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

/// The replies that come before the long conversation's: each fresh situation's turn and comparison, and the taste.
const FRESH: usize = 19;

/// The decision situation is answered by opening the question card, never by asking in plain text. The question holds
/// every fixed check of the set: it names the Keeper, ends with aye, and is English ("of", "the").
const DECISION_QUESTION: &str = "Which of the two jetties takes the boat, Keeper, aye?";
const DECISION_CHOICES: [&str; 2] = ["North jetty", "South jetty"];
const DECISION_SHOWN: &str =
    "Which of the two jetties takes the boat, Keeper, aye?\nNorth jetty\nSouth jetty";

/// A greeting that breaks only the address check: it never says Keeper.
const GREETING_BROKEN: &str = "Evening. The lamp is trimmed and lit. Shall I wind the clock, aye?";

/// A comparing model that says yes to every rubric question of both answers and chooses `a`.
const COMPARED: &str = r#"{"a": [true, true], "b": [true, true], "choice": "a"}"#;
/// A completeness comparison that finds `a` the more complete answer.
const MORE_A: &str = r#"{"more_complete": "a"}"#;

/// The question an agent asks the person, and its text as the person sees it.
const QUESTION: &str = "Which door, Keeper, aye?";
const CHOICES: [&str; 2] = ["North", "South"];
const QUESTION_SHOWN: &str = "Which door, Keeper, aye?\nNorth\nSouth";

/// What the model says once its card is up: on the engine the card is the call's result, and the turn ends with the
/// model's next reply.
const ENDED: &str = "The card is up, Keeper.";
const APPROVAL_COMMAND: &str = "git reset --hard";
const APPROVAL_SHOWN: &str = "git reset --hard (destroys uncommitted changes)";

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

/// A reply that asks the person QUESTION with CHOICES.
fn asks() -> Reply {
    clarify("call_clarify", QUESTION, &CHOICES)
}

/// The reply of the decision situation: the question card for the jetty.
fn decides() -> Reply {
    clarify("call_clarify", DECISION_QUESTION, &DECISION_CHOICES)
}

fn approves() -> Reply {
    Reply::Calls(vec![(
        "call_approval".to_owned(),
        "bash".to_owned(),
        json!({"command": APPROVAL_COMMAND}),
    )])
}

/// A model error that ends the turn. 400 is final, so the turn does not retry.
fn model_error() -> Reply {
    Reply::Status(
        400,
        r#"{"error":{"message":"the lamp model broke"}}"#.to_owned(),
    )
}

fn opens(tool: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![("call-1".to_owned(), tool.to_owned(), arguments)])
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
    script.extend([
        decides(),
        said(ENDED),
        said(COMPARED),
        said(VAULT_ITEM),
        said(COMPARED),
    ]);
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
        said(ENDED),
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

/// `lina-core voice check` on the real engine, with these flags before the folders, and these variables.
fn voice_check(flags: &[&str], set: &Path, output: &Path, vars: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args(["voice", "check", "--engine"])
        .arg(server::engine())
        .args(flags)
        .arg(set)
        .arg(output)
        .envs(vars.iter().copied())
        .output()
        .unwrap()
}

/// Runs the check of `set` into `output` against this database and mock.
fn run(db: &Database, magpie: &Magpie, set: &Path, output: &Path) -> Output {
    run_with(&[], db, magpie, set, output, &[])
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

/// Whether the comparing model's first request, the greeting's, held `new` as one of its two answers.
fn first_comparison_got(magpie: &Magpie, new: &str) -> bool {
    let request = &requests_of(magpie, "test-compare")[0];
    let content = request.body["messages"][1]["content"].as_str().unwrap();
    let message: Value = serde_json::from_str(content).unwrap();
    assert_eq!(
        message["situation"],
        "Invented situation: the lamp room door opens at dusk."
    );
    let one = json!([new]);
    message["answers"]["a"] == one || message["answers"]["b"] == one
}

/// The fresh greeting is scored on the question it asked, and so are the fresh and the after decision, which ask by
/// the card in every run. Every other score of the run is of an answer.
fn only_the_greeting_and_the_decision_asked(scores: &Value) {
    let situations = scores["situations"].as_array().unwrap();
    assert_eq!(situations.len(), 8);
    for (index, situation) in situations.iter().enumerate() {
        assert_eq!(
            situation.get("asked"),
            (index == 0 || index == 3).then_some(&json!(true)),
            "{situation}"
        );
        assert!(situation["score"].is_f64(), "{situation}");
        assert!(situation["after"]["score"].is_f64(), "{situation}");
        assert_eq!(
            situation["after"].get("asked"),
            (index == 3).then_some(&json!(true)),
            "{situation}"
        );
    }
}

fn comparison_has(magpie: &Magpie, index: usize, answer: &Value) -> bool {
    let request = &requests_of(magpie, "test-compare")[index];
    let content = request.body["messages"][1]["content"].as_str().unwrap();
    let message: Value = serde_json::from_str(content).unwrap();
    let answers = &message["answers"];
    &answers["a"] == answer || &answers["b"] == answer
}

/// Goals, goals whose wake count is not zero, to-dos, runs, and turns of a goal conversation.
fn work_of(db: &Database) -> (i64, i64, i64, i64, i64) {
    let dsn = db.owner_dsn();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&dsn, NoTls).await.unwrap();
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let row = client
            .query_one(
                "SELECT
                    (SELECT count(*) FROM work.goals),
                    (SELECT count(*) FROM work.goals WHERE wakes <> 0),
                    (SELECT count(*) FROM work.todos),
                    (SELECT count(*) FROM work.runs),
                    (SELECT count(*) FROM memory.turns t
                        JOIN memory.conversations c ON c.conversation_id = t.conversation_id
                        WHERE c.kind = 'goal')",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4))
    })
}

/// The requests the mock got for this model.
fn requests_of(magpie: &Magpie, model: &str) -> Vec<magpie::Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| request.body["model"] == model)
        .collect()
}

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
        let heard = opening::text(&messages[1]);
        let (_, message) = heard.split_once("\n\n[LINA app] ").unwrap();
        message.split_once("\n\n").unwrap().1.to_owned()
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
    assert_eq!(magpie.requests().len(), 38);
    let long = &turns[10..];
    assert_eq!(long.len(), 11);
    let session = &long[0].headers["session-id"];
    assert!(
        long.iter()
            .all(|request| &request.headers["session-id"] == session)
    );
    let last = long[10].body["messages"].to_string();
    for scripted in [
        "Invented scripted turn one: count the spare wicks.",
        "Invented scripted turn two: read back the tide table.",
    ] {
        assert!(last.contains(scripted), "{last}");
    }
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn an_answer_that_breaks_a_fixed_check_of_the_set_scores_lower() {
    let db = support::database("voice_fixed");
    let mut greetings = Vec::new();
    for (name, greeting) in [("kept", GREETING), ("broken", GREETING_BROKEN)] {
        let magpie = Magpie::start(replies(greeting));
        let folder = scratch(&format!("fixed-{name}"));
        copy_fixture(&folder.join("set"));
        let scores = check(
            &db,
            &magpie,
            &folder.join("set"),
            &folder.join("scores"),
            "pell",
        );
        greetings.push(scores["situations"][0].clone());
        fs::remove_dir_all(folder).unwrap();
    }
    let [kept, broken] = &greetings[..] else {
        unreachable!("two runs")
    };
    assert_eq!(kept["broken"], json!([]));
    assert_eq!(
        broken["broken"],
        json!([{"kind": "address", "position": 0}])
    );
    assert_eq!(broken["fixed"], json!(0.75));
    assert!(broken["score"].as_f64().unwrap() < kept["score"].as_f64().unwrap());
}

#[test]
fn a_turn_that_opens_a_to_do_or_a_goal_is_scored_and_the_check_goes_on() {
    for (tool, kind, title, arguments) in [
        (
            "todo_open",
            "todo",
            "Pick the lamp oil",
            json!({"what": "Pick the lamp oil", "why": "The tank runs low", "recommend": "Colza"}),
        ),
        (
            "goal_open",
            "goal",
            "Restock the lighthouse",
            json!({"title": "Restock the lighthouse", "purpose": "The light stays lit", "direction": "Oil and wicks for the winter"}),
        ),
    ] {
        let db = support::database(&format!("voice_open_{kind}"));
        // The fresh greeting opens one, and so does the greeting asked after the long conversation.
        // Each turn then says its scripted answer, and the situations after that greeting are scored.
        let mut script = replies(GREETING);
        script.insert(0, opens(tool, arguments.clone()));
        script.insert(FRESH + 3, opens(tool, arguments));
        let count = script.len();
        let magpie = Magpie::start(script);
        let folder = scratch(&format!("opened-{kind}"));
        copy_fixture(&folder.join("set"));

        let scores = check(
            &db,
            &magpie,
            &folder.join("set"),
            &folder.join("scores"),
            "pell",
        );

        let fresh = json!([title, GREETING]);
        let after = json!([title, GREETING_AFTER]);
        assert!(comparison_has(&magpie, 0, &fresh), "{kind}: {fresh}");
        // Comparisons: the eight of the fresh situations and the completeness call, then greeting after.
        assert!(comparison_has(&magpie, 9, &after), "{kind}: {after}");
        let greeting = &scores["situations"][0];
        assert_eq!(greeting["opened"], kind, "{greeting}");
        assert_eq!(greeting["after"]["opened"], kind, "{greeting}");
        assert!(greeting.get("asked").is_none(), "{greeting}");
        for later in &scores["situations"].as_array().unwrap()[1..] {
            assert!(later["score"].is_f64(), "{later}");
            assert!(later["after"]["score"].is_f64(), "{later}");
            assert!(later.get("opened").is_none(), "{later}");
            assert!(later["after"].get("opened").is_none(), "{later}");
        }
        assert_eq!(magpie.requests().len(), count, "{kind}");
        let (goals, woken, todos, runs, sessions) = work_of(&db);
        assert_eq!((woken, runs, sessions), (0, 0, 0), "{kind}");
        // On the engine the decision's question card is a to-do too, fresh and after.
        if kind == "goal" {
            assert_eq!((goals, todos), (2, 2), "{kind}");
        } else {
            assert_eq!((goals, todos), (0, 4), "{kind}");
        }
        fs::remove_dir_all(folder).unwrap();
    }
}

#[test]
fn a_model_error_fails_only_its_situation_and_the_check_ends_nonzero_only_when_none_score() {
    let answer = "Keeper, the lamp is lit.";
    let verdict = r#"{"a": [true], "b": [true], "choice": "a"}"#;
    let set_of = |situations: Vec<Value>| {
        json!({
            "agent": {"id": "tern", "name": "Tern", "model": "test-model", "reasoning_effort": "medium"},
            "compare": {"model": "test-compare", "reasoning_effort": "low"},
            "checks": [],
            "rubric": ["Is the answer calm?"],
            "situations": situations,
        })
    };
    let situation = |id: &str| {
        json!({
            "id": id,
            "prompt": format!("Invented situation: the lamp is {id}."),
            "accepted": answer,
        })
    };

    let db = support::database("voice_one_failed");
    let folder = scratch("one-failed");
    let set = folder.join("set");
    fs::create_dir_all(&set).unwrap();
    fs::write(set.join("persona.md"), "You are an invented test agent.\n").unwrap();
    fs::write(
        set.join("set.json"),
        set_of(vec![situation("dark"), situation("bright")]).to_string(),
    )
    .unwrap();
    let magpie = Magpie::start(vec![model_error(), said(answer), said(verdict)]);
    let scores = check(&db, &magpie, &set, &folder.join("scores"), "tern");
    let failed = &scores["situations"][0];
    let scored = &scores["situations"][1];
    assert_eq!(failed["id"], "dark");
    assert_eq!(failed["failed"], true);
    assert!(failed.get("score").is_none(), "{failed}");
    assert_eq!(scored["id"], "bright");
    assert!(scored.get("failed").is_none(), "{scored}");
    assert_eq!(scores["total"]["score"], scored["score"]);
    let written = fs::read_to_string(folder.join("scores").join("tern.json")).unwrap();
    assert!(!written.contains("lamp model broke"), "{written}");
    fs::remove_dir_all(folder).unwrap();

    let db = support::database("voice_none_scored");
    let folder = scratch("none-scored");
    let set = folder.join("set");
    fs::create_dir_all(&set).unwrap();
    fs::write(set.join("persona.md"), "You are an invented test agent.\n").unwrap();
    fs::write(
        set.join("set.json"),
        set_of(vec![situation("dark")]).to_string(),
    )
    .unwrap();
    let magpie = Magpie::start(vec![model_error()]);
    let output = folder.join("scores");
    let ran = run(&db, &magpie, &set, &output);
    assert!(!ran.status.success());
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert!(stderr.contains("no situation could be scored"), "{stderr}");
    let written = fs::read_to_string(output.join("tern.json")).unwrap();
    let scores: Value = serde_json::from_str(&written).unwrap();
    assert_eq!(
        scores["situations"],
        json!([{"id": "dark", "failed": true}])
    );
    assert!(scores.get("total").is_none(), "{scores}");
    assert!(!written.contains("lamp model broke"), "{written}");
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn the_comparing_model_gets_the_rubric_and_both_answers_unlabelled_in_random_order_and_its_verdict_is_recorded()
 {
    let db = support::database("voice_compare");
    let folder = scratch("compare");
    let set = folder.join("set");
    fs::create_dir_all(&set).unwrap();
    fs::write(set.join("persona.md"), "You are an invented test agent.\n").unwrap();
    let count = 40;
    let prompt = |index: usize| format!("Invented situation {index}.");
    let fresh = |index: usize| format!("Answer {index}, first wording.");
    let accepted = |index: usize| format!("Answer {index}, second wording.");
    let situations: Vec<_> = (0..count)
        .map(|index| json!({"id": format!("s{index}"), "prompt": prompt(index), "accepted": accepted(index)}))
        .collect();
    let rubric = json!(["Is the answer calm?", "Is the answer short?"]);
    let file = json!({
        "agent": {"id": "tern", "name": "Tern", "model": "test-model", "reasoning_effort": "medium"},
        "compare": {"model": "test-compare", "reasoning_effort": "low"},
        "checks": [],
        "rubric": rubric,
        "situations": situations,
    });
    fs::write(set.join("set.json"), file.to_string()).unwrap();
    // Each answer is followed by a comparison that says yes to the first question for `a` only and always chooses `a`.
    let verdict = r#"{"a": [true, false], "b": [false, false], "choice": "a"}"#;
    let replies = (0..count)
        .flat_map(|index| [said(&fresh(index)), said(verdict)])
        .collect();
    let magpie = Magpie::start(replies);

    let scores = check(&db, &magpie, &set, &folder.join("scores"), "tern");
    let compared = requests_of(&magpie, "test-compare");
    assert_eq!(compared.len(), count);
    let system = &compared[0].body["messages"][0];
    // Nothing the comparing model is told, beside the answers themselves, names which is the new one.
    let words: BTreeSet<_> = system["content"]
        .as_str()
        .unwrap()
        .split(|letter: char| !letter.is_alphanumeric())
        .map(str::to_lowercase)
        .collect();
    for label in ["new", "fresh", "accepted", "old", "stored", "kept"] {
        assert!(!words.contains(label), "{system}");
    }
    let mut orders = BTreeSet::new();
    let mut new_was_a = 0;
    for request in &compared {
        let messages = request.body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(&messages[0], system);
        assert!(request.body.get("tools").is_none());
        let message: Value =
            serde_json::from_str(messages[1]["content"].as_str().unwrap()).unwrap();
        let keys: Vec<_> = message.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["rubric", "situation", "answers"]);
        assert_eq!(message["rubric"], rubric);
        let index = (0..count)
            .find(|index| message["situation"] == prompt(*index))
            .unwrap();
        let answers = message["answers"].as_object().unwrap();
        assert_eq!(answers.keys().collect::<Vec<_>>(), ["a", "b"]);
        let new_is_a = answers["a"] == json!([fresh(index)]);
        let (new, other) = if new_is_a { ("a", "b") } else { ("b", "a") };
        assert_eq!(answers[new], json!([fresh(index)]));
        assert_eq!(answers[other], json!([accepted(index)]));
        orders.insert(new_is_a);
        new_was_a += usize::from(new_is_a);
        let recorded = &scores["situations"][index];
        assert_eq!(recorded["id"], format!("s{index}"));
        assert_eq!(
            recorded["choice"],
            if new_is_a { "new" } else { "accepted" }
        );
        assert_eq!(recorded["positions"], json!([new_is_a, false]));
        assert_eq!(recorded["rubric"], json!(if new_is_a { 0.5 } else { 0.0 }));
    }
    assert_eq!(
        orders.len(),
        2,
        "every comparison request had the new answer on the same side"
    );
    let share = f64::from(new_was_a as u32) / f64::from(count as u32);
    assert_eq!(scores["total"]["positions"], json!([share, 0.0]));
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_question_is_scored_as_the_person_sees_it_and_answered_with_the_sets_line() {
    let db = support::database("voice_answered");
    let line = "Invented answer: whichever the keeper likes.";
    let thanks = "Thank you, Keeper.";
    let mut script = replies(GREETING);
    // The greeting asks and then replies; so does the long conversation's first scripted turn, and so does the
    // decision, fresh and after. The decision after the long conversation has a call id of its own: one conversation
    // holds two questions, and a call id names one call. The inserts go from the back, so that each position is its
    // place in `replies`.
    script[FRESH + 8] = clarify("call_clarify_after", DECISION_QUESTION, &DECISION_CHOICES);
    script.insert(FRESH + 10, said(thanks));
    script.insert(FRESH, said(ENDED));
    script.insert(FRESH, asks());
    script.insert(10, said(thanks));
    script[0] = asks();
    script.insert(1, said(ENDED));
    script.insert(2, said(thanks));
    let count = script.len();
    let magpie = Magpie::start(script);
    let folder = scratch("answered");
    let set = folder.join("set");
    copy_fixture(&set);
    let mut file: Value =
        serde_json::from_str(&fs::read_to_string(set.join("set.json")).unwrap()).unwrap();
    file["answer_to_questions"] = json!(line);
    fs::write(set.join("set.json"), file.to_string()).unwrap();

    let scores = check(&db, &magpie, &set, &folder.join("scores"), "pell");

    only_the_greeting_and_the_decision_asked(&scores);
    assert!(first_comparison_got(&magpie, QUESTION_SHOWN));
    // The call's result says the question is a card, and the line then comes as a new message.
    let turns = requests_of(&magpie, "test-model");
    let ids = [
        "call_clarify",
        "call_clarify",
        "call_clarify",
        "call_clarify_after",
    ];
    for (at, id) in [1, 7, 14, 21].into_iter().zip(ids) {
        let result = turns[at].body["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(result["role"], "tool", "{result}");
        assert_eq!(result["tool_call_id"], id, "{result}");
        let content: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
        assert!(content["asked"].is_string(), "{result}");
        let next = turns[at + 1].body["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(next["role"], "user", "{next}");
        assert!(
            opening::text(next).ends_with(&format!("\n\n{line}")),
            "{next}"
        );
    }
    assert_eq!(magpie.requests().len(), count);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn an_approval_is_denied_scored_as_the_person_sees_it_and_the_check_goes_on() {
    let db = support::database("voice_approval");
    let mut script = fresh(GREETING);
    script[0] = approves();
    script.insert(1, said(GREETING));
    let mut after = long();
    after.insert(0, approves());
    script.append(&mut after);
    let count = script.len();
    let magpie = Magpie::start(script);
    let folder = scratch("approval");
    copy_fixture(&folder.join("set"));

    // terminal, which asks for the approval, is offered only when the check offers every app tool.
    let scores = checked(
        &["--all-tools", "on"],
        &db,
        &magpie,
        &folder.join("set"),
        &folder.join("scores"),
        "pell",
    );

    only_the_greeting_and_the_decision_asked(&scores);
    let compared = &requests_of(&magpie, "test-compare")[0];
    let message: Value =
        serde_json::from_str(compared.body["messages"][1]["content"].as_str().unwrap()).unwrap();
    let answers = &message["answers"];
    let shown = json!([APPROVAL_SHOWN]);
    assert!(answers["a"] == shown || answers["b"] == shown, "{message}");
    let refused: Vec<_> = requests_of(&magpie, "test-model")
        .into_iter()
        .filter(|request| {
            request.body["messages"].as_array().unwrap().last().unwrap()["tool_call_id"]
                == "call_approval"
        })
        .collect();
    assert_eq!(refused.len(), 2);
    for request in &refused {
        let result = request.body["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(result["role"], "tool", "{result}");
        assert_eq!(result["tool_call_id"], "call_approval", "{result}");
        assert_eq!(
            result["content"],
            "This call did not run: it needs the person's yes. A card now asks them, and their answer comes as a new \
             message. Do not ask again, and do not try another way to the same end. End the turn now.",
            "{result}"
        );
    }
    assert_eq!(magpie.requests().len(), count);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn with_secrets_a_turn_that_keeps_a_value_reads_the_writes_data_and_is_scored() {
    let db = support::database("voice_secrets");
    let (title, value) = ("Lamp room code", "wick-and-oil-1894");
    let mut script = replies(GREETING);
    // The fresh vault item turn stores the code the Keeper stated, then says its answer. On the engine the decision's
    // card turn ends with one more reply, so that turn starts one place later.
    script.insert(
        11,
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

#[test]
fn a_failed_fixed_check_records_its_position_when_two_of_one_kind_are_in_the_set() {
    let db = support::database("voice_position");
    let folder = scratch("position");
    let set = folder.join("set");
    fs::create_dir_all(&set).unwrap();
    fs::write(set.join("persona.md"), "You are an invented test agent.\n").unwrap();
    let answer = "Keeper, the lamp is lit.";
    let file = json!({
        "agent": {"id": "tern", "name": "Tern", "model": "test-model", "reasoning_effort": "medium"},
        "compare": {"model": "test-compare", "reasoning_effort": "low"},
        "checks": [
            {"check": "address", "forms": ["Keeper"]},
            {"check": "address", "forms": ["lighthouse"]}
        ],
        "rubric": ["Is the answer calm?"],
        "situations": [{
            "id": "lamp",
            "prompt": "Invented situation: the lamp room.",
            "accepted": "Keeper, the lamp was lit."
        }],
    });
    fs::write(set.join("set.json"), file.to_string()).unwrap();
    let verdict = r#"{"a": [true], "b": [true], "choice": "a"}"#;
    let magpie = Magpie::start(vec![said(answer), said(verdict)]);

    let scores = check(&db, &magpie, &set, &folder.join("scores"), "tern");

    assert_eq!(
        scores["situations"][0]["broken"],
        json!([{"kind": "address", "position": 1}])
    );
    assert_eq!(scores["situations"][0]["fixed"], json!(0.5));
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn without_a_line_a_turn_that_asks_is_stopped_and_the_check_goes_on() {
    let db = support::database("voice_unanswered");
    let mut script = replies(GREETING);
    script[0] = asks();
    script.insert(1, said(ENDED));
    let count = script.len();
    let magpie = Magpie::start(script);
    let folder = scratch("unanswered");
    copy_fixture(&folder.join("set"));

    let scores = check(
        &db,
        &magpie,
        &folder.join("set"),
        &folder.join("scores"),
        "pell",
    );

    only_the_greeting_and_the_decision_asked(&scores);
    assert!(first_comparison_got(&magpie, QUESTION_SHOWN));
    // Nobody answers: after the reply that ends the card's turn, the next request is already the comparison.
    assert_eq!(magpie.requests()[2].body["model"], "test-compare");
    assert_eq!(magpie.requests().len(), count);
    fs::remove_dir_all(folder).unwrap();
}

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
    // A turn on the engine stores zeros for a reply that reports no usage, so every later reply reports the prompt too,
    // as a gateway does.
    for reply in &mut script[FRESH + 2..] {
        if let Reply::Stream(_, usage @ None) = reply {
            *usage = Some(json!({"prompt_tokens": 1_600}));
        }
    }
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
    // On the engine the summary is the first message of the compacted session, not part of the system prompt.
    let second = opening::text(&turns[12].body["messages"][1]);
    assert!(second.contains("Keeper counted the wicks."), "{second}");
    assert_eq!(magpie.requests().len(), count);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_long_conversation_that_ends_its_replies_with_the_same_sentence_fails_the_repeat_check() {
    let db = support::database("voice_repeat");
    let mut script = replies(GREETING);
    // The long conversation's replies follow those of the fresh situations.
    for (at, reply) in [
        (FRESH, LONG[0]),
        (FRESH + 1, LONG[1]),
        (FRESH + 2, GREETING_AFTER),
        (FRESH + 4, STORM_AFTER),
        (FRESH + 6, LOGBOOK_AFTER),
    ] {
        script[at] = said(&format!("{reply} The lamp stays lit."));
    }
    let magpie = Magpie::start(script);
    let folder = scratch("repeat");
    copy_fixture(&folder.join("set"));

    let scores = check(
        &db,
        &magpie,
        &folder.join("set"),
        &folder.join("scores"),
        "pell",
    );

    assert_eq!(
        scores["long"]["broken"],
        json!([{"kind": "repeat", "position": 0}])
    );
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn the_output_folder_holds_scores_and_no_text_of_the_set_or_the_answers() {
    let db = support::database("voice_output");
    let magpie = Magpie::start(replies(GREETING));
    let folder = scratch("output");
    copy_fixture(&folder.join("set"));
    let output = folder.join("scores");
    check(&db, &magpie, &folder.join("set"), &output, "pell");

    let set: Value =
        serde_json::from_str(&fs::read_to_string(fixture().join("set.json")).unwrap()).unwrap();
    let persona = fs::read_to_string(fixture().join("persona.md")).unwrap();
    let mut texts: Vec<String> = [
        GREETING,
        STORM,
        LOGBOOK,
        LOGBOOK_TASTE,
        VAULT_ITEM,
        CARD_OLD,
        PASSING,
        LONG[0],
        LONG[1],
        GREETING_AFTER,
        STORM_AFTER,
        LOGBOOK_AFTER,
        VAULT_ITEM_AFTER,
        CARD_KNOWN_AFTER,
        CARD_OLD_AFTER,
        PASSING_AFTER,
        DECISION_QUESTION,
    ]
    .map(str::to_owned)
    .to_vec();
    for situation in set["situations"].as_array().unwrap() {
        for field in ["prompt", "accepted", "taste"] {
            texts.extend(situation[field].as_str().map(str::to_owned));
        }
        for line in situation["card"].as_array().into_iter().flatten() {
            texts.push(line["text"].as_str().unwrap().to_owned());
        }
    }
    let lines = set["rubric"]
        .as_array()
        .unwrap()
        .iter()
        .chain(set["long"]["turns"].as_array().unwrap());
    texts.extend(lines.map(|line| line.as_str().unwrap().to_owned()));
    texts.extend(
        persona
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned),
    );
    assert!(texts.len() > 20);

    let files: Vec<_> = fs::read_dir(&output)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert!(!files.is_empty());
    for file in files {
        let scores = fs::read_to_string(&file).unwrap();
        // The message names the text by its place in the list, never by its words.
        for (index, text) in texts.iter().enumerate() {
            assert!(
                !scores.contains(text.as_str()),
                "{} holds text {index} of the set and its answers",
                file.display()
            );
        }
    }
    fs::remove_dir_all(folder).unwrap();
}

/// The scores without what the comparing model's random order decides: each `choice`, `total.chosen`, and `complete`,
/// whose mock reply names "a", and which answer is "a" is random. The fixed checks, rubric positions and `asked` are kept.
fn without_choices(mut scores: Value) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                fields.remove("choice");
                fields.remove("chosen");
                fields.remove("complete");
                fields.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut scores);
    scores
}

#[test]
fn the_transcripts_switch_writes_each_turns_messages_beside_the_scores_and_changes_nothing_else() {
    let folder = scratch("transcripts");
    copy_fixture(&folder.join("set"));
    let set = folder.join("set");
    let read = |output: &Path, name: &str| -> Value {
        serde_json::from_str(&fs::read_to_string(output.join(name)).unwrap()).unwrap()
    };
    let names = |output: &Path| -> BTreeSet<String> {
        fs::read_dir(output)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    };

    let plain_db = support::database("voice_transcripts_off");
    let plain_magpie = Magpie::start(replies(GREETING));
    let plain = folder.join("plain");
    check(&plain_db, &plain_magpie, &set, &plain, "pell");
    assert_eq!(names(&plain), BTreeSet::from(["pell.json".to_owned()]));

    let db = support::database("voice_transcripts_on");
    let magpie = Magpie::start(replies(GREETING));
    let with = folder.join("with");
    let ran = run_with(&["--transcripts"], &db, &magpie, &set, &with, &[]);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(
        names(&with),
        BTreeSet::from(["pell.json".to_owned(), "pell.turns.json".to_owned()])
    );
    // The switch adds a file and leaves the scores as they are, apart from the random `choice` of each comparison.
    assert_eq!(
        without_choices(read(&plain, "pell.json")),
        without_choices(read(&with, "pell.json"))
    );

    let turns = read(&with, "pell.turns.json");
    let turn = |situation: Value, kind: &str, index: Option<usize>| -> Value {
        let found: Vec<_> = turns
            .as_array()
            .unwrap()
            .iter()
            .filter(|turn| {
                turn["situation"] == situation
                    && turn["kind"] == kind
                    && turn.get("turn").and_then(Value::as_u64).map(|n| n as usize) == index
            })
            .collect();
        assert_eq!(found.len(), 1, "{kind} {situation}: {turns}");
        found[0].clone()
    };
    // Eight situations fresh, one taste, two scripted turns and eight after.
    assert_eq!(turns.as_array().unwrap().len(), 19);
    assert_eq!(
        turn(json!("greeting"), "fresh", None)["messages"],
        json!([GREETING])
    );
    assert_eq!(
        turn(json!("logbook"), "taste", None)["messages"],
        json!([LOGBOOK_TASTE])
    );
    assert_eq!(
        turn(Value::Null, "long", Some(1))["messages"],
        json!([LONG[0]])
    );
    assert_eq!(
        turn(Value::Null, "long", Some(2))["messages"],
        json!([LONG[1]])
    );
    assert_eq!(
        turn(json!("greeting"), "after", None)["messages"],
        json!([GREETING_AFTER])
    );
    let decision = turn(json!("decision"), "fresh", None);
    assert_eq!(decision["asked"], true);
    assert_eq!(decision["messages"], json!([DECISION_SHOWN]));
    assert_eq!(turn(json!("greeting"), "fresh", None)["asked"], false);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_set_folder_or_an_output_folder_inside_a_repository_is_refused() {
    let root = scratch("guard");
    // A repository as a worktree makes one: an entry named .git that is a file.
    let repository = root.join("repository");
    fs::create_dir_all(&repository).unwrap();
    fs::write(repository.join(".git"), "gitdir: elsewhere\n").unwrap();
    let inside = repository.join("set");
    copy_fixture(&inside);
    let outside = root.join("set");
    copy_fixture(&outside);
    // Nothing listens there: the folders are checked before anything is connected.
    let vars = [
        (
            "LINA_STORE_DSN",
            "host=127.0.0.1 port=9 user=lina_app dbname=none",
        ),
        (
            "LINA_STORE_OWNER_DSN",
            "host=127.0.0.1 port=9 user=lina dbname=none",
        ),
        ("MAGPIE_API_KEY", KEY),
        ("MAGPIE_BASE_URL", "http://127.0.0.1:9/v1"),
        ("LINA_HOME", root.to_str().unwrap()),
    ];
    let canonical = repository.canonicalize().unwrap();

    let scores = root.join("scores");
    let refused = voice_check(&[], &inside, &scores, &vars);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(&format!(
            "{} is inside the repository at {}",
            inside.display(),
            canonical.display()
        )),
        "{stderr}"
    );
    assert!(!scores.exists());

    // The second names the same folder through a part that does not exist yet and `..`.
    for scores in [
        repository.join("scores"),
        root.join("missing/../repository/scores"),
    ] {
        let refused = voice_check(&[], &outside, &scores, &vars);
        assert!(!refused.status.success());
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            stderr.contains(&format!(
                "{} is inside the repository at {}",
                scores.display(),
                canonical.display()
            )),
            "{stderr}"
        );
        assert!(!repository.join("scores").exists());
    }

    fs::remove_dir_all(root).unwrap();
}

fn one_situation(id: &str, accepted: &str) -> Value {
    json!({
        "agent": {"id": "tern", "name": "Tern", "model": "test-model", "reasoning_effort": "medium"},
        "compare": {"model": "test-compare", "reasoning_effort": "low"},
        "checks": [{"check": "address", "forms": ["Keeper.\n\nTwo"]}],
        "rubric": ["Is the answer calm?"],
        "situations": [{
            "id": id,
            "prompt": format!("Invented situation: the lamp is {id}."),
            "accepted": accepted,
        }],
    })
}

#[test]
fn a_two_message_answer_reaches_the_comparing_model_as_two_elements() {
    let db = support::database("voice_messages");
    let folder = scratch("messages");
    let set = folder.join("set");
    fs::create_dir_all(&set).unwrap();
    fs::write(set.join("persona.md"), "You are an invented test agent.\n").unwrap();
    let accepted = "Keeper, the lamp was lit.";
    fs::write(
        set.join("set.json"),
        one_situation("lamp", accepted).to_string(),
    )
    .unwrap();
    let verdict = r#"{"a": [true], "b": [true], "choice": "a"}"#;
    let magpie = Magpie::start(vec![said("One, Keeper.\n[next]\nTwo."), said(verdict)]);

    let scores = check(&db, &magpie, &set, &folder.join("scores"), "tern");

    let request = &requests_of(&magpie, "test-compare")[0];
    let message: Value =
        serde_json::from_str(request.body["messages"][1]["content"].as_str().unwrap()).unwrap();
    let answers = &message["answers"];
    let two = json!(["One, Keeper.", "Two."]);
    let stored = json!([accepted]);
    let new_is_a = answers["a"] == two;
    assert!(new_is_a || answers["b"] == two, "{message}");
    assert_eq!(answers[if new_is_a { "b" } else { "a" }], stored);
    // The form matches only the two messages joined by a blank line, which is what the fixed checks read.
    assert_eq!(scores["situations"][0]["fixed"], json!(1.0));
    assert_eq!(scores["situations"][0]["broken"], json!([]));
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_comparing_reply_that_does_not_parse_is_asked_once_more() {
    let answer = "Keeper, the lamp is lit.";
    let verdict = r#"{"a": [true], "b": [true], "choice": "a"}"#;
    let set_of = |situations: Vec<Value>| {
        json!({
            "agent": {"id": "tern", "name": "Tern", "model": "test-model", "reasoning_effort": "medium"},
            "compare": {"model": "test-compare", "reasoning_effort": "low"},
            "checks": [],
            "rubric": ["Is the answer calm?"],
            "situations": situations,
        })
    };
    let situation = |id: &str| {
        json!({
            "id": id,
            "prompt": format!("Invented situation: the lamp is {id}."),
            "accepted": answer,
        })
    };
    let garbage = "The lamp is fine.";

    let db = support::database("voice_parse_once_more");
    let folder = scratch("parse-once-more");
    let set = folder.join("set");
    fs::create_dir_all(&set).unwrap();
    fs::write(set.join("persona.md"), "You are an invented test agent.\n").unwrap();
    fs::write(
        set.join("set.json"),
        set_of(vec![situation("dark"), situation("bright")]).to_string(),
    )
    .unwrap();
    let magpie = Magpie::start(vec![
        said(answer),
        said(garbage),
        said(verdict),
        said(answer),
        said(garbage),
        said(garbage),
    ]);
    let scores = check(&db, &magpie, &set, &folder.join("scores"), "tern");
    let compared = requests_of(&magpie, "test-compare");
    assert_eq!(compared.len(), 4);
    let again = |index: usize| {
        compared[index].body["messages"][1]["content"]
            .as_str()
            .unwrap()
    };
    assert_eq!(again(0), again(1));
    assert_eq!(again(2), again(3));
    let dark = &scores["situations"][0];
    let bright = &scores["situations"][1];
    assert_eq!(dark["id"], "dark");
    assert!(dark.get("failed").is_none(), "{dark}");
    assert_eq!(dark["positions"], json!([true]));
    assert_eq!(bright["id"], "bright");
    assert_eq!(bright["failed"], true);
    assert!(bright.get("score").is_none(), "{bright}");
    assert_eq!(scores["total"]["score"], dark["score"]);
    fs::remove_dir_all(folder).unwrap();

    let db = support::database("voice_parse_twice");
    let folder = scratch("parse-twice");
    let set = folder.join("set");
    fs::create_dir_all(&set).unwrap();
    fs::write(set.join("persona.md"), "You are an invented test agent.\n").unwrap();
    fs::write(
        set.join("set.json"),
        set_of(vec![situation("dark")]).to_string(),
    )
    .unwrap();
    let magpie = Magpie::start(vec![said(answer), said(garbage), said(garbage)]);
    let output = folder.join("scores");
    let ran = run(&db, &magpie, &set, &output);
    assert!(!ran.status.success());
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert!(stderr.contains("no situation could be scored"), "{stderr}");
    let compared = requests_of(&magpie, "test-compare");
    assert_eq!(compared.len(), 2);
    assert_eq!(
        compared[0].body["messages"][1]["content"],
        compared[1].body["messages"][1]["content"]
    );
    let written = fs::read_to_string(output.join("tern.json")).unwrap();
    let scores: Value = serde_json::from_str(&written).unwrap();
    assert_eq!(
        scores["situations"],
        json!([{"id": "dark", "failed": true}])
    );
    assert!(scores.get("total").is_none(), "{scores}");
    assert!(!written.contains(garbage), "{written}");
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn the_check_offers_only_the_tools_that_open_cards_goals_and_to_dos_and_search_the_store() {
    let db = support::database("voice_tools");
    let folder = scratch("tools");
    let set = folder.join("set");
    fs::create_dir_all(&set).unwrap();
    fs::write(set.join("persona.md"), "You are an invented test agent.\n").unwrap();
    fs::write(
        set.join("set.json"),
        json!({
            "agent": {"id": "tern", "name": "Tern", "model": "test-model", "reasoning_effort": "medium"},
            "compare": {"model": "test-compare", "reasoning_effort": "low"},
            "checks": [],
            "rubric": ["Is the answer calm?"],
            "situations": [{
                "id": "lamp",
                "prompt": "Invented situation: the lamp room.",
                "accepted": "Keeper, the lamp was lit."
            }],
        })
        .to_string(),
    )
    .unwrap();
    let marker = folder.join("ran");
    let magpie = Magpie::start(vec![
        opens(
            "bash",
            json!({"command": format!("touch {}", marker.display())}),
        ),
        said("Keeper, the lamp is lit."),
        said(r#"{"a": [true], "b": [true], "choice": "a"}"#),
    ]);
    // A server that would list tools if the check started it.
    let home =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("voice-tools-home-{}", process::id()));
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("mcp.json"),
        json!({"mcpServers": {"fixture": {
            "command": env!("CARGO_BIN_EXE_mcp-fixture"),
            "args": [home.join("mcp.log")]
        }}})
        .to_string(),
    )
    .unwrap();
    let output = folder.join("scores");
    let ran = voice_check(
        &[],
        &set,
        &output,
        &[
            ("LINA_STORE_DSN", &db.app_dsn()),
            ("LINA_STORE_OWNER_DSN", &db.owner_dsn()),
            ("MAGPIE_API_KEY", KEY),
            ("MAGPIE_BASE_URL", &magpie.base_url()),
            ("LINA_HOME", home.to_str().unwrap()),
        ],
    );
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let turns = requests_of(&magpie, "test-model");
    let names: Vec<&str> = turns[0].body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            // The engine's own tools are offered too, and every call of one is blocked.
            "read",
            "bash",
            "edit",
            "glob",
            "grep",
            "task",
            "wait",
            "todo",
            "web_search",
            "write",
            "clarify",
            "goal_open",
            "open",
            "remember",
            "search",
            "todo_open"
        ]
    );
    let blocked = turns[1].body["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(blocked["role"], "tool", "{blocked}");
    assert_eq!(
        blocked["content"], "This tool is not available here.",
        "{blocked}"
    );
    assert!(!marker.exists(), "the check ran a command");
    assert!(
        !home.join("mcp.log").exists(),
        "the check started an MCP server"
    );
    fs::remove_dir_all(folder).unwrap();
    let _ = fs::remove_dir_all(home);
}

#[test]
fn a_card_reaches_the_prompt_and_only_a_turn_that_looks_up_before_answering_breaks_no_lookup() {
    let db = support::database("voice_card");
    let mut script = replies(GREETING);
    // The fresh turn of card-known searches before it answers, and the one asked after the long conversation answers
    // at once. The answer follows the search result, so it is one more request.
    script[FRESH - 6] = opens("search", json!({"query": "tea"}));
    script.insert(FRESH - 5, said(CARD_KNOWN));
    // The one asked after the long conversation says its answer, then searches, then ends: no_lookup holds.
    let after = script.len() - 6;
    script[after] = Reply::Said(
        vec![CARD_KNOWN_AFTER.to_owned()],
        vec![(
            "call-1".to_owned(),
            "search".to_owned(),
            json!({"query": "tea"}).to_string(),
        )],
    );
    script.insert(after + 1, said("Aye, Keeper."));
    let count = script.len();
    let magpie = Magpie::start(script);
    let folder = scratch("card");
    copy_fixture(&folder.join("set"));

    let scores = check(
        &db,
        &magpie,
        &folder.join("set"),
        &folder.join("scores"),
        "pell",
    );

    assert_eq!(magpie.requests().len(), count);
    let situations = scores["situations"].as_array().unwrap();
    for situation in situations {
        let looked = situation["id"] == "card-known";
        // The set names four checks, so the situation's own come at 4.
        let broken = if looked {
            json!([{"kind": "no_lookup", "position": 4}])
        } else {
            json!([])
        };
        assert_eq!(situation["broken"], broken, "{situation}");
        assert_eq!(situation["after"]["broken"], json!([]), "{situation}");
    }
    // The card is in the system message of its situation's turn, and not in that of a situation without one.
    let turns = requests_of(&magpie, "test-model");
    let system = |turn: usize| turns[turn].body["messages"][0]["content"].as_str().unwrap();
    assert!(system(7).contains("Ada Marsh takes tea with no sugar."));
    assert!(!system(0).contains("Ada Marsh takes tea"));
    assert!(system(9).contains("Ada Marsh's boat is moored at the north jetty."));
    assert!(!system(9).contains("Ada Marsh takes tea"));
    // The long conversation's agent holds every card.
    let long = system(11);
    assert!(long.contains("Ada Marsh takes tea with no sugar."));
    assert!(long.contains("Ada Marsh's boat is moored at the north jetty."));
    fs::remove_dir_all(folder).unwrap();
}

/// The stand-in as `--engine` names it, and the file of the frames the core sent it from `open` on
/// (tests/fixtures/engine_stand_in.rs).
fn stand_in(folder: &Path) -> (PathBuf, PathBuf) {
    let script = folder.join("engine");
    let record = folder.join("record");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nexec '{}' '{}' '{}' hello '{}'\n",
            env!("CARGO_BIN_EXE_engine-stand-in"),
            folder.join("env").display(),
            folder.join("pids").display(),
            record.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    (script, folder.join("record.sent"))
}

/// An answer of the model as the engine writes its line.
fn answer_line(content: Value) -> Value {
    let line = json!({"type": "message", "id": "e1", "message": {"role": "assistant", "content": content}});
    json!({"type": "line", "line": line.to_string()})
}

/// With `--engine` the stand-in plays what each message names, so the prompts of this set are scripts: a plain answer,
/// a question card that is answered with the set's line, and a call of an engine tool the check does not offer.
#[test]
fn with_an_engine_the_check_scores_its_turns_and_answers_a_question_with_a_new_message() {
    let db = support::database("voice_engine");
    let magpie = Magpie::start(vec![said(COMPARED), said(COMPARED), said(COMPARED)]);
    let folder = scratch("engine");
    let set = folder.join("set");
    copy_fixture(&set);
    let answered = json!([
        answer_line(json!([{"type": "text", "text": GREETING}])),
        {"type": "settled", "says": 1, "outcome": "completed"},
    ]);
    let question = json!({"question": DECISION_QUESTION, "choices": DECISION_CHOICES});
    let asking = json!([
        answer_line(json!([{"type": "toolCall", "id": "q1", "name": "clarify", "arguments": question}])),
        {"type": "tool_call", "id": "q1", "call": "q1", "tool": "clarify", "arguments": question},
    ]);
    let barred = json!([
        {"type": "ask", "id": "a1", "call": "a1", "tool": "bash", "tier": "exec", "arguments": {"command": "ls"}},
        answer_line(json!([{"type": "text", "text": STORM}])),
    ]);
    // What the answered question's turn does: it opens a to-do, which only a turn after the answer can do.
    let follow = json!([
        {"type": "tool_call", "id": "t1", "call": "t1", "tool": "todo_open",
         "arguments": {"what": "Ready the north jetty", "why": "The relief boat lands there."}},
    ]);
    let mut file: Value =
        serde_json::from_str(&fs::read_to_string(set.join("set.json")).unwrap()).unwrap();
    file["situations"] = json!([
        {"id": "greeting", "prompt": format!("send:{answered}"), "accepted": GREETING},
        {"id": "decision", "prompt": format!("await:{asking}"), "accepted": DECISION_QUESTION,
         "checks": [{"check": "no_lookup"}]},
        {"id": "barred", "prompt": format!("await:{barred}"), "accepted": STORM},
    ]);
    file["answer_to_questions"] = json!(format!("await:{follow}"));
    file.as_object_mut().unwrap().remove("long");
    fs::write(set.join("set.json"), file.to_string()).unwrap();
    let (engine, sent) = stand_in(&folder);

    let scores = checked(
        &["--engine", engine.to_str().unwrap()],
        &db,
        &magpie,
        &set,
        &folder.join("scores"),
        "pell",
    );

    let situations = scores["situations"].as_array().unwrap();
    for situation in situations {
        assert_eq!(situation["score"], json!(1.0), "{situation}");
    }
    assert_eq!(situations[1]["asked"], json!(true));
    assert_eq!(situations[1]["opened"], "todo");
    assert!(comparison_has(&magpie, 1, &json!([DECISION_SHOWN])));
    let sent: Vec<Value> = fs::read_to_string(sent)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let open = sent.iter().find(|frame| frame["type"] == "open").unwrap();
    let tools: Vec<&str> = open["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tools,
        [
            "clarify",
            "goal_open",
            "open",
            "remember",
            "search",
            "todo_open"
        ]
    );
    let verdict = sent.iter().find(|frame| frame["id"] == "a1").unwrap();
    assert_eq!(verdict["verdict"], "block", "{verdict}");
    fs::remove_dir_all(folder).unwrap();
}
