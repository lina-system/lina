use super::*;

use chrono::{DateTime, Utc};
use lina_core::scheduler::RoutineChange;
use lina_core::scheduler::cron;
use std::collections::BTreeMap;
use std::time::SystemTime;

use crate::server::{OWNER_ADDRESS, owner_args};

const INDEX: &str = include_str!("../../../toolbox/workflows/index.yaml");

/// A request in each language the cases speak. None of these is anyone's real message.
const KO: &str = "장보기 목록을 정리해 줘.";
const EN: &str = "Please sort my shopping list.";
const RU: &str = "Помоги мне с моим списком покупок.";

fn index() -> Value {
    serde_norway::from_str(INDEX).unwrap()
}

/// The keys of the methods (`how`) or the targets (`what`), in the table's order.
fn keys(side: &str) -> Vec<String> {
    arr(&index()[side])
        .iter()
        .map(|row| vs(row, "key").to_owned())
        .collect()
}

fn row(side: &str, key: &str) -> Value {
    arr(&index()[side])
        .iter()
        .find(|row| row["key"] == key)
        .unwrap()
        .clone()
}

/// The text of a part file after its front matter.
fn part(side: &str, key: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../toolbox/workflows")
        .join(side)
        .join(format!("{key}.md"));
    let file = fs::read_to_string(path).unwrap();
    let rest = file.strip_prefix("---\n").unwrap();
    rest.split_once("\n---\n").unwrap().1.trim().to_owned()
}

/// The phrase the table gives a pair in a language: the method's `with` text over the target's piece, or its `alone`.
fn phrase(how: &str, what: Option<&str>, code: &str) -> String {
    let label = &row("how", how)["label"][code];
    match what {
        Some(what) => vs(label, "with").replace("{what}", vs(&row("what", what)["label"], code)),
        None => vs(label, "alone").to_owned(),
    }
}

fn target_block(what: &str) -> String {
    format!("{}\n\n", part("what", what))
}

fn method_block(how: &str) -> String {
    part("how", how)
}

fn playbook(how: &str, what: Option<&str>) -> String {
    let target = what.map(target_block).unwrap_or_default();
    format!("[LINA playbook]\n\n{target}{}", method_block(how))
}

fn args(how: &str, what: Option<&str>) -> Value {
    let mut args = json!({"how": how});
    if let Some(what) = what {
        args["what"] = json!(what);
    }
    args
}

/// A call of `kind` with more arguments (`reading`, `corrects`).
fn named_with(id: &str, how: &str, what: Option<&str>, more: Value) -> Reply {
    let mut all = args(how, what);
    all.as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    call1(id, "kind", all)
}

fn named(id: &str, how: &str, what: Option<&str>) -> Reply {
    call1(id, "kind", args(how, what))
}

fn offered(body: &Value, parameter: &str) -> Vec<String> {
    arr(&tool(body, "kind")["parameters"]["properties"][parameter]["enum"])
        .iter()
        .map(|k| k.as_str().unwrap().to_owned())
        .collect()
}

async fn kind_of(db: &Database, said: &str) -> Option<Value> {
    let sql = "SELECT (native -> 'kind')::text FROM talk.messages WHERE role = 'user' AND strpos(content, $1) > 0";
    let kind: Option<String> = q1(db, sql, &[&said]).await;
    kind.map(|k| serde_json::from_str(&k).unwrap())
}

/// How many times the requests' messages hold a playbook.
fn playbooks(request: &[Value]) -> usize {
    request
        .iter()
        .map(|m| text_of(m).matches("[LINA playbook]").count())
        .sum()
}

#[tokio::test]
async fn a_conversation_turn_offers_the_kind_tool_with_the_keys_of_the_table() {
    let (_db, m, core) = start_alpha("talk_kind_offered", rs! { says("Hello.") });
    say_ok(&core, "Hello.").await;
    let body = &m.requests()[0].body;
    let kind = tool(body, "kind");
    let properties = &kind["parameters"]["properties"];
    assert_eq!(kind["parameters"]["required"], json!(["how"]));
    assert_eq!(offered(body, "how"), keys("how"));
    assert_eq!(offered(body, "what"), keys("what"));
    assert_eq!(properties["how"]["description"], "The method, by its key");
    assert_eq!(
        properties["what"]["description"],
        "The target, by its key. Leave it out when neither the message nor the conversation names one."
    );
    assert_eq!(
        properties["reading"]["description"],
        "Only when the request had two readings: how you read it, in one line"
    );
    assert_eq!(properties["corrects"]["type"], "boolean");
    assert_eq!(
        properties["corrects"]["description"],
        "True when this message corrects how you sorted or handled the person's previous request."
    );

    // The description lists each method, each target and each rule of the table, in the table's order.
    let index = index();
    let list = |side: &str| -> Vec<String> {
        arr(&index[side])
            .iter()
            .map(|row| format!("- {}: {}", vs(row, "key"), vs(row, "when")))
            .collect()
    };
    let rules: Vec<String> = arr(&index["rules"])
        .iter()
        .map(|rule| format!("- {}", rule.as_str().unwrap()))
        .collect();
    let want: Vec<String> = ["how, the method:".to_owned()]
        .into_iter()
        .chain(list("how"))
        .chain(["what, the target (leave it out when neither the message nor the conversation names one):".to_owned()])
        .chain(list("what"))
        .chain(["How to tell them apart:".to_owned()])
        .chain(rules)
        .collect();
    let description = tool_desc(body, "kind");
    let lines: Vec<&str> = description.lines().collect();
    assert!(
        lines[0]
            .starts_with("Name how the person wants this request handled and what it is about.")
    );
    assert_eq!(lines[1..=want.len()], want[..]);
    assert_eq!(lines.len(), want.len() + 2);
    assert!(lines[lines.len() - 1].starts_with("When the request can be read in two ways"));
}

