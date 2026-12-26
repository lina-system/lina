use std::collections::{BTreeMap, BTreeSet, VecDeque};

use lina_core::application::affection;
use lina_core::application::context::system_clock;
use lina_core::application::inner_deriver::AppraisalConfig;
use lina_core::application::inner_events;
use lina_core::memory::bonds::{
    BondEventInput, CoverWay, DisplayReveal, DisplayRule, DisplayRuleSource, EventKind,
};
use lina_core::memory::inner::{self, InnerSource, NewInnerNote};
use lina_core::memory::reads::{self, InnerNote};
use lina_core::{goals, skills, views};
use uuid::Uuid;

use super::*;
use crate::awaiting::{FEELING_LIVE, judged};

#[allow(
    dead_code,
    reason = "the scan uses the forge and its view, not the large-file store"
)]
#[path = "../contract/desk.rs"]
mod desk;

/// One word of each private thing [`feel`] stores: what the mood is about, the note's three texts, how the agent shows a
/// feeling, how much of this one shows, and the note's two facts.
pub(crate) const PRIVATE: [&str; 9] = [
    "sentinelmood",
    "sentinelfelt",
    "sentinelunsaid",
    "sentinelheld",
    "Usually reveals",
    "display_reveal",
    "current feeling shows",
    "just shared heavy news",
    "goes against what feels welcome",
];

async fn note(db: &Database, key: &str, felt: &str, held: &str) -> Uuid {
    let note = NewInnerNote {
        person_id: inner::OWNER_PERSON_ID.to_owned(),
        source: InnerSource::Timer(key.to_owned()),
        felt: felt.to_owned(),
        plain_unsaid: "I sentinelunsaid it".to_owned(),
        held: held.to_owned(),
        written_at: None,
    };
    store(db)
        .await
        .scoped(&AgentId::new("alpha"), async |tx| {
            Ok(inner::record(tx, &note).await.unwrap())
        })
        .await
        .unwrap()
}

/// World on with a judge set, and alpha holding a mood and the inner note this returns.
pub(crate) async fn feel(db: &Database) -> Uuid {
    db_batch(db, FEELING_LIVE).await;
    let now = system_clock()();
    let mut event =
        BondEventInput::deriver_reading(EventKind::RoughWords, "reads-ep", now.date_naive(), now);
    event.about_phrase = Some("a sentinelmood remark".to_owned());
    event.expected_phrase = Some("calm feedback".to_owned());
    let rule = DisplayRule {
        pace: None,
        reveal: DisplayReveal::Low,
        covers: vec![CoverWay::TurnBackToWork],
        slip_sentence: None,
        source: DisplayRuleSource::Persona,
    };
    store(db)
        .await
        .scoped(&AgentId::new("alpha"), async |tx| {
            affection::set_display_rule(tx, &rule).await.unwrap();
            affection::apply(tx, &event).await.unwrap();
            Ok(())
        })
        .await
        .unwrap();
    let first = note(
        db,
        "reads-first",
        "quietly sentinelfelt",
        "a sentinelheld evening",
    )
    .await;
    store(db)
        .await
        .scoped(&AgentId::new("alpha"), async |tx| {
            inner::set_facts(tx, first, true, true).await
        })
        .await
        .unwrap();
    first
}

