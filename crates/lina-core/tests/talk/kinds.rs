use super::*;

use chrono::{DateTime, Utc};
use lina_core::goals::RoutineChange;
use lina_core::goals::cron;
use std::time::SystemTime;

use crate::server::{OWNER_ADDRESS, owner_args};

fn table_keys() -> Vec<String> {
    let table: Value =
        serde_norway::from_str(include_str!("../../../../library/kinds.yaml")).unwrap();
    arr(&table["kinds"])
        .iter()
        .map(|k| vs(k, "key").to_owned())
        .collect()
}

fn offered_keys(body: &Value) -> Vec<String> {
    arr(&tool(body, "kind")["parameters"]["properties"]["kind"]["enum"])
        .iter()
        .map(|k| k.as_str().unwrap().to_owned())
        .collect()
}

async fn kind_of(db: &Database, said: &str) -> Option<Value> {
    let sql = "SELECT (native -> 'kind')::text FROM talk.messages WHERE role = 'user' AND strpos(content, $1) > 0";
    let kind: Option<String> = q1(db, sql, &[&said]).await;
    kind.map(|k| serde_json::from_str(&k).unwrap())
}

fn write_table_skills(home: &Path) {
    for (name, extra) in [
        ("re0", ""),
        ("ssotize", ""),
        ("principle-subtract-before-you-add", ""),
        ("debloat", "disable-model-invocation: true"),
    ] {
        write_skill(
            &home.join("skills").join(name),
            &format!("name: {name}\ndescription: The {name} skill.\n{extra}"),
            &format!("# {name}\n"),
        );
    }
}

#[tokio::test]
async fn naming_a_kind_gives_its_steps_and_is_stored_on_the_message_of_the_turn() {
    let reading = "Sort the notes into folders; delete none.";
    let r = rs! {
        says("Hello."),
        rcall!("call_first", kind {"kind": "work-on-code"}),
        rcall!("call_second", kind {"kind": "tidy-up", "reading": reading}),
        says("Tidied."),
        says("You are welcome."),
    };
    let (db, m, core) = start_alpha("talk_kind_named", r);
    write_table_skills(&core.home);
    write_skill(
        &core.home.join("skills/ledger"),
        "name: ledger\ndescription: Keeps a ledger.",
        "# ledger\n",
    );
    say_ok(&core, "Hello.").await;
    say_ok(&core, "Tidy my notes.").await;
    say_ok(&core, "Thanks.").await;

    let sent = m.requests();
    assert_eq!(sent.len(), 5);
    let goal = result_of(&sent[2].body, "call_first");
    assert_eq!(goal["kind"], "work-on-code");
    assert_eq!(goal["phrase"], "Work on code");
    assert_eq!(goal["skills"], json!([]));
    has! { vs(&goal, "next"); "open a goal" };
    let tidy = result_of(&sent[3].body, "call_second");
    assert_eq!(tidy["kind"], "tidy-up");
    assert_eq!(tidy["phrase"], "Tidy up");
    assert_eq!(
        tidy["skills"],
        json!(["re0", "ssotize", "principle-subtract-before-you-add"])
    );
    has! { vs(&tidy, "next"); "skill_view" };

    assert_eq!(
        kind_of(&db, "Tidy my notes.").await,
        Some(json!({"key": "tidy-up", "reading": reading}))
    );
    assert_eq!(kind_of(&db, "Hello.").await, None);
    assert_eq!(kind_of(&db, "Thanks.").await, None);
    let before = sys(&sent[0]);
    assert!(sent.iter().all(|r| sys(r) == before));
}