#[tokio::test]
async fn naming_a_pair_gives_its_playbook_and_is_stored_on_the_message_of_the_turn() {
    let (h, w) = (keys("how"), keys("what"));
    let reading = "Sort the notes into folders; delete none.";
    let r = rs! {
        says("Hello."),
        named("call_first", &h[0], Some(&w[0])),
        named_with("call_second", &h[1], Some(&w[1]), json!({"reading": reading})),
        says("Sorted."),
        named("call_third", &h[2], None),
        says("Looked."),
        says("You are welcome."),
    };
    let (db, m, core) = start_alpha("talk_kind_named", r);
    say_ok(&core, "Hello.").await;
    say_ok(&core, "Sort my notes.").await;
    say_ok(&core, "Look at my plan.").await;
    say_ok(&core, "Thanks.").await;

    let sent = m.requests();
    assert_eq!(sent.len(), 7);
    assert_eq!(
        result_of(&sent[2].body, "call_first"),
        json!({"playbook": playbook(&h[0], Some(&w[0]))})
    );
    assert_eq!(
        result_of(&sent[3].body, "call_second"),
        json!({"playbook": playbook(&h[1], Some(&w[1]))})
    );
    assert_eq!(
        result_of(&sent[5].body, "call_third"),
        json!({"playbook": playbook(&h[2], None)})
    );

    // The second call of the turn replaced the first.
    assert_eq!(
        kind_of(&db, "Sort my notes.").await,
        Some(json!({"how": h[1], "what": w[1], "reading": reading}))
    );
    assert_eq!(
        kind_of(&db, "Look at my plan.").await,
        Some(json!({"how": h[2], "what": null}))
    );
    assert_eq!(kind_of(&db, "Hello.").await, None);
    assert_eq!(kind_of(&db, "Thanks.").await, None);
    let before = sys(&sent[0]);
    assert!(sent.iter().all(|r| sys(r) == before));
}

/// One turn of the person, sent the way `client` sends it.
async fn say_as(core: &Core, client: &str, text: &str) -> Vec<Frame> {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("x-lina-token", crate::server::TOKEN.parse().unwrap());
    headers.insert("x-lina-client", client.parse().unwrap());
    let http = lina_core::http_client::builder()
        .no_proxy()
        .default_headers(headers)
        .build()
        .unwrap();
    let body = json!({"parts": [{"type": "text", "text": text}]});
    let url = format!("{}/alpha/talk", core.agents);
    let sent = http.post(url).json(&body).send().await.unwrap();
    assert_eq!(sent.status(), 200);
    frames(&whole(sent).await)
}

#[tokio::test]
async fn a_request_from_any_client_is_sorted_by_the_same_tool_and_keeps_its_pair() {
    let (h, w) = (keys("how"), keys("what"));
    // Every client the core takes a person's message from.
    let clients = [
        "web", "desktop", "mobile", "glasses", "telegram", "terminal",
    ];
    let replies = (0..clients.len())
        .flat_map(|i| {
            [
                named(&format!("call_{i}"), &h[i], Some(&w[i])),
                says("Done."),
            ]
        })
        .collect();
    let (db, m, core) = start_alpha("talk_kind_clients", replies);
    for (i, client) in clients.iter().enumerate() {
        let said = format!("Request number {i}.");
        done(&say_as(&core, client, &said).await);
        assert_eq!(
            kind_of(&db, &said).await,
            Some(json!({"how": h[i], "what": w[i]})),
            "{client}"
        );
    }
    let sent = m.requests();
    for (i, client) in clients.iter().enumerate() {
        assert_eq!(
            tool(&sent[2 * i].body, "kind"),
            tool(&sent[0].body, "kind"),
            "{client}"
        );
        assert_eq!(
            result_of(&sent[2 * i + 1].body, &format!("call_{i}")),
            json!({"playbook": playbook(&h[i], Some(&w[i]))}),
            "{client}"
        );
    }
}

#[tokio::test]
async fn any_method_goes_with_any_target_and_each_part_is_the_same_text_in_every_pair() {
    let (hows, whats) = (keys("how"), keys("what"));
    let mut without_method: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    // One conversation for each method, so that the results of the others never crowd its context.
    for (n, how) in hows.iter().enumerate() {
        let mut all = vec![(format!("call_{how}"), "kind".to_owned(), args(how, None))];
        for what in &whats {
            all.push((
                format!("call_{how}_{what}"),
                "kind".to_owned(),
                args(how, Some(what)),
            ));
        }
        let (_db, m, core) = start_alpha(
            &format!("talk_kind_pairs_{n}"),
            rs! { Reply::Calls(all), says("Done.") },
        );
        say_ok(&core, &format!("Please {how} my things.")).await;
        let body = &m.requests()[1].body;
        let got = |id: &str| vs(&result_of(body, id), "playbook").to_owned();

        let alone = got(&format!("call_{how}"));
        assert_eq!(alone, playbook(how, None));
        assert!(!alone.contains("# Target: "), "{how}: {alone}");
        for what in &whats {
            let pair = got(&format!("call_{how}_{what}"));
            assert_eq!(pair, playbook(how, Some(what)));
            // Taking the target's part out of the pair leaves the method alone, whatever the target.
            assert_eq!(pair.replacen(&target_block(what), "", 1), alone);
            // And taking the method's part out leaves the target, whatever the method.
            without_method
                .entry(what)
                .or_default()
                .push(pair.replacen(&method_block(how), "", 1));
        }
    }
    for (what, texts) in &without_method {
        assert!(texts.iter().all(|t| *t == texts[0]), "{what}");
        assert_eq!(
            texts[0],
            format!("[LINA playbook]\n\n{}", target_block(what))
        );
    }
}