#[tokio::test]
async fn talk_turn_records_receipts_survives_restart_keeps_rule_words_and_hides_inner_from_api() {
    let db = alpha_db("talk_reads");
    let h = home("talk_reads");
    let skill_dir = h.join("skills/notes/meeting-notes");
    write_skill(
        &skill_dir,
        "name: meeting-notes\ndescription: Writes meeting notes.",
        "# Meeting notes\n\nKeep actions clear.\n",
    );
    let expected_skill_version = skills::version(&skill_dir);

    let seed_msg = "Use tables.";
    let own = owner(&db).await;
    let seed_msg_id: i64 = own
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ('alpha:seed', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', $1, 'x', now())
             RETURNING message_id",
            &[&seed_msg],
        )
        .await
        .unwrap()
        .get(0);
    let rule_id = Uuid::new_v4();
    let app_store = store(&db).await;
    let alpha_id = AgentId::new("alpha");
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed', 'conduct', 'all', '*', NULL, 'Use tables.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    own.execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
         VALUES ('person:owner', '*', 'person', 'owner', '', 'owner')",
        &[],
    )
    .await
    .unwrap();
    let briefing_line: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             VALUES ('*', 'person:owner', '2026-11-20', 'agent', 'Rowan reviews on Mondays.')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'alpha')",
        &[&briefing_line, &seed_msg_id],
    )
    .await
    .unwrap();

    let search_line: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             VALUES ('*', 'person:owner', '2026-11-21', 'agent', 'The marmot colony lives on the east slope.')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'alpha')",
        &[&search_line, &seed_msg_id],
    )
    .await
    .unwrap();

    // Seed a prior turn and source/span so `open("span:<id>")` has a readable span.
    let prior_conv = Uuid::new_v4();
    let prior_turn = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'goal', 'Seed')",
        &[&prior_conv],
    )
    .await
    .unwrap();
    own.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'medium')",
        &[&prior_turn, &prior_conv],
    )
    .await
    .unwrap();
    let body = "Marmot survey: eleven marmots.";
    let source_id: i64 = own
        .query_one(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             VALUES ('alpha', $1, $2, 'file', 'survey.txt', encode(sha256(convert_to($3, 'UTF8')), 'hex'), octet_length($3), $3)
             RETURNING source_id",
            &[&prior_turn, &seed_msg_id, &body],
        )
        .await
        .unwrap()
        .get(0);
    let span_id: i64 = app_store
        .scoped(&alpha_id, async |tx| {
            Ok(tx
                .query_one("SELECT memory.add_span($1, 0, 13)", &[&source_id])
                .await?
                .get(0))
        })
        .await
        .unwrap();

    let replies = rs! {
        rcalls! {
            "c_search" => search {"query": "marmot"};
            "c_open_line" => open {"ref": format!("line:{search_line}")};
            "c_open_span" => open {"ref": format!("span:{span_id}")};
            "c_skill" => skill_view {"name": "meeting-notes"};
        },
        says("Checked everything.")
    };
    let m = Magpie::start(replies);
    let core = core_at(&db, &m, &h);
    done(&say(&core, "Check marmot notes.").await);

    let turn_id: Uuid = own
        .query_one(
            "SELECT t.turn_id FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
             WHERE c.kind = 'app' ORDER BY t.seq DESC LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .get(0);

    // Record an inner note on this talk turn, then restart core and verify persistence and API isolation.
    let sentinel = "inner-sentinel-never-in-api";
    app_store
        .scoped(&alpha_id, async |tx| {
            reads::record_inner(
                tx,
                turn_id,
                &[InnerNote {
                    id: "inner-1".to_owned(),
                    words: sentinel.to_owned(),
                    source_message: Some(seed_msg_id),
                }],
            )
            .await
        })
        .await
        .unwrap();

    // Update the standing rule to version 2; the earlier turn must keep version 1's words.
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed', 'conduct', 'all', '*', NULL, 'Use lists.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    drop(core);
    let m2 = Magpie::start(Vec::new());
    let core2 = core_at(&db, &m2, &h);

    let rows = own
        .query(
            "SELECT via, line_id, span_id, skill, skill_version, rule_version, words, inner_id
             FROM memory.reads WHERE turn_id = $1 ORDER BY via, line_id NULLS LAST, span_id NULLS LAST",
            &[&turn_id],
        )
        .await
        .unwrap();
    assert!(
        rows.iter().any(|r| r.get::<_, &str>(0) == "briefing"
            && r.get::<_, Option<i64>>(1) == Some(briefing_line))
    );
    assert!(rows.iter().any(
        |r| r.get::<_, &str>(0) == "search" && r.get::<_, Option<i64>>(1) == Some(search_line)
    ));
    assert!(
        rows.iter()
            .any(|r| r.get::<_, &str>(0) == "open"
                && r.get::<_, Option<i64>>(1) == Some(search_line))
    );
    assert!(
        rows.iter()
            .any(|r| r.get::<_, &str>(0) == "open" && r.get::<_, Option<i64>>(2) == Some(span_id))
    );
    assert!(rows.iter().any(|r| {
        r.get::<_, &str>(0) == "skill"
            && r.get::<_, Option<&str>>(3) == Some("meeting-notes")
            && r.get::<_, Option<&str>>(4) == Some(expected_skill_version.as_str())
    }));
    assert!(rows.iter().any(|r| {
        r.get::<_, &str>(0) == "rule"
            && r.get::<_, Option<i32>>(5) == Some(1)
            && r.get::<_, Option<&str>>(6) == Some("Use tables.")
    }));
    assert!(rows.iter().any(|r| {
        r.get::<_, &str>(0) == "inner"
            && r.get::<_, Option<&str>>(7) == Some("inner-1")
            && r.get::<_, Option<&str>>(6) == Some(sentinel)
    }));

    // No read of the API returns the inner receipt or memory.reads.
    let history_json = hist(&core2).await.to_string();
    lacks! { &history_json; sentinel, "inner-1", "memory.reads" };
    for path in ["/agents", "/goals/items", "/reports", "/notices"] {
        let body = get_json(&core2, path).await.to_string();
        lacks! { &body; sentinel, "inner-1", "memory.reads" };
    }

    // Forgetting the source message removes line, span, rule, and inner rows resting on it, keeping skill rows.
    own.execute(
        "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
        &[&seed_msg_id],
    )
    .await
    .unwrap();
    let remaining: Vec<String> = own
        .query(
            "SELECT via FROM memory.reads WHERE turn_id = $1 ORDER BY via",
            &[&turn_id],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(remaining, vec!["skill"]);
}

/// Reads of one named record of a kind the scan makes none of, each asked for a record nothing has, and the refusal it
/// answers. None of them is keyed by an inner note.
const NO_RECORD: [(&str, &str, u16); 12] = [
    ("/goals/shell-runs/{id}", "/goals/shell-runs/{nil}", 404),
    ("/reports/{id}", "/reports/rep_0000000000ff", 404),
    (
        "/reports/{id}/images/{position}",
        "/reports/rep_0000000000ff/images/0",
        404,
    ),
    (
        "/runs/{run}/artifacts/{name}",
        "/runs/{nil}/artifacts/notes.md",
        404,
    ),
    ("/runs/{run}/activity", "/runs/{nil}/activity", 404),
    ("/forge/pulls/{id}", "/forge/pulls/{nil}", 404),
    ("/oauth/flows/{flow_id}", "/oauth/flows/{nil}", 404),
    ("/push/messages/{wake}", "/push/messages/{nil}", 404),
    ("/decisions/{id}", "/decisions/99999999", 404),
    (
        "/nodes/{name}/sign-in/{ask}/prompt",
        "/nodes/box/sign-in/{nil}/prompt",
        403,
    ),
    (
        "/agents/{agent}/talk/messages/{message}/images/{position}",
        "/agents/alpha/talk/messages/none/images/0",
        404,
    ),
    (
        "/notices/{id}/mail-recovery",
        "/notices/{nil}/mail-recovery",
        409,
    ),
];

/// Every read the API contracts list answers 200 and shows no private feeling, its receipt or their tables. A read that
/// a contract gains fails here until it answers 200 or is listed in [`NO_RECORD`].
#[tokio::test]
async fn no_read_of_the_api_shows_a_stored_mood_note_or_receipt() {
    let db = alpha_db("talk_reads_api_scan");
    let h = home("talk_reads_api_scan");
    let note_id = feel(&db).await.to_string();
    for picture in ["agents/alpha/assets/avatar.png", "person/avatar.png"] {
        let file = h.join(picture);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, b"\x89PNG\r\n\x1a\n a picture").unwrap();
    }
    let alpha_id = AgentId::new("alpha");
    let app_store = store(&db).await;

    let folder = scratch("talk_reads_api_scan-desk");
    let forge = desk::forge(&folder);
    let view = {
        let git = lina_core::forge::Git::new(&forge.url, &folder.join("seed-home"));
        let access = views::access::DeskAccess {
            store: &app_store,
            forge: &git,
        };
        let inbox = views::Place {
            repo: "inbox",
            goal: None,
        };
        views::make(&git, &access, "alpha", &inbox, &desk::queue())
            .await
            .unwrap()
    };
    let conversation = Uuid::new_v4();
    db_exec(
        &db,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, 'alpha', 'goal', 'Goal')",
        &[&conversation],
    )
    .await;
    let goal = app_store
        .shared(async |tx| {
            goals::goal_open(
                tx,
                &alpha_id,
                conversation,
                "Count marmots",
                "Count well",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap()
        .0;
    let entry: Uuid = q1(
        &db,
        "INSERT INTO memory.notebook (agent_id, idea, expected) VALUES ('alpha', 'Count marmots at dawn', 'count: higher') RETURNING id",
        &[],
    )
    .await;

    // Not due while the scan runs, so nothing checks it.
    let duty: Uuid = q1(
        &db,
        "INSERT INTO goals.duties (agent, title, target, criteria, check_file, cron, zone, next_due, state_at, created_at)
         VALUES ('alpha', 'Watch the marmots', 'main', 'none missing', 'count', '0 9 * * *', 'UTC', now() + interval '1 day', now(), now())
         RETURNING duty_id",
        &[],
    )
    .await;

    let mail = json!({"mcpServers": {"mail": {
        "url": "https://example.org/mcp", "auth": "oauth",
        "oauth": {"client_id": "mail", "authorization_endpoint": "https://example.org/login",
            "token_endpoint": "https://example.org/token"}
    }}});
    fs::write(h.join("mcp.json"), mail.to_string()).unwrap();
    let beta = ["agent", "set", "beta", "--model", "test-model"];
    db.lina_core(&[&beta[..], &["--mcp-servers", "mail"]].concat());

    let mut args = crate::server::owner_args(&folder);
    args.extend(["--forge".to_owned(), forge.url.clone()]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let m = live_model(rs! { says("Eleven marmots.") });
    let core = Core::launch(&db, &m, &[("LINA_HOME", h.to_str().unwrap())], &args);
    done(&say(&core, "Did you count the marmots?").await);
    let receipts: Vec<String> = db_col(&db, INNER_RECEIPTS).await;
    assert_eq!(
        receipts,
        [note_id.as_str()],
        "the scan needs a stored receipt"
    );
    let turn: Uuid = q1(
        &db,
        "SELECT turn_id FROM memory.reads WHERE via = 'inner'",
        &[],
    )
    .await;

    let machines = json!({"base": "r0", "reason": "Synthetic",
        "machines": [{"name": "phone", "roles": ["user_computer"]}]});
    let stored = client()
        .put(format!("{}/machines", api(&core)))
        .header("x-lina-token", crate::server::TOKEN)
        .header("x-forwarded-for", crate::server::OWNER_ADDRESS)
        .json(&machines)
        .send()
        .await
        .unwrap();
    assert_eq!(stored.status(), 200, "{}", stored.text().await.unwrap());

    let file = format!("repo=inbox&path={}", desk::PLAN);
    let (from, to) = (&forge.first, &forge.second);
    let given = BTreeMap::from([
        (
            "/agents/{agent}/notebook/{id}",
            format!("/agents/alpha/notebook/{entry}"),
        ),
        ("/desk/access", format!("/desk/access?{file}")),
        (
            "/desk/diff",
            format!("/desk/diff?{file}&from={from}&to={to}"),
        ),
        ("/desk/file", format!("/desk/file?{file}")),
        ("/desk/history", format!("/desk/history?{file}")),
        ("/desk/lookup", format!("/desk/lookup?{file}")),
        ("/desk/search", "/desk/search?q=train".to_owned()),
        (
            "/desk/view",
            format!("/desk/view?id={}", vs(&view.definition, "id")),
        ),
        (
            "/forge/repos/{repo}/branches",
            "/forge/repos/inbox/branches".to_owned(),
        ),
        (
            "/feed/turns/{turn}/coverage",
            format!("/feed/turns/{turn}/coverage"),
        ),
        ("/goals/duties/{id}", format!("/goals/duties/{duty}")),
        ("/goals/items/{id}", format!("/goals/items/{goal}")),
        (
            "/goals/items/{id}/sources",
            format!("/goals/items/{goal}/sources"),
        ),
        (
            "/goals/items/{item_id}/talk",
            format!("/goals/items/{goal}/talk"),
        ),
        (
            "/scenarios/{id}",
            "/scenarios/compare-contract-revisions".to_owned(),
        ),
        (
            "/channels/left-out",
            "/channels/left-out?channel=messages".to_owned(),
        ),
        ("/machines/history/{rev}", "/machines/history/r1".to_owned()),
        (
            "/mcp/connections/impact",
            "/mcp/connections/impact?route=mail".to_owned(),
        ),
        ("/settings/history/{rev}", "/settings/history/r1".to_owned()),
    ]);
    let nil = Uuid::nil().to_string();
    let mut unused: BTreeSet<&str> = given.keys().copied().collect();
    unused.extend(NO_RECORD.iter().map(|(path, ..)| *path));
    let (mut unexpected, mut shown) = (Vec::new(), BTreeSet::new());
    for contract in [
        include_str!("../../../contracts/openapi/channels.yaml"),
        include_str!("../../../contracts/openapi/goals.yaml"),
        include_str!("../../../contracts/openapi/memory.yaml"),
        include_str!("../../../contracts/openapi/permissions.yaml"),
        include_str!("../../../contracts/openapi/platform.yaml"),
        include_str!("../../../contracts/openapi/talk.yaml"),
        include_str!("../../../contracts/openapi/world.yaml"),
    ] {
        let contract: Value = serde_norway::from_str(contract).unwrap();
        for (path, item) in contract["paths"].as_object().unwrap() {
            if item["get"].is_null() {
                continue;
            }
            unused.remove(path.as_str());
            let refused = NO_RECORD.iter().find(|(of, ..)| of == path);
            let (asked, status) = match (refused, given.get(path.as_str())) {
                (Some((_, asked, status)), _) => (asked.replace("{nil}", &nil), *status),
                (None, Some(asked)) => (asked.clone(), 200),
                (None, None) => (path.replace("{agent}", "alpha"), 200),
            };
            let answer = go(client()
                .get(format!("{}{asked}", api(&core)))
                .header("x-forwarded-for", crate::server::OWNER_ADDRESS))
            .await;
            let got = answer.status().as_u16();
            let body = answer.text().await.unwrap();
            lacks(&body, &PRIVATE);
            lacks! { &body; note_id.as_str(), "memory.reads", "inner_notes" };
            if got != status {
                unexpected.push(format!("{path} answered {got}, not {status}: {body}"));
            }
            if body.contains("marmots") {
                shown.insert(path.clone());
            }
        }
    }
    assert!(unexpected.is_empty(), "{unexpected:#?}");
    assert!(unused.is_empty(), "no contract lists {unused:?}");
    // The same scan finds what these reads may show, so it does read their bodies.
    for path in [
        "/agents/{agent}/notebook",
        "/agents/{agent}/notebook/{id}",
        "/agents/{agent}/talk",
        "/goals/duties/{id}",
        "/goals/items",
        "/goals/items/{id}",
    ] {
        assert!(shown.contains(path), "{path} is missing from {shown:?}");
    }
}

const INNER_RECEIPTS: &str =
    "SELECT inner_id FROM memory.reads WHERE via = 'inner' ORDER BY inner_id";

/// Whether a turn of alpha sent the request: neither the judge nor a background reading did.
fn of_a_turn(request: &Request) -> bool {
    judged(request).is_none()
        && request.body["model"] == "test-model"
        && sys(request).contains("How LINA works")
}

/// Answers alpha's turns with `replies`, and lets the judge pass every reply.
fn live_model(replies: Vec<Reply>) -> Magpie {
    let mut replies = VecDeque::from(replies);
    Magpie::answering(move |request| {
        // The core's reads of the gateway itself, which the scan's `/quota` and `/usage` cause.
        if request.method == "GET" {
            return Reply::Status(200, "{}".to_owned());
        }
        if let Some((point, _)) = judged(request) {
            let answer = if point == "more_owed" {
                "settled"
            } else {
                "ok"
            };
            return says(&json!({"answer": answer, "reason": "scripted"}).to_string());
        }
        if !of_a_turn(request) {
            return says("{}");
        }
        replies
            .pop_front()
            .unwrap_or_else(|| Reply::Status(500, "no scripted reply left".to_owned()))
    })
}

async fn turn_requests(m: &Magpie, count: usize) -> Vec<Request> {
    until(&format!("{count} requests of turns"), || async {
        let sent: Vec<Request> = m.requests().into_iter().filter(of_a_turn).collect();
        (sent.len() >= count).then_some(sent)
    })
    .await
}

/// The server stores a reply, the appraisal reads that turn from the store, and the server's next request carries what it
/// left. The server does not start the appraisal itself yet (lina#2185), so the test runs the pass between the turns.
#[tokio::test]
async fn what_the_appraisal_reads_from_a_stored_turn_reaches_the_servers_next_request() {
    let db = alpha_db("talk_reads_appraised_turn");
    let live = FEELING_LIVE.replace(
        r#"{"judge": "#,
        r#"{"appraisal": {"model": "test-appraisal", "reasoning_effort": "low"}, "judge": "#,
    );
    assert_ne!(live, FEELING_LIVE);
    db_batch(&db, &live).await;
    let m = live_model(rs! { says("I see."), says("All right.") });
    let core = Core::start(&db, &m);
    done(&say(&core, "That plan was careless.").await);

    let read = json!({
        "kind": "rough_words", "about": "a sentinelmood remark", "expected": "calm feedback",
        "felt": "quietly sentinelfelt", "plain_unsaid": "I sentinelunsaid it", "held": "a sentinelheld evening",
    });
    let appraiser = Magpie::start(rs! { says(&read.to_string()) });
    let gateway = lina_core::model::Magpie::new(&appraiser.base_url(), "synthetic").unwrap();
    let app_store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    inner_events::pass(
        &app_store,
        &gateway,
        &alpha,
        system_clock()(),
        AppraisalConfig::default(),
    )
    .await
    .unwrap();
    let asked = appraiser.requests();
    assert_eq!(asked.len(), 1);
    let given: Value = serde_json::from_str(&last_said(&asked[0])).unwrap();
    has! { vs(&given["event"], "text"); "That plan was careless." };
    assert_eq!(given["event"]["reply"], "I see.");

    done(&say(&core, "What is next?").await);
    let sent = turn_requests(&m, 2).await;
    lacks(sys(&sent[0]), &PRIVATE);
    has! { sys(&sent[1]); "Current feeling is strongly hurt.", "sentinelmood", "sentinelfelt", "sentinelheld" };
    lacks! { sys(&sent[1]); "sentinelunsaid" };
}

/// A decision about money is the one request of that kind the code tells apart: a judgement card, and the turn its
/// answer opens.
#[tokio::test]
async fn a_money_card_the_turn_of_its_answer_and_the_other_judge_question_get_no_private_feeling() {
    let db = alpha_db("talk_reads_money_card");
    feel(&db).await;
    let ask = json!({"question": "Pay the deposit?", "judgement": true, "reason": "The hall holds the date only with it."});
    let m = live_model(rs! { call1("call_pay", "clarify", ask), says("I asked."), says("Noted.") });
    let core = Core::start(&db, &m);
    done(&say(&core, "Book the hall.").await);

    let sent = turn_requests(&m, 2).await;
    has! { sys(&sent[0]); "sentinelmood", "sentinelfelt", "sentinelheld", "Usually reveals", "current feeling shows", "just shared heavy news", "goes against what feels welcome" };

    let cards = on_person(&core).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    let card = item_json(&core, vs(&cards[0], "id")).await;
    assert_eq!(card["todo"]["judgement"], true, "{card}");
    lacks(&card.to_string(), &PRIVATE);
    let rows: Vec<String> = db_col(
        &db,
        "SELECT to_jsonb(t)::text FROM goals.todos AS t UNION ALL SELECT to_jsonb(o)::text FROM public.outgoing AS o",
    )
    .await;
    has! { &rows.concat(); "Pay the deposit?" };
    lacks(&rows.concat(), &PRIVATE);

    let (point, facts) = until("a judge question that is not about the bond", || async {
        let asked = m.requests();
        asked
            .iter()
            .filter_map(judged)
            .find(|(p, _)| p != "bond_reply")
    })
    .await;
    assert_eq!(point, "more_owed");
    lacks(&facts.to_string(), &PRIVATE);

    ans_ok(&core, vs(&card, "id"), json!({"text": "Pay it."})).await;
    let sent = turn_requests(&m, 3).await;
    has! { &last_said(&sent[2]); "Pay it." };
    lacks(&sent[2].body.to_string(), &PRIVATE);
}

/// The reopened engine may answer the opening message and the steer in one request or in two, so what holds for one
/// holds for every request after the first.
#[tokio::test]
async fn a_steer_that_reopens_the_engine_leaves_one_receipt_of_the_note_the_reply_was_written_from()
{
    let db = alpha_db("talk_reads_steer_receipt");
    let first = feel(&db).await;
    let m = live_model(
        rs! { Reply::Hold(vec!["Half ".into()]), says("A whole answer."), says("A second answer.") },
    );
    let core = Core::start(&db, &m);
    let opening = send(&core, "alpha", "How was your day?").await;
    has! { sys(&turn_requests(&m, 1).await[0]); "sentinelfelt", "sentinelheld" };

    let gone = store(&db)
        .await
        .scoped(&AgentId::new("alpha"), async |tx| {
            inner::let_go(tx, first, None).await
        })
        .await
        .unwrap();
    assert!(gone);
    let second = note(&db, "reads-second", "calmer than before", "").await;
    let steer = frames(&whole(send(&core, "alpha", "And the evening?").await).await);
    assert_eq!(steer[0].data["delivery"], "steered");
    done(&frames(&whole(opening).await));

    let sent = turn_requests(&m, 2).await;
    assert!(sent.len() <= 3, "{} requests of the turn", sent.len());
    for request in &sent[1..] {
        has! { sys(request); "calmer than before" };
        lacks! { sys(request); "sentinelfelt", "sentinelheld" };
    }
    has! { &last_said(sent.last().unwrap()); "And the evening?" };
    assert_eq!(turns(&db).await, ["complete"]);
    let receipts: Vec<String> = db_col(&db, INNER_RECEIPTS).await;
    assert_eq!(receipts, [second.to_string()]);
}

#[tokio::test]
async fn a_turn_that_fails_on_the_engine_leaves_no_inner_receipt() {
    let db = alpha_db("talk_reads_failed_receipt");
    feel(&db).await;
    let refused = json!({"error": {"message": "model gpt-x is not allowed (HTTP 400)"}});
    let m = live_model(rs! { Reply::Status(400, refused.to_string()) });
    let core = Core::start(&db, &m);
    let failed = say(&core, "How was your day?").await;
    ev_is(&failed, "talk.started run.started error done");
    has! { sys(&turn_requests(&m, 1).await[0]); "sentinelfelt" };
    assert_eq!(turns(&db).await, ["failed"]);
    assert_eq!(db_cnt(&db, "memory.reads WHERE via = 'inner'").await, 0);
}

#[tokio::test]
async fn retained_frozen_rules_and_startup_compaction_record_delivered_receipts() {
    let db = alpha_db("talk_reads_frozen_and_compact");
    let h = home("talk_reads_frozen_and_compact");
    let own = owner(&db).await;
    let seed_msg_id: i64 = own
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ('alpha:seed2', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'Use tables.', 'x', now())
             RETURNING message_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let rule_id = Uuid::new_v4();
    let app_store = store(&db).await;
    let alpha_id = AgentId::new("alpha");
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed2', 'conduct', 'all', '*', NULL, 'Use tables.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    own.execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
         VALUES ('person:owner', '*', 'person', 'owner', '', 'owner')",
        &[],
    )
    .await
    .unwrap();
    let line_1: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             VALUES ('*', 'person:owner', '2026-11-20', 'agent', 'Rowan reviews on Mondays.')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'alpha')",
        &[&line_1, &seed_msg_id],
    )
    .await
    .unwrap();

    let m = Magpie::start(rs! {
        says("First reply."),
        says("Second reply."),
        says("Third reply.")
    });
    let core = core_at(&db, &m, &h);

    // Turn 1 freezes the prompt with rule v1 and line_1.
    done(&say(&core, "First turn.").await);

    // Update the standing rule to v2 and add line_2 while the conversation is still warm.
    // line_1 stays current until Turn 3 so Turn 2 exercises frozen-prompt retention under lina#95
    // (where ending a rendered card line must invalidate the cached briefing immediately).
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed2', 'conduct', 'all', '*', NULL, 'Use lists.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    let line_2: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             VALUES ('*', 'person:owner', '2026-11-22', 'agent', 'Rowan prefers tea.')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'alpha')",
        &[&line_2, &seed_msg_id],
    )
    .await
    .unwrap();

    // Turn 2 retains the frozen prompt, so it must still record rule v1 ("Use tables.") and line_1.
    done(&say(&core, "Second turn.").await);

    // End line_1 and mark the conversation stale so Turn 3 triggers startup compaction and re-renders the briefing.
    own.execute(
        "UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'changed' WHERE line_id = $1",
        &[&line_1],
    )
    .await
    .unwrap();
    own.execute(
        "UPDATE talk.conversations SET stale = true WHERE kind = 'app'",
        &[],
    )
    .await
    .unwrap();
    done(&say(&core, "Third turn.").await);

    let turn_ids: Vec<Uuid> = own
        .query(
            "SELECT t.turn_id FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
             WHERE c.kind = 'app' ORDER BY t.seq",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(turn_ids.len(), 3);

    // Turn 2 (retained frozen prompt): rule v1 and line_1.
    let t2_rules: Vec<(i32, String)> = own
        .query(
            "SELECT rule_version, words FROM memory.reads WHERE turn_id = $1 AND via = 'rule'",
            &[&turn_ids[1]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(t2_rules, vec![(1, "Use tables.".to_owned())]);
    let t2_briefing: Vec<i64> = own
        .query(
            "SELECT line_id FROM memory.reads WHERE turn_id = $1 AND via = 'briefing'",
            &[&turn_ids[1]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(t2_briefing, vec![line_1]);

    // Turn 3 (post-compaction briefing): rule v2 and line_2 only.
    let t3_rules: Vec<(i32, String)> = own
        .query(
            "SELECT rule_version, words FROM memory.reads WHERE turn_id = $1 AND via = 'rule'",
            &[&turn_ids[2]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(t3_rules, vec![(2, "Use lists.".to_owned())]);
    let t3_briefing: Vec<i64> = own
        .query(
            "SELECT line_id FROM memory.reads WHERE turn_id = $1 AND via = 'briefing'",
            &[&turn_ids[2]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(t3_briefing, vec![line_2]);
}

#[tokio::test]
async fn mid_turn_compaction_records_new_briefing_and_rule_receipts_while_retaining_prior() {
    let db = alpha_db("talk_reads_mid_turn_compact");
    let h = home("talk_reads_mid_turn_compact");
    let window: i32 = 4_000;
    db_exec(
        &db,
        "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
        &[&window],
    )
    .await;
    let own = owner(&db).await;
    let seed_msg_id: i64 = own
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ('alpha:seed3', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'Use tables.', 'x', now())
             RETURNING message_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let rule_id = Uuid::new_v4();
    let app_store = store(&db).await;
    let alpha_id = AgentId::new("alpha");
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed3', 'conduct', 'all', '*', NULL, 'Use tables.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    own.execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
         VALUES ('person:owner', '*', 'person', 'owner', '', 'owner')",
        &[],
    )
    .await
    .unwrap();
    let line_1: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             VALUES ('*', 'person:owner', '2026-11-20', 'agent', 'Rowan reviews on Mondays.')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'alpha')",
        &[&line_1, &seed_msg_id],
    )
    .await
    .unwrap();

    let words: Vec<String> = (1..700_u64)
        .map(|n| format!("w{:06x}", n * 2_654_435_761 % 0xff_ffff))
        .collect();
    let oldest = format!("I will remember the plum dumpling. {}", words.join(" "));
    let (tx_compact, rx_compact) = tokio::sync::oneshot::channel::<()>();
    let (tx_updated, rx_updated) = std::sync::mpsc::channel::<()>();
    let mut tx_compact = Some(tx_compact);
    let mut step = 0usize;
    let m = Magpie::answering(move |_req| {
        step += 1;
        match step {
            1 => Reply::Stream(vec![oldest.clone()], Some(usage(500, 3))),
            2 => Reply::Stream(vec!["Second answer.".to_owned()], Some(usage(500, 3))),
            3 => Reply::Asked(
                vec![call("call_search", "search", json!({"query": "zzqxvk"}))],
                usage(3_500, 3),
            ),
            4 => {
                if let Some(tx) = tx_compact.take() {
                    let _ = tx.send(());
                    rx_updated.recv().unwrap();
                }
                says("The person asked the agent to remember a snack, and it agreed.")
            }
            _ => Reply::Stream(vec!["I looked.".to_owned()], Some(usage(500, 3))),
        }
    });
    let core = core_at(&db, &m, &h);

    done(&say(&core, "Please remember the plum dumpling.").await);
    done(&say(&core, "A second request.").await);

    // Update the standing rule to v2, end line_1, and add line_2 mid-turn while Turn 3 compacts
    // (after Turn 3 has already dispatched with rule v1 and line_1).
    let updater_dsn = db.owner_dsn();
    let updater = tokio::spawn(async move {
        rx_compact.await.unwrap();
        let (own_bg, conn) = tokio_postgres::connect(&updater_dsn, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(conn);
        app_store
            .scoped(&alpha_id, async |tx| {
                tx.execute(
                    "SELECT memory.record_standing_rule($1, 'alpha:seed3', 'conduct', 'all', '*', NULL, 'Use lists.')",
                    &[&rule_id],
                )
                .await?;
                Ok(())
            })
            .await
            .unwrap();
        own_bg
            .execute(
                "UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'changed' WHERE line_id = $1",
                &[&line_1],
            )
            .await
            .unwrap();
        let line_2: i64 = own_bg
            .query_one(
                "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
                 VALUES ('*', 'person:owner', '2026-11-22', 'agent', 'Rowan prefers tea.')
                 RETURNING line_id",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        own_bg
            .execute(
                "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'alpha')",
                &[&line_2, &seed_msg_id],
            )
            .await
            .unwrap();
        tx_updated.send(()).unwrap();
        line_2
    });

    // Turn 3 starts with the frozen prompt (rule v1, line_1), then compacts mid-turn to rule v2 and line_2.
    done(&say(&core, "A third request.").await);
    let line_2 = updater.await.unwrap();

    let turn_ids: Vec<Uuid> = own
        .query(
            "SELECT t.turn_id FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
             WHERE c.kind = 'app' ORDER BY t.seq",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(turn_ids.len(), 3);

    let t3_rules: Vec<(i32, String)> = own
        .query(
            "SELECT rule_version, words FROM memory.reads
             WHERE turn_id = $1 AND via = 'rule' ORDER BY rule_version",
            &[&turn_ids[2]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(
        t3_rules,
        vec![(1, "Use tables.".to_owned()), (2, "Use lists.".to_owned())]
    );

    let t3_briefing: Vec<i64> = own
        .query(
            "SELECT line_id FROM memory.reads
             WHERE turn_id = $1 AND via = 'briefing' ORDER BY line_id",
            &[&turn_ids[2]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(t3_briefing, vec![line_1, line_2]);
}

#[tokio::test]
async fn pre_0276_app_conversation_initializes_prompt_rules_on_warm_turn() {
    let db = alpha_db("talk_reads_pre_0276_app");
    let h = home("talk_reads_pre_0276_app");
    let own = owner(&db).await;
    let app_store = store(&db).await;
    let alpha_id = AgentId::new("alpha");
    let m = Magpie::start(rs! {
        says("First."),
        says("Second."),
        says("Third."),
        says("Fourth."),
        says("Fifth.")
    });
    let core = core_at(&db, &m, &h);

    // Turn 1 freezes the prompt with genuinely zero standing rules.
    done(&say(&core, "First turn with no rules.").await);

    own.execute(
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
         VALUES ('alpha:seed4', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'Use tables.', 'x', now())",
        &[],
    )
    .await
    .unwrap();
    let rule_id = Uuid::new_v4();
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed4', 'conduct', 'all', '*', NULL, 'Use tables.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    // Turn 2 is warm and its frozen prompt has no rules section, so prompt_rules must stay empty.
    done(&say(&core, "Second turn without rules in prompt.").await);
    let prompt_rules_after_t2: Value = own
        .query_one(
            "SELECT prompt_rules FROM talk.conversations WHERE kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(prompt_rules_after_t2, json!([]));

    // Turn 3 compacts and renders the standing rule into system_prompt.
    own.execute(
        "UPDATE talk.conversations SET stale = true WHERE kind = 'app'",
        &[],
    )
    .await
    .unwrap();
    done(&say(&core, "Third turn renders rule.").await);

    // Simulate a pre-0276 conversation row whose system_prompt has standing rules while prompt_rules defaults to [].
    own.execute(
        "UPDATE talk.conversations SET prompt_rules = '[]'::jsonb WHERE kind = 'app'",
        &[],
    )
    .await
    .unwrap();

    // Turn 4 is warm; it must initialize prompt_rules from system_prompt and record the rule receipt.
    done(&say(&core, "Fourth turn initializes legacy prompt_rules.").await);

    // End the rule on the same calendar day with the same statement (creating ended v2 and marking v1 replaced),
    // then simulate a legacy warm row whose prompt still holds v1. Recovery must select v1, never ended v2.
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed4', 'conduct', 'all', '*', NULL, 'Use tables.', 'ended')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    own.execute(
        "UPDATE talk.conversations SET prompt_rules = '[]'::jsonb WHERE kind = 'app'",
        &[],
    )
    .await
    .unwrap();
    done(&say(&core, "Fifth turn recovers v1 after same-day end.").await);

    let turn_ids: Vec<Uuid> = own
        .query(
            "SELECT t.turn_id FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
             WHERE c.kind = 'app' ORDER BY t.seq",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(turn_ids.len(), 5);

    let t2_rule_count: i64 = own
        .query_one(
            "SELECT count(*) FROM memory.reads WHERE turn_id = $1 AND via = 'rule'",
            &[&turn_ids[1]],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(t2_rule_count, 0);

    let t4_rules: Vec<(Uuid, i32, String)> = own
        .query(
            "SELECT rule_id, rule_version, words FROM memory.reads
             WHERE turn_id = $1 AND via = 'rule'",
            &[&turn_ids[3]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    assert_eq!(t4_rules, vec![(rule_id, 1, "Use tables.".to_owned())]);

    let t5_rules: Vec<(Uuid, i32, String)> = own
        .query(
            "SELECT rule_id, rule_version, words FROM memory.reads
             WHERE turn_id = $1 AND via = 'rule'",
            &[&turn_ids[4]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    assert_eq!(t5_rules, vec![(rule_id, 1, "Use tables.".to_owned())]);

    let persisted_rules: Value = own
        .query_one(
            "SELECT prompt_rules FROM talk.conversations WHERE kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        persisted_rules,
        json!([{"rule_id": rule_id, "version": 1, "words": "Use tables."}])
    );
}

#[tokio::test]
async fn pre_0276_ambiguous_same_day_revision_is_not_misattributed() {
    let db = alpha_db("talk_reads_pre_0276_ambiguous");
    let h = home("talk_reads_pre_0276_ambiguous");
    let own = owner(&db).await;
    let app_store = store(&db).await;
    let alpha_id = AgentId::new("alpha");

    own.execute(
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
         VALUES ('alpha:seed5', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'Use tables.', 'x', now())",
        &[],
    )
    .await
    .unwrap();
    let rule_id = Uuid::new_v4();
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed5', 'conduct', 'all', '*', NULL, 'Use tables.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    let m = Magpie::start(rs! { says("First."), says("Second.") });
    let core = core_at(&db, &m, &h);

    // Turn 1 freezes the prompt with rule v1.
    done(&say(&core, "First turn.").await);

    // Record an active v2 on the same calendar day with whitespace-only differences so v1 and v2 render identically.
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed5', 'conduct', 'all', '*', NULL, 'Use  tables.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    // Simulate a pre-0276 warm row whose frozen prompt holds v1 while prompt_rules defaults to [].
    own.execute(
        "UPDATE talk.conversations SET prompt_rules = '[]'::jsonb WHERE kind = 'app'",
        &[],
    )
    .await
    .unwrap();

    // Turn 2 must not misattribute the frozen prompt to undelivered v2.
    done(&say(&core, "Second turn.").await);

    let turn_ids: Vec<Uuid> = own
        .query(
            "SELECT t.turn_id FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
             WHERE c.kind = 'app' ORDER BY t.seq",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(turn_ids.len(), 2);

    let t2_rule_count: i64 = own
        .query_one(
            "SELECT count(*) FROM memory.reads WHERE turn_id = $1 AND via = 'rule'",
            &[&turn_ids[1]],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(t2_rule_count, 0);

    let persisted_rules: Value = own
        .query_one(
            "SELECT prompt_rules FROM talk.conversations WHERE kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(persisted_rules, json!([]));
}

#[tokio::test]
async fn compacting_turn_goal_wake_fixture_and_open_sum_record_summary_receipts_until_forgotten() {
    let db = alpha_db("talk_reads_summaries");
    let h = home("talk_reads_summaries");
    let window: i32 = 4_000;
    db_exec(
        &db,
        "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
        &[&window],
    )
    .await;
    db_exec(
        &db,
        "INSERT INTO world.agents (agent_id, model) VALUES ('beta', 'test-model')",
        &[],
    )
    .await;
    let own = owner(&db).await;
    let app_store = store(&db).await;
    let alpha_id = AgentId::new("alpha");

    let words: Vec<String> = (1..700_u64)
        .map(|n| format!("s{:06x}", n * 2_654_435_761 % 0xff_ffff))
        .collect();
    let oldest = format!("I noted the apricot jam. {}", words.join(" "));
    let mut step = 0usize;
    let m = Magpie::answering(move |_req| {
        step += 1;
        match step {
            1 => Reply::Stream(vec![oldest.clone()], Some(usage(500, 3))),
            2 => Reply::Stream(vec!["Second answer.".to_owned()], Some(usage(3_500, 3))),
            3 => says("The person mentioned apricot jam and the agent noted it."),
            _ => Reply::Stream(vec!["After compaction.".to_owned()], Some(usage(500, 3))),
        }
    });
    let core = core_at(&db, &m, &h);
    done(&say(&core, "Remember the apricot jam.").await);
    done(&say(&core, "Second turn.").await);
    // Turn 3 starts at prompt_tokens >= 3/4 * window, triggers compaction, and places the leaf summary.
    done(&say(&core, "Third turn.").await);
    drop(core);

    let (summary_id, turn1_msg_id, compact_turn): (i64, i64, Uuid) = {
        let sid: i64 = own
            .query_one("SELECT summary_id FROM memory.summaries", &[])
            .await
            .unwrap()
            .get(0);
        let turns: Vec<Uuid> = own
            .query(
                "SELECT t.turn_id FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
                 WHERE c.kind = 'app' ORDER BY t.seq",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(turns.len(), 3);
        let mid: i64 = own
            .query_one(
                "SELECT message_id FROM talk.messages WHERE turn_id = $1 AND role = 'user' LIMIT 1",
                &[&turns[0]],
            )
            .await
            .unwrap()
            .get(0);
        (sid, mid, turns[2])
    };

    // Compacting turn recorded exactly one summary receipt.
    let compact_receipts: Vec<i64> = own
        .query(
            "SELECT summary_id FROM memory.reads WHERE turn_id = $1 AND via = 'summary'",
            &[&compact_turn],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(compact_receipts, vec![summary_id]);

    // Keep an unrelated skill receipt on the compacting turn to ensure forget leaves it intact.
    app_store
        .scoped(&alpha_id, async |tx| {
            reads::record_skill(tx, reads::Target::Turn(compact_turn), "notes", "v1").await
        })
        .await
        .unwrap();

    // Seed a second agent's summary so record_summaries proves cross-agent rows are skipped.
    let beta_conv = Uuid::new_v4();
    let beta_turn = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'beta', 'app', 'Beta')",
        &[&beta_conv],
    )
    .await
    .unwrap();
    let beta_seq: i64 = own
        .query_one(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'beta', $2, 'complete', 'test-model', 'medium') RETURNING seq",
            &[&beta_turn, &beta_conv],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts, turn_id)
         VALUES ('beta:m1', 'agent', 'beta', 's', 'user', 'owner', 'owner', 'agent', 'Beta secret.', 'bx', now(), $1)",
        &[&beta_turn],
    )
    .await
    .unwrap();
    let beta_summary: i64 = own
        .query_one(
            "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
             VALUES ('beta', $1, 0, $2, $2, 'Beta summary.') RETURNING summary_id",
            &[&beta_conv, &beta_seq],
        )
        .await
        .unwrap()
        .get(0);

    // Goal-wake fixture (until #1931 adds summaries to the goal digest).
    let goal_conv = Uuid::new_v4();
    let goal_turn = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'goal', 'Goal')",
        &[&goal_conv],
    )
    .await
    .unwrap();
    own.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'medium')",
        &[&goal_turn, &goal_conv],
    )
    .await
    .unwrap();
    app_store
        .scoped(&alpha_id, async |tx| {
            reads::record_summaries(
                tx,
                reads::Target::Turn(goal_turn),
                &[summary_id, summary_id, beta_summary],
            )
            .await
        })
        .await
        .unwrap();
    let goal_receipts: Vec<i64> = own
        .query(
            "SELECT summary_id FROM memory.reads WHERE turn_id = $1 AND via = 'summary'",
            &[&goal_turn],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(goal_receipts, vec![summary_id]);

    // Opening sum:<id> twice leaves one summary receipt; opening another agent's sum leaves none.
    let m2 = Magpie::start(rs! {
        rcalls! {
            "c_open_1" => open {"ref": format!("sum:{summary_id}")};
            "c_open_2" => open {"ref": format!("sum:{summary_id}")};
            "c_open_other" => open {"ref": format!("sum:{beta_summary}")};
        },
        says("Opened the summary.")
    });
    let core2 = core_at(&db, &m2, &h);
    done(&say(&core2, "Open that summary.").await);
    let open_turn: Uuid = own
        .query_one(
            "SELECT t.turn_id FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
             WHERE c.kind = 'app' AND c.agent_id = 'alpha' ORDER BY t.seq DESC LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let open_receipts: Vec<i64> = own
        .query(
            "SELECT summary_id FROM memory.reads WHERE turn_id = $1 AND via = 'summary'",
            &[&open_turn],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(open_receipts, vec![summary_id]);

    // Forgetting turn 1's message withdraws the summary and removes all three turns' summary receipts.
    own.execute(
        "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
        &[&turn1_msg_id],
    )
    .await
    .unwrap();
    let remaining_summaries: i64 = own
        .query_one(
            "SELECT count(*) FROM memory.reads WHERE summary_id = $1",
            &[&summary_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(remaining_summaries, 0);
    let remaining_compact: Vec<String> = own
        .query(
            "SELECT via FROM memory.reads WHERE turn_id = $1 ORDER BY via",
            &[&compact_turn],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(remaining_compact, vec!["skill"]);
}

#[tokio::test]
async fn stored_inner_notes_never_leak_to_api_settings_notebook_search_or_a_prompt_while_world_is_off()
 {
    let db = alpha_db("inner_notes_api_privacy");
    let h = home("inner_notes_api_privacy");
    let own = owner(&db).await;
    let app_store = store(&db).await;
    let alpha_id = AgentId::new("alpha");
    let sentinel_felt = "inner-felt-quartz-sentinel";
    let sentinel_unsaid = "inner-unsaid-basalt-sentinel";
    let sentinel_held = "inner-held-slate-sentinel";

    let conv_id = Uuid::new_v4();
    let turn_id = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'app', 'Prompt')",
        &[&conv_id],
    )
    .await
    .unwrap();
    own.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'medium')",
        &[&turn_id, &conv_id],
    )
    .await
    .unwrap();
    let row = own
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                 role, speaker, grade, scope, content, content_sha256, ts, native)
             VALUES ('alpha:priv-1', 'agent', 'alpha', $1, $1, $2, 'user', 'owner', 'owner', 'agent',
                 'Check the status.', 'p1', now(), '{}'::jsonb)
             RETURNING message_id, message_id::text || ':' || xmin::text",
            &[&conv_id.to_string(), &turn_id],
        )
        .await
        .unwrap();
    let (msg_id, msg_rev): (i64, String) = (row.get(0), row.get(1));

    let note_id = app_store
        .scoped(&alpha_id, async |tx| {
            lina_core::memory::inner::record(
                tx,
                &lina_core::memory::inner::NewInnerNote {
                    person_id: lina_core::memory::inner::OWNER_PERSON_ID.to_owned(),
                    source: lina_core::memory::inner::InnerSource::Message {
                        message_id: msg_id,
                        revision: msg_rev,
                    },
                    felt: sentinel_felt.to_owned(),
                    plain_unsaid: sentinel_unsaid.to_owned(),
                    held: sentinel_held.to_owned(),
                    written_at: None,
                },
            )
            .await
            .map_err(|e| match e {
                lina_core::memory::inner::InnerError::Store(err) => err,
                other => panic!("unexpected validation error: {other}"),
            })
        })
        .await
        .unwrap();

    let owner_dir = h.join("owner-gate");
    std::fs::create_dir_all(&owner_dir).unwrap();
    let owner_args = crate::server::owner_args(&owner_dir);
    let owner_refs: Vec<&str> = owner_args.iter().map(String::as_str).collect();
    let m = Magpie::start(rs! { says("All quiet.") });
    let core =
        crate::server::Core::launch(&db, &m, &[("LINA_HOME", h.to_str().unwrap())], &owner_refs);
    done(&say(&core, "Hello there.").await);

    // World is off in this store, so the server gives the turn no inner text.
    let reqs: Vec<Value> = m.requests().into_iter().map(|r| r.body).collect();
    assert!(!reqs.is_empty());
    let req_dump = serde_json::to_string(&reqs).unwrap();
    let note_str = note_id.to_string();
    lacks! { &req_dump; sentinel_felt, sentinel_unsaid, sentinel_held, note_str.as_str(), "inner_notes" };

    // Owner-device agent settings view returns 200 and stays free of inner notes.
    let owner_resp = client()
        .get(format!("{}/agents/alpha", api(&core)))
        .header("x-lina-token", crate::server::TOKEN)
        .header("x-forwarded-for", crate::server::OWNER_ADDRESS)
        .send()
        .await
        .unwrap();
    assert_eq!(owner_resp.status(), 200, "/agents/alpha");
    let owner_body = owner_resp.text().await.unwrap();
    lacks! { &owner_body; sentinel_felt, sentinel_unsaid, sentinel_held, note_str.as_str(), "inner_notes" };

    // Every read/settings/diary/search/notice/export surface stays free of inner notes and the gap.
    for path in [
        "/agents",
        "/agents/alpha/talk",
        "/agents/alpha/talk/sources",
        "/agents/alpha/talk/references",
        "/agents/alpha/notebook",
        "/settings",
        "/settings/world",
        "/goals/items",
        "/reports",
        "/notices",
        "/outgoing/released",
        "/usage/agents",
        "/usage/world",
    ] {
        let body = get_json(&core, path).await.to_string();
        lacks! { &body; sentinel_felt, sentinel_unsaid, sentinel_held, note_str.as_str(), "inner_notes" };
    }
    for (path, query) in [
        ("/goals/search", "sentinel"),
        ("/talk/search", "sentinel"),
        ("/goals/search", sentinel_felt),
        ("/talk/search", sentinel_unsaid),
    ] {
        let (status, body) = post_json(&core, path, &json!({ "query": query })).await;
        assert_eq!(status, 200, "{path} returned {status}: {body}");
        let body_str = body.to_string();
        lacks! { &body_str; sentinel_felt, sentinel_unsaid, sentinel_held, note_str.as_str(), "inner_notes" };
    }
}