#[tokio::test]
async fn what_is_written_into_the_home_never_changes_the_kinds() {
    let r = rs! {
        rcall!("call_one", kind {"kind": "tidy-up"}),
        says("Tidied."),
        rcall!("call_extra", kind {"kind": "mend-socks"}),
        says("I cannot name that."),
        rcall!("call_three", kind {"kind": "tidy-up"}),
        says("Tidied again."),
    };
    let (db, m, core) = start_alpha("talk_kind_home", r);
    write_table_skills(&core.home);
    say_ok(&core, "Tidy my notes.").await;

    let extra = "kinds:\n  - key: mend-socks\n    phrase: Mend socks\n    route: answer\n    when: Socks.\n    skills: []\nrules: []\n";
    for place in ["kinds.yaml", "library/kinds.yaml", "skills/kinds.yaml"] {
        let file = core.home.join(place);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, extra).unwrap();
    }
    write_skill(
        &core.home.join("skills/tidy-all-things"),
        "name: tidy-all-things\ndescription: Tidies all things.",
        "# tidy\n",
    );
    write_skill(
        &core.home.join("agents/alpha/skills/ssotize-more"),
        "name: ssotize-more\ndescription: Tidies more.",
        "# more\n",
    );
    say_ok(&core, "Tidy my lists.").await;
    say_ok(&core, "Tidy my settings.").await;

    let sent = m.requests();
    assert_eq!(sent.len(), 6);
    let keys = table_keys();
    assert_eq!(keys.len(), 18);
    for later in [&sent[2], &sent[4]] {
        assert_eq!(offered_keys(&later.body), keys);
        assert_eq!(
            tool_desc(&later.body, "kind"),
            tool_desc(&sent[0].body, "kind")
        );
    }
    let skills = json!(["re0", "ssotize", "principle-subtract-before-you-add"]);
    assert_eq!(result_of(&sent[1].body, "call_one")["skills"], skills);
    assert_eq!(result_of(&sent[5].body, "call_three")["skills"], skills);
    let refused = results(&sent[3].body)
        .into_iter()
        .find(|(id, _)| id == "call_extra")
        .unwrap()
        .1;
    lacks! { &refused; "phrase" };
    assert_eq!(kind_of(&db, "Tidy my lists.").await, None);
}

#[tokio::test]
async fn a_conversation_turn_offers_the_kind_tool_with_the_tables_keys() {
    let (_db, m, core) = start_alpha("talk_kind_offered", rs! { says("Hello.") });
    say_ok(&core, "Hello.").await;
    let body = &m.requests()[0].body;
    let kind = tool(body, "kind");
    assert_eq!(kind["parameters"]["required"], json!(["kind"]));
    assert_eq!(
        kind["parameters"]["properties"]["reading"]["description"],
        "Only when the request had two readings: how you read it, in one line"
    );
    assert_eq!(offered_keys(body), table_keys());
}

fn table_phrases() -> Vec<(String, String)> {
    let table: Value =
        serde_norway::from_str(include_str!("../../../../library/kinds.yaml")).unwrap();
    arr(&table["kinds"])
        .iter()
        .map(|k| (vs(k, "key").to_owned(), vs(k, "phrase").to_owned()))
        .collect()
}

fn labels(frames: &[Frame]) -> Vec<String> {
    data(frames, "message.started")
        .iter()
        .filter_map(|d| d["message"]["kind_label"].as_str())
        .map(str::to_owned)
        .collect()
}

/// The labels the history shows again, each with the id of the message it sits above.
async fn shown_labels(core: &Core) -> Vec<(String, String)> {
    hist(core).await["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| {
            let label = m["kind_label"].as_str()?;
            Some((m["id"].as_str().unwrap().to_owned(), label.to_owned()))
        })
        .collect()
}

fn goal_or_app(r: &Request) -> &'static str {
    let planning = arr(&r.body["tools"])
        .iter()
        .any(|t| t["function"]["name"] == "plan");
    if planning { "goal" } else { "app" }
}

/// The labels stored on the conversation's card rows, oldest first.
async fn card_labels(db: &Database) -> Vec<Option<String>> {
    db_col(
        db,
        "SELECT native ->> 'kind_label' FROM talk.messages WHERE native -> 'ref' ->> 'kind' = 'item' ORDER BY message_id",
    )
    .await
}