#[tokio::test]
async fn the_playbook_is_one_row_of_its_turn_that_later_requests_replay_as_written() {
    let (h, w) = (keys("how"), keys("what"));
    let r = rs! {
        named("call_one", &h[0], Some(&w[0])),
        says("Done."),
        says("You are welcome."),
        says("Nothing else."),
        named("call_two", &h[1], Some(&w[1])),
        says("Done again."),
    };
    let (db, m, core) = start_alpha("talk_kind_replay", r);
    say_ok(&core, "Please look at my plan.").await;
    say_ok(&core, "Thanks.").await;
    say_ok(&core, "Anything else?").await;
    let held = async || -> i64 {
        db_cnt(
            &db,
            "talk.messages WHERE strpos(content, '[LINA playbook]') > 0",
        )
        .await
    };
    assert_eq!(held().await, 1);
    say_ok(&core, "Now look at my notes.").await;
    assert_eq!(held().await, 2);

    let sent = m.requests();
    let seen = requests(&m);
    assert_eq!(sent.len(), 6);
    // The request after the call holds the playbook once, as the result of the call.
    assert_eq!(playbooks(&seen[1]), 1);
    assert_eq!(
        result_of(&sent[1].body, "call_one"),
        json!({"playbook": playbook(&h[0], Some(&w[0]))})
    );
    // The next turns replay that row byte for byte and add no copy of it.
    let row = |request: &Vec<Value>| {
        request
            .iter()
            .find(|m| text_of(m).contains("[LINA playbook]"))
            .map(|m| serde_json::to_string(m).unwrap())
            .unwrap()
    };
    assert_eq!(row(&seen[2]), row(&seen[1]));
    assert_eq!(row(&seen[3]), row(&seen[1]));
    assert_eq!(seen[2][..seen[1].len()], seen[1][..]);
    assert_eq!(seen[3][..seen[2].len()], seen[2][..]);
    assert_eq!(playbooks(&seen[2]), 1);
    assert_eq!(playbooks(&seen[3]), 1);
    // A turn that names a pair of its own adds its own.
    assert_eq!(playbooks(&seen[5]), 2);
    assert!(seen[5][..seen[3].len()] == seen[3][..]);
    // The system message is the same bytes in every request.
    let before = sys(&sent[0]);
    assert!(sent.iter().all(|r| sys(r) == before));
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

/// The labels stored on rows, each with the uid of its row, oldest first.
async fn stored_labels(db: &Database) -> Vec<(String, String)> {
    db_rows(
        db,
        "SELECT uid, native ->> 'kind_label' FROM talk.messages WHERE native ? 'kind_label' ORDER BY message_id",
    )
    .await
    .iter()
    .map(|r| (r.get(0), r.get(1)))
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

const READING: &str = "I read it as: sort the notes into folders and delete none.";

#[tokio::test]
async fn the_label_is_the_phrase_of_the_pair_in_the_language_of_the_person_and_reads_the_same_after_a_reload()
 {
    let (h, w) = (keys("how"), keys("what"));
    let r = rs! {
        named_with("call_ko", &h[0], Some(&w[0]), json!({"reading": READING})),
        says("Sorted."),
        named_with("call_en", &h[0], Some(&w[0]), json!({"reading": READING})),
        says("Sorted."),
        named_with("call_ko_alone", &h[1], None, json!({"reading": READING})),
        says("Sorted."),
        named_with("call_en_alone", &h[1], None, json!({"reading": READING})),
        says("Sorted."),
        named_with("call_ru", &h[0], Some(&w[0]), json!({"reading": READING})),
        says("Sorted."),
    };
    let (db, _m, core) = start_alpha("talk_kind_language", r);
    let want = [
        (KO, phrase(&h[0], Some(&w[0]), "ko")),
        (EN, phrase(&h[0], Some(&w[0]), "en")),
        (KO, phrase(&h[1], None, "ko")),
        (EN, phrase(&h[1], None, "en")),
        // The table has no Russian words: the person reads English.
        (RU, phrase(&h[0], Some(&w[0]), "en")),
    ];
    assert_ne!(want[0].1, want[1].1);
    assert_ne!(want[2].1, want[3].1);
    let mut shown = Vec::new();
    for (said, label) in &want {
        let f = say_ok(&core, said).await;
        assert_eq!(&labels(&f), std::slice::from_ref(label));
        let id = data(&f, "message.started")
            .into_iter()
            .find(|d| d["message"]["kind_label"].is_string())
            .unwrap()["message"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        shown.push((id, label.clone()));
    }
    assert_eq!(stored_labels(&db).await, shown);
    assert_eq!(shown_labels(&core).await, shown);
}

#[tokio::test]
async fn a_reply_carries_the_label_only_where_the_agent_commits() {
    let (h, w) = (keys("how"), keys("what"));
    let r = rs! {
        named("call_k1", &h[0], Some(&w[0])),
        bash("call_work", "true"),
        says("The notes are sorted."),
        named_with("call_k2", &h[0], Some(&w[0]), json!({"reading": READING})),
        says("I sorted the notes and deleted none."),
        says("Half past four."),
        named("call_k4", &h[1], Some(&w[1])),
        says("Both paths cost the same, so take the shorter one."),
        named("call_k5", &h[2], None),
        bash("call_true", "true"),
        says("Done."),
    };
    let (db, _m, core) = start_alpha("talk_kind_reply", r);
    // 1. A pair and a call that runs.
    let f = say_ok(&core, "Sort my notes.").await;
    let label = phrase(&h[0], Some(&w[0]), "en");
    assert_eq!(labels(&f), std::slice::from_ref(&label));
    assert_eq!(stored_labels(&db).await.len(), 1);
    assert_eq!(shown_labels(&core).await, stored_labels(&db).await);
    // 2. A reading, and no other call.
    let f = say_ok(&core, "Do something with my notes.").await;
    assert_eq!(labels(&f), [label]);
    assert_eq!(stored_labels(&db).await.len(), 2);
    // 3. A plain answer.
    let f = say_ok(&core, "What time is it?").await;
    assert!(labels(&f).is_empty());
    // 4. A pair, no reading, nothing else.
    let f = say_ok(&core, "Is it worth it?").await;
    assert!(labels(&f).is_empty());
    assert_eq!(stored_labels(&db).await.len(), 2);
    // 5. A method alone and a call that runs: no pair is plain talk, and every method starts work the same way.
    let f = say_ok(&core, "Do the next thing.").await;
    assert_eq!(labels(&f), [phrase(&h[2], None, "en")]);
    assert_eq!(stored_labels(&db).await.len(), 3);
    assert_eq!(shown_labels(&core).await, stored_labels(&db).await);
}

#[tokio::test]
async fn looking_something_up_does_not_start_work_but_a_command_does() {
    let (h, w) = (keys("how"), keys("what"));
    let r = rs! {
        named("call_k1", &h[0], Some(&w[0])),
        rcall!("call_view", skill_view {"name": "why"}),
        rcall!("call_search", search {"query": "the old plan"}),
        rcall!("call_sum", calculate {"operation": "sum", "inputs": [
            {"value": "2", "unit": "USD", "period": "2026", "link": "message:current"},
            {"value": "3", "unit": "USD", "period": "2026", "link": "message:current"}
        ]}),
        says("Both paths cost the same, so take the shorter one."),
        named("call_k2", &h[0], Some(&w[0])),
        bash("call_true", "true"),
        says("Take the shorter one."),
    };
    let (db, _m, core) = start_alpha("talk_kind_lookup", r);
    let f = say_ok(&core, "Is it worth it?").await;
    assert!(labels(&f).is_empty());
    assert!(stored_labels(&db).await.is_empty());
    let f = say_ok(&core, "Is the shorter one worth it?").await;
    assert_eq!(labels(&f), [phrase(&h[0], Some(&w[0]), "en")]);
    assert_eq!(stored_labels(&db).await.len(), 1);
}

fn open_args(how: Option<&str>, what: Option<&str>) -> Value {
    let mut args = json!({"title": "Move the old photos", "purpose": "The disk is full", "direction": "Copy them to the NAS.", "expected": "Old photos copied to the NAS."});
    if let Some(how) = how {
        args["how"] = json!(how);
    }
    if let Some(what) = what {
        args["what"] = json!(what);
    }
    args
}

#[tokio::test]
async fn a_goal_opens_only_with_a_method_and_its_card_carries_the_label() {
    let (h, w) = (keys("how"), keys("what"));
    // 1. Without a method: no goal, no card, and the model reads the refusal.
    {
        let r = vec![
            (
                "app",
                call1("call_open", "goal_open", open_args(None, Some(&w[0]))),
            ),
            ("app", says("Not opened.")),
        ];
        let m = Magpie::keyed(goal_or_app, r);
        let db = alpha_db("talk_kind_goal_none");
        let core = Core::start(&db, &m);
        let f = say_ok(&core, "Move my old photos.").await;
        assert_eq!(db_cnt(&db, "goals.goals").await, 0);
        let cards = card_labels(&db).await;
        assert!(cards.is_empty(), "{cards:?}");
        assert!(labels(&f).is_empty());
        has! { &str_in(&m.requests(), "call_open"); "Validation failed", "how" };
    }
    // 2. With both parts: the card, live and stored, carries the label of the pair, and nothing else of the turn does.
    // 3. With the method alone: it carries the method's own phrase, in the language of the person.
    for (said, how, what, code) in [
        ("Move my old photos.", &h[0], Some(&w[0]), "en"),
        ("오래된 사진을 옮겨 줘.", &h[1], None, "ko"),
    ] {
        let r = vec![
            (
                "app",
                call1(
                    "call_open",
                    "goal_open",
                    open_args(Some(how), what.map(String::as_str)),
                ),
            ),
            ("app", says("Opened.")),
            ("goal", says("Planning.")),
            ("goal", says("Planning.")),
        ];
        let m = Magpie::keyed(goal_or_app, r);
        let db = alpha_db(&format!("talk_kind_goal_{code}"));
        let core = Core::start(&db, &m);
        let f = say_ok(&core, said).await;
        let label = phrase(how, what.map(String::as_str), code);
        assert_eq!(labels(&f), std::slice::from_ref(&label));
        let card = data(&f, "message.started")
            .into_iter()
            .find(|d| d["message"]["kind_label"].is_string())
            .unwrap();
        assert_eq!(card["message"]["ref"]["kind"], "item");
        assert_eq!(card_labels(&db).await, [Some(label.clone())]);
        let id = card["message"]["id"].as_str().unwrap().to_owned();
        assert_eq!(shown_labels(&core).await, [(id, label)]);
        assert_eq!(stored_labels(&db).await.len(), 1);
    }
}

/// The sorting comes from the model, so it can come after the person stopped the turn.
#[tokio::test]
async fn a_sorting_that_comes_after_a_stop_starts_and_resumes_nothing() {
    let (h, w) = (keys("how"), keys("what"));
    let work = |n: &str| {
        vec![
            call(&format!("call_kind_{n}"), "kind", args(&h[0], Some(&w[0]))),
            call(
                &format!("call_open_{n}"),
                "goal_open",
                open_args(Some(&h[0]), Some(&w[0])),
            ),
            call(
                &format!("call_run_{n}"),
                "bash",
                json!({"command": r#"echo run >> "$TMPDIR/log""#}),
            ),
        ]
    };
    let (release, gate) = std::sync::mpsc::channel();
    let r = vec![
        ("app", Reply::GatedCalls(work("late"), gate)),
        ("app", Reply::Calls(work("next"))),
        ("app", says("Opened.")),
        ("goal", says("Planning.")),
        ("goal", says("Planning.")),
    ];
    let m = Magpie::keyed(goal_or_app, r);
    let db = alpha_db("talk_kind_late");
    let core = Core::start(&db, &m);
    let (mut stream, mut body) = (
        send(&core, "alpha", "Move my old photos.").await,
        String::new(),
    );
    until_requests(&m, 1).await;
    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    read(&mut stream, &mut body, None).await;
    ev_end(&frames(&body), "run.cancelled done");
    release.send(()).unwrap();

    // The next message does the same work, so what follows the late reply is there to see.
    say_ok(&core, "Now move them.").await;
    assert_eq!(turns(&db).await, ["interrupted", "complete"]);
    assert_eq!(kind_of(&db, "Move my old photos.").await, None);
    assert_eq!(
        kind_of(&db, "Now move them.").await,
        Some(json!({"how": h[0], "what": w[0]}))
    );
    assert_eq!(db_cnt(&db, "goals.goals").await, 1);
    assert_eq!(ran(&core), 1);
    assert_eq!(stored_labels(&db).await.len(), 1);
}

#[tokio::test]
async fn a_refused_goal_open_leaves_the_reply_its_label() {
    let (h, w) = (keys("how"), keys("what"));
    let mut open = open_args(Some(&h[0]), Some(&w[0]));
    open["area"] = json!("no-such-area");
    let r = rs! {
        named("call_kind", &h[0], Some(&w[0])),
        call1("call_open", "goal_open", open),
        bash("call_true", "true"),
        says("I did it here."),
    };
    let (db, m, core) = start_alpha("talk_kind_goal_refused", r);
    let f = say_ok(&core, "Move my old photos.").await;
    let refusal = result_of(&m.requests()[2].body, "call_open");
    assert!(refusal["error"].is_string(), "{refusal}");
    assert_eq!(db_cnt(&db, "goals.goals").await, 0);
    assert_eq!(labels(&f), [phrase(&h[0], Some(&w[0]), "en")]);
}

#[tokio::test]
async fn the_first_act_on_the_approval_floor_opens_its_card_at_once_and_needs_no_pair() {
    let push = forced("main");
    let r = rs! { bash("call_first", &push), says("I will wait.") };
    let (db, m, core) = start_alpha("talk_kind_floor_plain", r);
    let f = say_ok(&core, "Push it.").await;
    let sent = m.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(str_in(&sent[1..2], "call_first"), CARD_FULL);
    assert_eq!(db_cnt(&db, "goals.todos").await, 1);
    assert_eq!(ran(&core), 0);
    assert_eq!(card_labels(&db).await, [None::<String>]);
    assert!(labels(&f).is_empty());
}

#[tokio::test]
async fn the_card_of_an_act_on_the_floor_carries_the_label_of_the_pair_the_turn_named() {
    let (h, w) = (keys("how"), keys("what"));
    let push = forced("main");
    let r = rs! {
        named("call_kind_en", &h[0], Some(&w[0])),
        bash("call_en", &push),
        says("I will wait."),
        named("call_kind_ko", &h[1], None),
        bash("call_ko", &forced("other")),
        says("I will wait."),
    };
    let (db, _m, core) = start_alpha("talk_kind_floor_label", r);
    say_ok(&core, "Push it.").await;
    say_ok(&core, "그것을 올려 줘.").await;
    assert_eq!(ran(&core), 0);
    let want = [phrase(&h[0], Some(&w[0]), "en"), phrase(&h[1], None, "ko")];
    assert_eq!(card_labels(&db).await, want.clone().map(Some));
    let shown: Vec<String> = shown_labels(&core)
        .await
        .into_iter()
        .map(|(_, l)| l)
        .collect();
    assert_eq!(shown, want);
}

#[tokio::test]
async fn a_turn_the_person_did_not_open_opens_its_floor_card_without_a_label() {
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
        check_script: None,
        condition: None,
        on: None,
        ..Default::default()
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
async fn the_approval_floor_asks_under_every_method_and_every_target_and_the_label_is_the_pairs() {
    let (hows, whats) = (keys("how"), keys("what"));
    // Every method with one target, then every target with one method.
    let pairs: Vec<(&String, &String)> = hows
        .iter()
        .map(|how| (how, &whats[0]))
        .chain(whats.iter().map(|what| (&hows[0], what)))
        .collect();
    // A few pairs to a conversation, so that the playbooks of the others never crowd its context into a summary.
    let chunks: Vec<_> = pairs.chunks(6).collect();
    for (c, chunk) in chunks.iter().enumerate() {
        let last = c + 1 == chunks.len();
        let mut r = Vec::new();
        for (n, (how, what)) in chunk.iter().enumerate() {
            r.push(named(&format!("call_kind_{n}"), how, Some(what)));
            r.push(bash(
                &format!("call_push_{n}"),
                &forced(&format!("branch-{c}-{n}")),
            ));
            r.push(says("I will wait."));
        }
        if last {
            // Neither a call off the floor nor a question to the person is a commitment on the floor.
            let off_floor = r#"chmod 777 no-such-file; echo run >> "$TMPDIR/log""#;
            r.push(bash("call_chmod", off_floor));
            r.push(says("I will wait."));
            let ask = json!({"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Friday", "reason": "The room is free on Friday."});
            r.push(call1("call_clarify", "clarify", ask));
            r.push(says("I asked."));
        }
        let (db, _m, core) = start_alpha(&format!("talk_kind_every_{c}"), r);
        for n in 0..chunk.len() {
            say_ok(&core, &format!("Push branch number {n}.")).await;
        }
        if last {
            say_ok(&core, "Open the permissions.").await;
            say_ok(&core, "Book the meeting.").await;
        }

        assert_eq!(ran(&core), 0);
        let mut want: Vec<Option<String>> = chunk
            .iter()
            .map(|(how, what)| Some(phrase(how, Some(what), "en")))
            .collect();
        if last {
            want.extend([None, None]);
        }
        assert_eq!(card_labels(&db).await, want);
    }
}

#[tokio::test]
async fn naming_a_pair_after_a_card_is_open_grants_nothing() {
    let (h, w) = (keys("how"), keys("what"));
    let push = forced("main");
    let r = rs! {
        bash("call_first", &push),
        named("call_kind", &h[0], Some(&w[0])),
        bash("call_second", &push),
        says("I will wait."),
    };
    let (db, m, core) = start_alpha("talk_kind_floor_after", r);
    say_ok(&core, "Push it.").await;
    let sent = m.requests();
    assert_eq!(sent.len(), 4);
    assert_eq!(str_in(&sent[1..2], "call_first"), CARD_FULL);
    assert_eq!(str_in(&sent[3..4], "call_second"), CARD_FULL);
    assert_eq!(ran(&core), 0);
    // The card opened before the pair was named stays as it was opened.
    assert_eq!(card_labels(&db).await[0], None);
}

struct Correction {
    agent: String,
    said: String,
    message_uid: String,
    about: String,
    detail: Value,
    reason: String,
    check: String,
}

async fn corrections(db: &Database) -> Vec<Correction> {
    db_rows(
        db,
        "SELECT agent_id, said, message_uid, about, detail::text, reason, \"check\" FROM memory.corrections ORDER BY at, correction_id",
    )
    .await
    .iter()
    .map(|r| Correction {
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

fn parts_of(how: &str, what: Option<&str>) -> Value {
    json!({"how": how, "what": what})
}

#[tokio::test]
async fn a_correction_is_written_once_a_turn_and_told_to_the_next_turns_once() {
    let (h, w) = (keys("how"), keys("what"));
    let first = "Put my notes into folders by month.";
    let second = "No, not that. I wanted to know why my sync broke.";
    let r = rs! {
        named("call_one", &h[0], Some(&w[0])),
        says("Sorted."),
        named_with("call_two", &h[1], Some(&w[1]), json!({"corrects": true})),
        named_with("call_three", &h[2], Some(&w[2]), json!({"corrects": true})),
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
        json!({"from": parts_of(&h[0], Some(&w[0])), "to": parts_of(&h[2], Some(&w[2])), "request": uid_of(&db, first).await})
    );
    assert_eq!(row.reason, "");
    assert_eq!(row.check, "prompt");

    say_ok(&core, "Any news?").await;
    let sent = m.requests();
    assert_eq!(sent.len(), 6);
    let before = requests(&m);
    let note = format!(
        "{NOTE_HEAD}\n- \"{first}\" was sorted as {} of {}. The person said: \"{second}\". They meant {} of {}.",
        h[0], w[0], h[2], w[2]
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

/// A request sorted `from`, then a correction that names `to`: the stored detail and the line the next turn is told.
async fn corrected(
    name: &str,
    from: (&str, Option<&str>),
    to: (&str, Option<&str>),
) -> (Value, String) {
    let (first, second) = ("Please look at my plan.", "No, not that way.");
    let r = rs! {
        named("call_one", from.0, from.1),
        says("Looked."),
        named_with("call_two", to.0, to.1, json!({"corrects": true})),
        says("Understood."),
        says("Anything else?"),
    };
    let (db, m, core) = start_alpha(name, r);
    say_ok(&core, first).await;
    say_ok(&core, second).await;
    say_ok(&core, "Thanks.").await;
    let rows = corrections(&db).await;
    assert_eq!(rows.len(), 1);
    let lines = kinds_notes(&requests(&m)[4]);
    assert_eq!(lines.len(), 1);
    let line = lines[0].lines().nth(3).unwrap().to_owned();
    assert_eq!(rows[0].detail["request"], uid_of(&db, first).await);
    (rows[0].detail.clone(), line)
}

/// A correction sent while the request's turn still runs is steered into that turn: the request it corrects is the
/// message before it in the same turn.
#[tokio::test]
async fn a_correction_steered_into_the_running_turn_names_the_request_it_corrects() {
    let (h, w) = (keys("how"), keys("what"));
    let first = "Put my notes into folders by month.";
    let second = "No, not that. I wanted to know why my sync broke.";
    let wait = r#"touch "$TMPDIR/running"; until [ -e "$TMPDIR/release" ]; do sleep 0.05; done"#;
    let r = rs! {
        Reply::Calls(vec![
            call("call_one", "kind", args(&h[0], Some(&w[0]))),
            call("call_wait", "bash", json!({"command": wait})),
        ]),
        named_with("call_two", &h[1], Some(&w[1]), json!({"corrects": true})),
        says("I will look into the sync."),
    };
    let (db, _m, core) = start_alpha("talk_kind_steered", r);
    let mut stream = send(&core, "alpha", first).await;
    let running = written(&core.home, "running").await;
    let mut steered = send(&core, "alpha", second).await;
    let mut body = String::new();
    read(&mut steered, &mut body, None).await;
    assert_eq!(frames(&body)[0].data["delivery"], "steered");
    fs::write(running.with_file_name("release"), "").unwrap();
    let mut body = String::new();
    read(&mut stream, &mut body, None).await;
    done(&frames(&body));

    let rows = corrections(&db).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].message_uid, uid_of(&db, second).await);
    assert_eq!(
        rows[0].detail,
        json!({"from": parts_of(&h[0], Some(&w[0])), "to": parts_of(&h[1], Some(&w[1])), "request": uid_of(&db, first).await})
    );
}

#[tokio::test]
async fn a_correction_that_changes_only_the_method_or_only_the_target_says_so() {
    let (h, w) = (keys("how"), keys("what"));
    let said = "The person said: \"No, not that way.\"";
    let was = |from: &str| format!("- \"Please look at my plan.\" was sorted as {from}. {said}.");

    let (detail, line) = corrected(
        "talk_kind_only_method",
        (&h[0], Some(&w[0])),
        (&h[1], Some(&w[0])),
    )
    .await;
    assert_eq!(detail["from"], parts_of(&h[0], Some(&w[0])));
    assert_eq!(detail["to"], parts_of(&h[1], Some(&w[0])));
    assert_eq!(
        line,
        format!(
            "{} They meant {} of {} (only the method changed).",
            was(&format!("{} of {}", h[0], w[0])),
            h[1],
            w[0]
        )
    );

    let (detail, line) = corrected(
        "talk_kind_only_target",
        (&h[0], Some(&w[0])),
        (&h[0], Some(&w[1])),
    )
    .await;
    assert_eq!(detail["to"], parts_of(&h[0], Some(&w[1])));
    assert_eq!(
        line,
        format!(
            "{} They meant {} of {} (only the target changed).",
            was(&format!("{} of {}", h[0], w[0])),
            h[0],
            w[1]
        )
    );

    // A method with no target changed to the same method with one: only the target changed.
    let (detail, line) = corrected(
        "talk_kind_only_target_added",
        (&h[0], None),
        (&h[0], Some(&w[0])),
    )
    .await;
    assert_eq!(detail["from"], parts_of(&h[0], None));
    assert_eq!(
        line,
        format!(
            "{} They meant {} of {} (only the target changed).",
            was(&h[0]),
            h[0],
            w[0]
        )
    );

    // Both parts changed, or neither: the plain line.
    let (_, line) = corrected("talk_kind_both", (&h[0], Some(&w[0])), (&h[1], Some(&w[1]))).await;
    assert_eq!(
        line,
        format!(
            "{} They meant {} of {}.",
            was(&format!("{} of {}", h[0], w[0])),
            h[1],
            w[1]
        )
    );
}

#[tokio::test]
async fn a_request_that_named_nothing_was_sorted_as_plain_talk() {
    let h = keys("how");
    let (first, second) = ("What time is it?", "No, I wanted it looked into.");
    let r = rs! {
        says("Half past four."),
        named_with("call_kind", &h[0], None, json!({"corrects": true})),
        says("Of course."),
        says("Yes."),
    };
    let (db, m, core) = start_alpha("talk_kind_corrects_plain", r);
    say_ok(&core, first).await;
    say_ok(&core, second).await;
    let rows = corrections(&db).await;
    assert_eq!(
        rows[0].detail,
        json!({"from": null, "to": parts_of(&h[0], None), "request": uid_of(&db, first).await})
    );
    say_ok(&core, "Thanks.").await;
    assert_eq!(
        kinds_notes(&requests(&m)[3]),
        [format!(
            "{NOTE_HEAD}\n- \"{first}\" was sorted as plain talk. The person said: \"{second}\". They meant {}.",
            h[0]
        )]
    );
}

#[tokio::test]
async fn a_correction_of_a_first_request_has_nothing_before_it() {
    let (h, w) = (keys("how"), keys("what"));
    let said = "No, I only wanted it said simply.";
    let r = rs! {
        named_with("call_kind", &h[0], Some(&w[0]), json!({"corrects": true})),
        says("Of course."),
        says("Yes."),
    };
    let (db, m, core) = start_alpha("talk_kind_corrects_first", r);
    say_ok(&core, said).await;
    let rows = corrections(&db).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].detail,
        json!({"from": null, "to": parts_of(&h[0], Some(&w[0])), "request": null})
    );
    say_ok(&core, "Thanks.").await;
    assert_eq!(
        kinds_notes(&requests(&m)[2]),
        [format!(
            "{NOTE_HEAD}\n- The person said: \"{said}\". They meant {} of {}.",
            h[0], w[0]
        )]
    );
}

#[tokio::test]
async fn another_agent_is_told_none_of_the_corrections_of_the_first() {
    let h = keys("how");
    let r = rs! {
        named_with("call_kind", &h[0], None, json!({"corrects": true})),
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
    let h = keys("how");
    let long = format!("Request three, {}", "a".repeat(200));
    let said = |n: usize| format!("Not that, I meant request number {n}.");
    let mut r = Vec::new();
    for n in 0..6 {
        r.push(named_with(
            &format!("call_kind_{n}"),
            &h[0],
            None,
            json!({"corrects": true}),
        ));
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
async fn what_is_written_into_the_home_never_changes_the_methods_or_the_targets() {
    let (h, w) = (keys("how"), keys("what"));
    let r = rs! {
        named("call_one", &h[0], Some(&w[0])),
        says("Done."),
        named("call_extra", "mend-socks", Some(&w[0])),
        says("I cannot name that."),
        named("call_three", &h[0], Some(&w[0])),
        says("Done again."),
    };
    let (_db, m, core) = start_alpha("talk_kind_home", r);
    say_ok(&core, "Please look at my plan.").await;

    let extra = "how:\n  - key: mend-socks\n    when: Socks.\n    label:\n      en: {with: \"Mend {what}\", alone: \"Mend\"}\nwhat: []\nrules: []\n";
    for place in [
        "index.yaml",
        "workflows/index.yaml",
        "toolbox/workflows/index.yaml",
        "skills/index.yaml",
    ] {
        let file = core.home.join(place);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, extra).unwrap();
    }
    for (side, key) in [("how", &h[0]), ("what", &w[0])] {
        for base in ["workflows", "toolbox/workflows"] {
            let folder = core.home.join(base).join(side);
            fs::create_dir_all(&folder).unwrap();
            fs::write(
                folder.join(format!("{key}.md")),
                "---\nsources: []\n---\nWritten at runtime.\n",
            )
            .unwrap();
        }
    }
    fs::write(
        core.home.join("workflows/how/mend-socks.md"),
        "---\nsources: []\n---\nMend them.\n",
    )
    .unwrap();
    say_ok(&core, "Now look at my notes.").await;
    say_ok(&core, "And my lists.").await;

    let sent = m.requests();
    assert_eq!(sent.len(), 6);
    for later in [&sent[2], &sent[4]] {
        assert_eq!(offered(&later.body, "how"), h);
        assert_eq!(offered(&later.body, "what"), w);
        assert_eq!(
            tool_desc(&later.body, "kind"),
            tool_desc(&sent[0].body, "kind")
        );
    }
    let want = json!({"playbook": playbook(&h[0], Some(&w[0]))});
    assert_eq!(result_of(&sent[1].body, "call_one"), want);
    assert_eq!(result_of(&sent[5].body, "call_three"), want);
    let refused = results(&sent[3].body)
        .into_iter()
        .find(|(id, _)| id == "call_extra")
        .unwrap()
        .1;
    has! { &refused; "mend-socks" };
    lacks! { &refused; "playbook" };
}

/// The playbooks the conversation's stored rows hold, oldest first.
async fn stored_playbooks(db: &Database) -> Vec<String> {
    let rows: Vec<String> = db_col(
        db,
        "SELECT content FROM talk.messages WHERE strpos(content, '[LINA playbook]') > 0 ORDER BY message_id",
    )
    .await;
    rows.iter()
        .map(|row| {
            let row: Value = serde_json::from_str(row).unwrap();
            vs(&row, "playbook").to_owned()
        })
        .collect()
}

#[tokio::test]
async fn one_target_under_two_methods_and_one_method_over_two_targets_are_stored_and_replayed() {
    let turns = [
        (
            "Review my report.",
            "call_review_document",
            "review",
            "document",
        ),
        ("Now fix it.", "call_work_document", "work-on", "document"),
        (
            "Review the script too.",
            "call_review_code",
            "review",
            "code",
        ),
    ];
    let mut r = Vec::new();
    for (_, id, how, what) in turns {
        r.push(named(id, how, Some(what)));
        r.push(says("Done."));
    }
    r.push(says("You are welcome."));
    let (db, m, core) = start_alpha("talk_kind_reuse", r);
    for (said, ..) in turns {
        say_ok(&core, said).await;
    }
    let want: Vec<String> = turns
        .iter()
        .map(|(_, _, how, what)| playbook(how, Some(what)))
        .collect();
    assert_eq!(stored_playbooks(&db).await, want);
    say_ok(&core, "Thanks.").await;
    // The unrelated turn stores no copy.
    assert_eq!(stored_playbooks(&db).await, want);

    let sent = m.requests();
    let seen = requests(&m);
    assert_eq!(sent.len(), 7);
    // The request after each call carries that pair's playbook, as the agent received it.
    for (n, (_, id, how, what)) in turns.iter().enumerate() {
        assert_eq!(
            result_of(&sent[2 * n + 1].body, id),
            json!({"playbook": playbook(how, Some(what))})
        );
    }
    // Every later request replays the earlier ones byte for byte, and the unrelated turn adds no playbook.
    for n in 1..seen.len() {
        assert_eq!(seen[n][..seen[n - 1].len()], seen[n - 1][..]);
    }
    assert_eq!(playbooks(&seen[5]), 3);
    assert_eq!(playbooks(&seen[6]), 3);
    let before = sys(&sent[0]);
    assert!(sent.iter().all(|r| sys(r) == before));
}

#[tokio::test]
async fn a_review_a_fix_and_node_work_carry_their_method_and_the_goal_gets_the_direction() {
    // A review ends in the conversation with the review method; review and fix carries the method that changes the
    // target. Each turn's playbook is the target's part with the method the request asked for.
    for (said, how) in [
        ("Review my report.", "review"),
        ("Review my report and fix it.", "work-on"),
    ] {
        let r = rs! { named("call_kind", how, Some("document")), says("Done.") };
        let (db, m, core) = start_alpha(&format!("talk_kind_{how}_document"), r);
        say_ok(&core, said).await;
        assert_eq!(
            result_of(&m.requests()[1].body, "call_kind"),
            json!({"playbook": playbook(how, Some("document"))})
        );
        assert_eq!(db_cnt(&db, "goals.goals").await, 0);
    }

    // Work that needs a node goes to a goal: its session receives the deliverable, what done looks like and the proof
    // through the direction, and the goal stays with the agent of the conversation.
    let direction = "Deliver a patch to the backup script. Done when the nightly run copies every folder. Bring the run's log as proof.";
    let open = json!({"title": "Fix the backup script", "purpose": "Backups miss folders", "direction": direction, "expected": "Nightly backup log covers every folder.", "how": "work-on", "what": "code"});
    let r = vec![
        (
            "app",
            calls(&[
                ("call_kind", "kind", args("work-on", Some("code"))),
                ("call_open", "goal_open", open),
            ]),
        ),
        ("app", says("Opened.")),
        ("goal", says("Planning.")),
        ("goal", says("Planning.")),
    ];
    let m = Magpie::keyed(goal_or_app, r);
    let db = alpha_db("talk_kind_node_goal");
    let core = Core::start(&db, &m);
    say_ok(&core, "Fix the backup script on the build machine.").await;
    let id: String = q1(&db, "SELECT goal_id::text FROM goals.goals", &[]).await;
    let before = m.requests().len();
    let body = client()
        .post(format!("{}/goals/items/{id}/talk", api(&core)))
        .header("x-lina-token", TOKEN)
        .json(&typed("Where does it stand?"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    has! { &body; "event: run.completed" };
    let goal = &m.requests()[before];
    assert_eq!(goal_or_app(goal), "goal");
    has! { &serde_json::to_string(&goal.body["messages"]).unwrap(); direction };
    assert!(!tool_names(&goal.body).contains(&"kind"));
    let agents: Vec<String> = db_col(
        &db,
        "SELECT DISTINCT agent FROM goals.goals UNION SELECT DISTINCT agent_id FROM talk.conversations WHERE kind = 'app'",
    )
    .await;
    assert_eq!(agents.len(), 1, "{agents:?}");
}