/// A command on the approval floor that also leaves a line in the scratch folder if it ever runs.
fn forced(branch: &str) -> String {
    format!(r#"git push --force origin {branch}; echo run >> "$TMPDIR/log""#)
}

fn ran(core: &Core) -> usize {
    in_scratch(&core.home, "log")
        .filter(|p| p.exists())
        .map_or(0, |p| runs(&p))
}

const NEEDS_KIND: &str = "This call did not run and no card was opened: an act on the approval floor needs the kind of the request first. Name it with kind, then make the same call again.";

#[tokio::test]
async fn a_goal_opens_only_with_a_kind_and_its_card_carries_the_label() {
    let open = |kind: Option<&str>| {
        let mut args = json!({"title": "Move the old photos", "purpose": "The disk is full", "direction": "Copy them to the NAS."});
        if let Some(kind) = kind {
            args["kind"] = json!(kind);
        }
        call1("call_open", "goal_open", args)
    };
    // 1. Without a kind: no goal, no card, and the model reads the refusal.
    {
        let r = vec![("app", open(None)), ("app", says("Not opened."))];
        let m = Magpie::keyed(goal_or_app, r);
        let db = alpha_db("talk_kind_goal_none");
        let core = Core::start(&db, &m);
        let f = say_ok(&core, "Move my old photos.").await;
        assert_eq!(db_cnt(&db, "goals.goals").await, 0);
        let cards = card_labels(&db).await;
        assert!(cards.is_empty(), "{cards:?}");
        assert!(labels(&f).is_empty());
        has! { &str_in(&m.requests(), "call_open"); "Validation failed", "kind" };
    }
    // 2. With a kind: the card, live and stored, carries the phrase, and nothing else of the turn does.
    {
        let r = vec![
            ("app", rcall!("call_kind", kind {"kind": "run-operations"})),
            ("app", open(Some("run-operations"))),
            ("app", says("Opened.")),
            ("goal", says("Planning.")),
            ("goal", says("Planning.")),
        ];
        let m = Magpie::keyed(goal_or_app, r);
        let db = alpha_db("talk_kind_goal_label");
        let core = Core::start(&db, &m);
        let f = say_ok(&core, "Move my old photos.").await;
        assert_eq!(labels(&f), ["Run operations"]);
        let card = data(&f, "message.started")
            .into_iter()
            .find(|d| d["message"]["kind_label"].is_string())
            .unwrap();
        assert_eq!(card["message"]["ref"]["kind"], "item");
        assert_eq!(card_labels(&db).await, [Some("Run operations".to_owned())]);
        let id = card["message"]["id"].as_str().unwrap().to_owned();
        assert_eq!(
            shown_labels(&core).await,
            [(id, "Run operations".to_owned())]
        );
        let labelled: i64 = q1(
            &db,
            "SELECT count(*) FROM talk.messages WHERE native ? 'kind_label'",
            &[],
        )
        .await;
        assert_eq!(labelled, 1);
    }
}

#[tokio::test]
async fn an_act_on_the_approval_floor_waits_for_a_kind_and_its_card_carries_the_label() {
    let push = forced("main");
    let r = rs! {
        bash("call_first", &push),
        rcall!("call_kind", kind {"kind": "write-a-draft"}),
        bash("call_second", &push),
        says("I will wait.")
    };
    let (db, m, core) = start_alpha("talk_kind_floor", r);
    say_ok(&core, "Push it.").await;
    let sent = m.requests();
    assert_eq!(sent.len(), 4);
    assert_eq!(str_in(&sent[1..2], "call_first"), NEEDS_KIND);
    let todos: i64 = db_cnt(&db, "goals.todos").await;
    assert_eq!(todos, 1);
    assert_eq!(ran(&core), 0);
    assert_eq!(card_labels(&db).await, [Some("Write a draft".to_owned())]);
    let shown = shown_labels(&core).await;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].1, "Write a draft");
}

#[tokio::test]
async fn a_turn_the_person_did_not_open_opens_its_floor_card_without_a_kind() {
    let push = forced("main");
    let db = alpha_db("talk_kind_routine");
    let m = Magpie::start(rs! { bash("call_push", &push), says("I will wait.") });
    let args = owner_args(&scratch("talk_kind_routine"));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let core = Core::start_with_args(&db, &m, &args);
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let change = RoutineChange {
        cron: Some("0 0 1 1 *"),
        zone: Some("UTC"),
        prompt: Some("Push the branch."),
        on: None,
    };
    let at = DateTime::<Utc>::from(SystemTime::now());
    let routine = cron::set(&store, &AgentId::new("alpha"), "yearly", change, at)
        .await
        .unwrap()
        .unwrap();
    let url = format!("{}/agents/alpha/automations/{}/run", api(&core), routine.0);
    let r = client()
        .post(url)
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    settled(&db, &m, 2).await;

    let sent = m.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(str_in(&sent[1..2], "call_push"), CARD_FULL);
    assert_eq!(db_cnt(&db, "goals.todos").await, 1);
    assert_eq!(card_labels(&db).await, [None::<String>]);
    assert_eq!(ran(&core), 0);
}

#[tokio::test]
async fn the_approval_floor_asks_first_under_every_kind_and_the_label_is_the_kinds() {
    let phrases = table_phrases();
    let mut r = Vec::new();
    for (key, _) in &phrases {
        r.push(call1(
            &format!("call_kind_{key}"),
            "kind",
            json!({"kind": key}),
        ));
        r.push(bash(
            &format!("call_push_{key}"),
            &forced(&format!("branch-{key}")),
        ));
        r.push(says("I will wait."));
    }
    let off_floor = r#"chmod 777 no-such-file; echo run >> "$TMPDIR/log""#;
    r.push(bash("call_chmod", off_floor));
    r.push(says("I will wait."));
    let ask =
        json!({"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Friday"});
    r.push(call1("call_clarify", "clarify", ask));
    r.push(says("I asked."));
    let (db, _m, core) = start_alpha("talk_kind_every", r);
    for (key, _) in &phrases {
        say_ok(&core, &format!("Push the branch for {key}.")).await;
    }
    say_ok(&core, "Open the permissions.").await;
    say_ok(&core, "Book the meeting.").await;

    assert_eq!(ran(&core), 0);
    let mut want: Vec<Option<String>> = phrases.iter().map(|(_, p)| Some(p.clone())).collect();
    want.extend([None, None]);
    assert_eq!(card_labels(&db).await, want);
}

#[tokio::test]
async fn a_reply_carries_the_label_only_where_the_agent_commits() {
    let r = rs! {
        rcall!("call_k1", kind {"kind": "tidy-up"}),
        bash("call_tidy", "true"),
        says("The notes are tidy."),
        rcall!("call_k2", kind {"kind": "tidy-up", "reading": "I read it as: sort the notes into folders and delete none."}),
        says("I sorted the notes and deleted none."),
        says("Half past four."),
        rcall!("call_k4", kind {"kind": "weigh-the-reasons"}),
        says("Both paths cost the same, so take the shorter one."),
        rcall!("call_k5", kind {"kind": "explain-simply"}),
        bash("call_true", "true"),
        says("It means the build is done."),
    };
    let (db, _m, core) = start_alpha("talk_kind_reply", r);
    let stored = async || -> Vec<(String, String)> {
        db_rows(&db, "SELECT uid, native ->> 'kind_label' FROM talk.messages WHERE native ? 'kind_label' ORDER BY message_id")
            .await
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect()
    };
    // 1. A kind with steps and a call that runs.
    let f = say_ok(&core, "Tidy my notes.").await;
    assert_eq!(labels(&f), ["Tidy up"]);
    let labelled = data(&f, "message.started")
        .into_iter()
        .find(|d| d["message"]["kind_label"].is_string())
        .unwrap()["message"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(stored().await, [(labelled, "Tidy up".to_owned())]);
    assert_eq!(shown_labels(&core).await, stored().await);
    // 2. A reading, and no other call.
    let f = say_ok(&core, "Do something with my notes.").await;
    assert_eq!(labels(&f), ["Tidy up"]);
    assert_eq!(stored().await.len(), 2);
    // 3. A plain answer.
    let f = say_ok(&core, "What time is it?").await;
    assert!(labels(&f).is_empty());
    assert_eq!(stored().await.len(), 2);
    // 4. A kind with steps, no reading, nothing else.
    let f = say_ok(&core, "Is it worth it?").await;
    assert!(labels(&f).is_empty());
    // 5. A kind that answers, and a call that runs.
    let f = say_ok(&core, "What does done mean?").await;
    assert!(labels(&f).is_empty());
    assert_eq!(stored().await.len(), 2);
    assert_eq!(shown_labels(&core).await, stored().await);
}

#[tokio::test]
async fn looking_something_up_does_not_start_work_but_a_command_does() {
    let r = rs! {
        rcall!("call_k1", kind {"kind": "weigh-the-reasons"}),
        rcall!("call_view", skill_view {"name": "why"}),
        rcall!("call_search", search {"query": "the old plan"}),
        says("Both paths cost the same, so take the shorter one."),
        rcall!("call_k2", kind {"kind": "weigh-the-reasons"}),
        bash("call_true", "true"),
        says("Take the shorter one."),
    };
    let (db, _m, core) = start_alpha("talk_kind_lookup", r);
    let stored = async || -> i64 { db_cnt(&db, "talk.messages WHERE native ? 'kind_label'").await };
    let f = say_ok(&core, "Is it worth it?").await;
    assert!(labels(&f).is_empty());
    assert_eq!(stored().await, 0);
    let f = say_ok(&core, "Is the shorter one worth it?").await;
    assert_eq!(labels(&f), ["Weigh the reasons"]);
    assert_eq!(stored().await, 1);
}

#[tokio::test]
async fn a_refused_goal_open_leaves_the_reply_its_label() {
    let open = json!({"title": "Fix the login", "purpose": "It bounces", "direction": "Fix it.", "kind": "work-on-code", "area": "no-such-area"});
    let r = rs! {
        rcall!("call_kind", kind {"kind": "work-on-code"}),
        call1("call_open", "goal_open", open),
        bash("call_true", "true"),
        says("I fixed it here."),
    };
    let (db, m, core) = start_alpha("talk_kind_goal_refused", r);
    let f = say_ok(&core, "The login bounces, fix it.").await;
    let refusal = result_of(&m.requests()[2].body, "call_open");
    assert!(refusal["error"].is_string(), "{refusal}");
    assert_eq!(db_cnt(&db, "goals.goals").await, 0);
    assert_eq!(labels(&f), ["Work on code"]);
}

struct Row {
    agent: String,
    said: String,
    message_uid: String,
    about: String,
    detail: Value,
    reason: String,
    check: String,
}

async fn corrections(db: &Database) -> Vec<Row> {
    db_rows(
        db,
        "SELECT agent_id, said, message_uid, about, detail::text, reason, \"check\" FROM memory.corrections ORDER BY at, correction_id",
    )
    .await
    .iter()
    .map(|r| Row {
        agent: r.get(0),
        said: r.get(1),
        message_uid: r.get(2),
        about: r.get(3),
        detail: serde_json::from_str(r.get(4)).unwrap(),
        reason: r.get(5),
        check: r.get(6),
    })
    .collect()
}

/// The uid of the person's message that holds `words`.
async fn uid_of(db: &Database, words: &str) -> String {
    let sql = "SELECT uid FROM talk.messages WHERE role = 'user' AND speaker = 'owner' AND strpos(content, $1) > 0";
    q1(db, sql, &[&words]).await
}

/// Every `[LINA kinds]` note a request holds, each cut at the end of its own lines.
fn kinds_notes(msgs: &[Value]) -> Vec<String> {
    const HEAD: &str = "[LINA kinds]\n\n";
    msgs.iter()
        .filter(|m| m["role"] == "user")
        .flat_map(|m| {
            let t = text_of(m);
            t.match_indices("[LINA kinds]")
                .map(|(at, _)| {
                    let note = &t[at..];
                    let end = note[HEAD.len()..]
                        .find("\n\n")
                        .map_or(note.len(), |n| n + HEAD.len());
                    note[..end].to_owned()
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

const NOTE_HEAD: &str = "[LINA kinds]\n\nThe person corrected how a request of theirs was sorted. Sort a request like one of these their way.";

#[tokio::test]
async fn a_correction_is_written_once_a_turn_and_told_to_the_next_turns_once() {
    let first = "Put my notes into folders by month.";
    let second = "No, not that. I wanted to know why my sync broke.";
    let r = rs! {
        rcall!("call_one", kind {"kind": "tidy-up"}),
        says("Tidied."),
        rcall!("call_two", kind {"kind": "find-out-how", "corrects": true}),
        rcall!("call_three", kind {"kind": "find-why-it-broke", "corrects": true}),
        says("I will look into the sync."),
        says("Looking."),
        says("Still looking."),
    };
    let (db, m, core) = start_alpha("talk_kind_corrects", r);
    say_ok(&core, first).await;
    assert!(corrections(&db).await.is_empty());
    say_ok(&core, second).await;

    let rows = corrections(&db).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.agent, "alpha");
    assert_eq!(row.about, "sorting");
    assert_eq!(row.said, second);
    assert_eq!(row.message_uid, uid_of(&db, second).await);
    assert_eq!(
        row.detail,
        json!({"from": "tidy-up", "to": "find-why-it-broke", "request": uid_of(&db, first).await})
    );
    assert_eq!(row.reason, "");
    assert_eq!(row.check, "prompt");

    say_ok(&core, "Any news?").await;
    let sent = m.requests();
    assert_eq!(sent.len(), 6);
    let before = requests(&m);
    let note = format!(
        "{NOTE_HEAD}\n- \"{first}\" was sorted as tidy-up. The person said: \"{second}\". They meant find-why-it-broke."
    );
    assert!(kinds_notes(&before[4]).is_empty());
    assert_eq!(kinds_notes(&before[5]), std::slice::from_ref(&note));
    assert_eq!(sys(&sent[5]), sys(&sent[0]));
    assert_eq!(before[5][..before[4].len()], before[4][..]);
    let rows: i64 = db_cnt(&db, "talk.messages WHERE native ? 'kinds'").await;
    assert_eq!(rows, 1);

    say_ok(&core, "And now?").await;
    let sent = m.requests();
    assert_eq!(sent.len(), 7);
    assert_eq!(kinds_notes(&requests(&m)[6]), [note]);
    assert_eq!(sys(&sent[6]), sys(&sent[0]));
    assert_eq!(db_cnt(&db, "talk.messages WHERE native ? 'kinds'").await, 1);
    assert_eq!(corrections(&db).await.len(), 1);
    // The note is for the model only: the person's history holds their four messages and none of it.
    let shown = hist(&core).await;
    let said: Vec<&str> = shown["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert_eq!(said.len(), 4);
    assert!(!shown.to_string().contains("[LINA kinds]"));
}

#[tokio::test]
async fn a_correction_of_a_first_request_has_nothing_before_it() {
    let said = "No, I only wanted it said simply.";
    let r = rs! {
        rcall!("call_kind", kind {"kind": "explain-simply", "corrects": true}),
        says("Of course."),
        says("Yes."),
    };
    let (db, m, core) = start_alpha("talk_kind_corrects_first", r);
    say_ok(&core, said).await;
    let rows = corrections(&db).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].detail,
        json!({"from": null, "to": "explain-simply", "request": null})
    );
    say_ok(&core, "Thanks.").await;
    assert_eq!(
        kinds_notes(&requests(&m)[2]),
        [format!(
            "{NOTE_HEAD}\n- The person said: \"{said}\". They meant explain-simply."
        )]
    );
}

#[tokio::test]
async fn another_agent_is_told_none_of_the_corrections_of_the_first() {
    let r = rs! {
        rcall!("call_kind", kind {"kind": "explain-simply", "corrects": true}),
        says("Of course."),
        says("Hello."),
        says("Hello."),
    };
    let (db, m, core) = start_agents("talk_kind_corrects_agents", &["alpha", "beta"], r);
    post(&core, "alpha", "No, I only wanted it said simply.").await;
    post(&core, "beta", "Good morning.").await;
    post(&core, "alpha", "Thanks.").await;
    assert_eq!(corrections(&db).await.len(), 1);
    let sent = requests(&m);
    assert_eq!(sent.len(), 4);
    assert!(kinds_notes(&sent[2]).is_empty());
    assert_eq!(kinds_notes(&sent[3]).len(), 1);
}

#[tokio::test]
async fn the_note_lists_the_newest_five_cut_to_a_line_and_newest_last() {
    let long = format!("Request three, {}", "a".repeat(200));
    let said = |n: usize| format!("Not that, I meant kind number {n}.");
    let mut r = Vec::new();
    for _ in 0..6 {
        r.push(rcall!("call_kind", kind {"kind": "explain-simply", "corrects": true}));
        r.push(says("Understood."));
    }
    r.push(says("Done."));
    let (db, m, core) = start_alpha("talk_kind_corrects_five", r);
    say_ok(&core, "Request one.").await;
    for n in 2..=6 {
        let words = if n == 4 { long.clone() } else { said(n) };
        say_ok(&core, &words).await;
    }
    say_ok(&core, "Anything else?").await;
    assert_eq!(corrections(&db).await.len(), 6);

    let sent = requests(&m);
    let last = kinds_notes(&sent[12]);
    let note = last.last().unwrap();
    let lines: Vec<&str> = note.lines().skip(3).collect();
    assert_eq!(lines.len(), 5);
    let said_of = |n: usize| format!("The person said: \"{}\"", said(n));
    assert!(lines[0].contains(&said_of(2)), "{lines:?}");
    assert!(lines[4].contains(&said_of(6)), "{lines:?}");
    let cut = lines
        .iter()
        .find(|l| l.starts_with("- \"Request three"))
        .unwrap();
    let request = &cut[3..cut.find("\" was sorted").unwrap()];
    assert_eq!(request.chars().count(), 160);
    assert!(request.ends_with("..."));
}

#[tokio::test]
async fn naming_a_decision_hands_back_its_sentence_from_the_table() {
    let r = rs! {
        rcall!("call_decision", kind {"kind": "apply-a-decision"}),
        rcall!("call_plain", kind {"kind": "explain-simply"}),
        says("Done."),
    };
    let (_db, m, core) = start_alpha("talk_kind_next", r);
    say_ok(&core, "Go ahead with the second option.").await;
    let body = &m.requests()[2].body;
    assert_eq!(
        result_of(body, "call_decision")["next"],
        "Say in one line what this decision approves, then act on it."
    );
    has! { vs(&result_of(body, "call_plain"), "next"); "answer under the base rules" };
}
