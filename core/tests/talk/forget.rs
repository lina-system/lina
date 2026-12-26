//! Talk-path forgetting: explicit selection, natural-language deictic resolution, core refusals,
//! compacted summary invalidation, and pre-dispatch briefing freshness checks (lina#95).

use super::forget_arguments::{emptied, gone_from_calls, pair, stored_args};
use super::*;

const PAGE: &str = "person:owner";

fn res(req: &Request, id: &str) -> Value {
    result_of(&req.body, id)
}

async fn page(db: &Database, slug: &str, agent: &str, compiled: &str) {
    db_exec(
        db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
         VALUES ($1, $2, 'person', 'owner', $3, 'owner')",
        &[&slug, &agent, &compiled],
    )
    .await;
}

async fn line(db: &Database, slug: &str, grade: &str, text: &str) -> i64 {
    q1(
        db,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
         SELECT agent_id, slug, '2026-11-20', $1, $2 FROM memory.pages WHERE slug = $3 RETURNING line_id",
        &[&grade, &text, &slug],
    )
    .await
}

#[tokio::test]
async fn forget_talk_path_explicit_deictic_and_refusals() {
    // 1. Read request cannot trigger forget; explicit selection forgets only designated line and keeps requesting message.
    {
        const FACT: &str = "Rowan keeps rare orchids in the shed.";
        let (db, _, _) = start_agents("talk_forget_explicit", &["alpha"], vec![]);
        page(&db, PAGE, "*", "").await;
        let line_id = line(&db, PAGE, "agent", FACT).await;
        let line_ref = format!("line:{line_id}");
        let r = rs! {
            rcall!("call_read_forget", forget {"refs": [&line_ref]}), says("Refused."),
            rcall!("call_do_forget", forget {"refs": [&line_ref]}), says("Forgotten."),
            rcall!("call_search", search {"query": "orchids"}), says("Nothing found."),
        };
        let (m, core) = run(&db, r);

        say(&core, &format!("Show me {line_ref}.")).await;
        say(&core, &format!("Forget {line_ref}.")).await;
        say(&core, "What do I keep in the shed?").await;

        let sent = m.requests();
        let refused = res(&sent[1], "call_read_forget");
        assert!(
            refused["error"].is_string(),
            "read message must not authorize forget: {refused}"
        );
        let done = res(&sent[3], "call_do_forget");
        assert_eq!(done["forgotten"], json!([line_ref]));
        assert!(sys(&sent[2]).contains(FACT));
        lacks! { sys(&sent[3]); FACT, &line_ref };
        assert_eq!(done["reason"], "forgotten");
        let hits = res(&sent[5], "call_search")["hits"]
            .as_array()
            .unwrap()
            .len();
        assert_eq!(hits, 0, "forgotten line must not appear in search");

        let order_text = format!("Forget {line_ref}.");
        let order_kept: i64 = q1(
            &db,
            "SELECT count(*) FROM talk.messages WHERE agent_id = 'alpha' AND role = 'user' AND strpos(content, $1) > 0 AND forgotten_at IS NULL",
            &[&order_text],
        )
        .await;
        assert_eq!(order_kept, 1, "requesting message must be preserved");
    }

    // 2. "Do not keep this." resolves unambiguously to the immediately preceding turn of the current conversation,
    //    drops covering summaries, and never falls back to an earlier conversation when there is no prior turn.
    {
        let (db, _, _) = start_agents("talk_forget_deictic", &["alpha", "beta"], vec![]);
        // First, beta has NO prior turn: "Do not keep this." must be refused with clarify=true.
        let r = rs! {
            rcall!("call_beta_bad", forget {"refs": ["msg:alpha:fake"]}), says("Please clarify."),
        };
        let (m, core) = run(&db, r);
        post(&core, "beta", "Do not keep this.").await;
        let sent = m.requests();
        let refused = res(&sent[1], "call_beta_bad");
        assert!(refused["error"].is_string() && refused["clarify"] == json!(true));
    }
    {
        let db = alpha_db("talk_forget_previous");
        let (_first, core) = run(&db, rs! { says("Understood.") });
        say_ok(&core, "Remember the blue folder.").await;
        drop(core);
        let uid: String = db_one(&db, "SELECT uid FROM talk.messages WHERE role='user'").await;
        let reference = format!("msg:{uid}");
        let (m, core) = run(
            &db,
            rs! {
                rcall!("previous", forget {"refs": [&reference]}), says("Done.")
            },
        );
        say_ok(&core, "Do not keep this.").await;
        assert_eq!(
            res(&m.requests()[1], "previous")["forgotten"],
            json!([reference])
        );
        let removed: Vec<String> = db_col(
            &db,
            "SELECT uid FROM talk.messages WHERE forgotten_at IS NOT NULL",
        )
        .await;
        assert_eq!(removed, [uid]);
        lacks! { &m.requests()[1].body.to_string(); "Remember the blue folder." };
    }
}

#[tokio::test]
async fn forget_a_unique_memory_by_its_words_but_not_a_second_partial_match() {
    let (db, _, _) = start_agents("talk_forget_unique", &["alpha"], vec![]);
    page(&db, PAGE, "*", "").await;
    let blue = line(&db, PAGE, "agent", "Rowan grows blue orchids.").await;
    let white = line(&db, PAGE, "agent", "Rowan grows white orchids.").await;
    let reference = format!("line:{blue}");
    let (m, core) = run(
        &db,
        rs! {
            rcall!("unique", forget {"refs": [&reference]}), says("Done."),
        },
    );
    say_ok(&core, "Please forget the memory about blue orchids.").await;
    assert_eq!(
        res(&m.requests()[1], "unique")["forgotten"],
        json!([reference])
    );
    let remaining: Vec<i64> = db_col(
        &db,
        "SELECT line_id FROM memory.lines WHERE page_slug='person:owner'",
    )
    .await;
    assert_eq!(remaining, [white]);
}

#[tokio::test]
async fn forget_retry_rechecks_access_and_another_reader_keeps_the_line() {
    let (db, _, _) = start_agents("talk_forget_retry", &["alpha", "beta"], vec![]);
    page(&db, PAGE, "*", "").await;
    const MARKER: &str = "Rowan tends a walled garden.";
    let id = line(&db, PAGE, "agent", MARKER).await;
    let (release, gate) = std::sync::mpsc::channel();
    let mut first = true;
    let m = Magpie::answering(move |_| {
        if std::mem::take(&mut first) {
            let _ = gate.recv();
            return Reply::Cut;
        }
        says("Ready.")
    });
    let core = Core::start(&db, &m);
    let response = send(&core, "alpha", "Hello.").await;
    until_requests(&m, 1).await;
    assert!(sys(&m.requests()[0]).contains(MARKER));
    owner(&db)
        .await
        .batch_execute(&format!(
            "CREATE POLICY withdraw ON memory.lines AS RESTRICTIVE FOR SELECT TO lina_app
         USING (line_id <> {id} OR public.lina_current_agent() <> 'alpha')"
        ))
        .await
        .unwrap();
    release.send(()).unwrap();
    let body = response.text().await.unwrap();
    assert!(body.contains("run.completed"), "{body}");
    let retry = m.requests();
    assert_eq!(retry.len(), 2);
    lacks! { sys(&retry[1]); MARKER, &format!("line:{id}") };
    post(&core, "beta", "Hello.").await;
    assert!(sys(m.requests().last().unwrap()).contains(MARKER));
}

#[tokio::test]
async fn forget_freshness_lookup_failure_sends_no_request() {
    let (db, _, _) = start_agents("talk_forget_lookup", &["alpha"], vec![]);
    page(&db, PAGE, "*", "").await;
    line(&db, PAGE, "agent", "Rowan grows olives.").await;
    let (m, core) = run(&db, rs! { says("Ready.") });
    say_ok(&core, "Hello.").await;
    assert!(sys(&m.requests()[0]).contains("Rowan grows olives."));
    owner(&db)
        .await
        .batch_execute("REVOKE SELECT ON memory.lines FROM lina_app")
        .await
        .unwrap();
    say(&core, "Continue.").await;
    let state: String = db_one(
        &db,
        "SELECT state FROM talk.turns ORDER BY seq DESC LIMIT 1",
    )
    .await;
    assert_eq!(state, "failed");
    assert_eq!(m.requests().len(), 1);
}

#[tokio::test]
async fn forget_pre_dispatch_briefing_recheck_within_idle_hour() {
    // Shared-phrase line withdrawn within the idle hour forces re-render before dispatch;
    // unchanged prompt stays byte-identical.
    const WITHDRAWN_FACT: &str = "Rowan keeps velvet bees on the west roof.";
    const KEPT_FACT: &str = "Rowan prefers jasmine tea in the morning.";
    const COMPILED: &str = "Rowan lives near the harbor.\n\n## Preferences\nQuiet mornings.";
    const NEW_FACT: &str = "Rowan grows mint.";
    const MARKED_FILE: &str = "people/rowan-vale";

    let (db, m, core) = start_alpha(
        "talk_forget_briefing_fresh",
        rs! { says("Hello."), Reply::Cut, says("Still here."), says("Updated."), says("Removed."), says("Cleared.") },
    );
    let own = owner(&db).await;
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, path, type, title, compiled_truth, content_sha256, marked_person, compiled_at)
         VALUES ($1, '*', 'people/rowan-vale.md', 'person', 'Rowan', $2, 'sha1', 'owner', '2026-11-20 12:00+00')",
        &[&MARKED_FILE, &COMPILED],
    )
    .await;
    page(&db, PAGE, "*", "").await;
    let withdrawn_id = line(&db, PAGE, "agent", WITHDRAWN_FACT).await;
    let kept_id = line(&db, PAGE, "agent", KEPT_FACT).await;

    // Turn 1: initial briefing contains both lines and compiled text.
    say(&core, "hi").await;
    let first = sys(m.requests().last().unwrap()).to_owned();
    has! { &first; WITHDRAWN_FACT, KEPT_FACT, COMPILED };

    let added = line(&db, PAGE, "agent", NEW_FACT).await;
    say_ok(&core, "same prompt?").await;
    let sent = m.requests();
    assert_eq!(sent.len(), 3);
    for request in &sent[1..] {
        assert_eq!(
            sys(request),
            first,
            "both attempts must keep the frozen briefing"
        );
    }

    // Withdraw one line within the idle hour -> pre-dispatch briefing::fresh returns false and re-renders.
    own.execute(
        "UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'forgotten' WHERE line_id = $1",
        &[&withdrawn_id],
    )
    .await
    .unwrap();
    say(&core, "after line withdrawn").await;
    let third = sys(m.requests().last().unwrap()).to_owned();
    lacks! { &third; WITHDRAWN_FACT };
    has! { &third; KEPT_FACT, COMPILED, NEW_FACT };

    // Verify prompt-read receipts on this latest turn only include kept_id, not withdrawn_id.
    let read_withdrawn: i64 = q1(
        &db,
        "SELECT count(*) FROM memory.reads WHERE line_id = $1
         AND turn_id = (SELECT turn_id FROM talk.turns WHERE agent_id = 'alpha' ORDER BY seq DESC LIMIT 1)",
        &[&withdrawn_id],
    )
    .await;
    let read_kept: i64 = q1(
        &db,
        "SELECT count(*) FROM memory.reads WHERE line_id = $1
         AND turn_id = (SELECT turn_id FROM talk.turns WHERE agent_id = 'alpha' ORDER BY seq DESC LIMIT 1)",
        &[&kept_id],
    )
    .await;
    assert_eq!(
        read_withdrawn, 0,
        "withdrawn line must not get a prompt-read receipt"
    );
    assert!(read_kept >= 1, "kept line should get a prompt-read receipt");

    own.execute("DELETE FROM memory.lines WHERE line_id = $1", &[&added])
        .await
        .unwrap();
    say_ok(&core, "after deletion").await;
    let removed = sys(m.requests().last().unwrap()).to_owned();
    lacks! { &removed; NEW_FACT, WITHDRAWN_FACT };
    has! { &removed; KEPT_FACT, COMPILED };

    // Compiled-text-only change within the idle hour -> pre-dispatch briefing::fresh returns false and re-renders.
    own.execute(
        "UPDATE memory.pages SET compiled_truth = '' WHERE slug = $1",
        &[&MARKED_FILE],
    )
    .await
    .unwrap();
    say(&core, "after compiled cleared").await;
    let fourth = sys(m.requests().last().unwrap()).to_owned();
    lacks! { &fourth; COMPILED, WITHDRAWN_FACT };
    has! { &fourth; KEPT_FACT };
}

fn paired_tool_result<'a>(req: &'a Request, call_id: &str) -> &'a Value {
    let msgs = req.body["messages"].as_array().unwrap();
    let call_pos = msgs
        .iter()
        .position(|m| {
            m["role"] == "assistant"
                && m["tool_calls"]
                    .as_array()
                    .is_some_and(|cs| cs.iter().any(|c| c["id"] == call_id))
        })
        .unwrap_or_else(|| panic!("missing tool call {call_id} in {msgs:?}"));
    msgs.iter()
        .skip(call_pos + 1)
        .take_while(|m| m["role"] == "tool")
        .find(|m| m["tool_call_id"] == call_id)
        .unwrap_or_else(|| panic!("tool result for {call_id} not paired after call in {msgs:?}"))
}

async fn insert_source_span(
    db: &Database,
    agent: &str,
    turn: uuid::Uuid,
    msg: i64,
    origin: &str,
    body: &str,
    (start, end): (i32, i32),
) -> (i64, i64) {
    let source: i64 = q1(
        db,
        "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
         VALUES ($1, $2, $3, 'web_page', $4, encode(sha256(convert_to($5, 'UTF8')), 'hex'), octet_length($5), $5)
         RETURNING source_id",
        &[&agent, &turn, &msg, &origin, &body],
    )
    .await;
    let span: i64 = q1(
        db,
        "INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
         SELECT source_id, agent_id, $2, $3,
             encode(sha256(convert_to(substr(body, $2 + 1, $3 - $2), 'UTF8')), 'hex')
         FROM memory.sources WHERE source_id = $1 RETURNING span_id",
        &[&source, &start, &end],
    )
    .await;
    (source, span)
}

#[tokio::test]
async fn forget_line_redacts_earlier_search_result_and_survives_restart() {
    const FACT_GONE: &str = "Rowan keeps cerulean glass buoys in the boathouse.";
    const FACT_KEPT: &str = "Rowan keeps brass lanterns in the boathouse.";
    let (db, _, _) = start_agents(
        "talk_forget_search_line",
        &["alpha", "beta", "gamma"],
        vec![],
    );
    page(&db, PAGE, "*", "").await;
    let (_f, core) = run(&db, rs! { says("Noted.") });
    // Keep the person's original message in gamma so alpha's and beta's whole request bodies only see FACT_GONE via search.
    done(&post(&core, "gamma", &format!("Remember: {FACT_GONE}")).await);
    drop(core);

    let owner_row = qrow(
        &db,
        "SELECT message_id, content FROM talk.messages WHERE agent_id = 'gamma' AND speaker = 'owner' ORDER BY message_id LIMIT 1",
        &[],
    )
    .await;
    let owner_msg: i64 = owner_row.get(0);
    let gone_id = line(&db, PAGE, "agent", FACT_GONE).await;
    let kept_id = line(&db, PAGE, "agent", FACT_KEPT).await;
    db_exec(
        &db,
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, '*')",
        &[&gone_id, &owner_msg],
    )
    .await;
    let gone_ref = format!("line:{gone_id}");
    let kept_ref = format!("line:{kept_id}");

    // 1. Both alpha and beta find the shared line via search (alpha sees two hits in one result).
    let r = rs! {
        rcall!("call_search_alpha", search {"query": "boathouse"}), says("Found both."),
        rcall!("call_search_beta", search {"query": "boathouse"}), says("Found both."),
        rcall!("call_forget_alpha", forget {"refs": [&gone_ref]}), says("Forgotten."),
    };
    let (m, core) = run(&db, r);
    say_ok(&core, "Search for boathouse.").await;
    let b_frames = post(&core, "beta", "Search for boathouse.").await;
    done(&b_frames);

    let sent_before = m.requests();
    let found_alpha = result_of(&sent_before[1].body, "call_search_alpha");
    has! { &found_alpha.to_string(); FACT_GONE, FACT_KEPT };
    let found_beta = result_of(&sent_before[3].body, "call_search_beta");
    has! { &found_beta.to_string(); FACT_GONE, FACT_KEPT };

    // Snapshot alpha's and beta's pre-forget journals to simulate stale journal copies on restart.
    let c = owner(&db).await;
    c.batch_execute("CREATE TEMP TABLE old_journal AS SELECT * FROM talk.session_lines")
        .await
        .unwrap();

    // 2. Alpha forgets line:<gone_id>; the very next request lacks FACT_GONE, keeps pairing and FACT_KEPT.
    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let sent_after = m.requests();
    let forget_res = result_of(&sent_after[5].body, "call_forget_alpha");
    assert_eq!(forget_res["forgotten"], json!([gone_ref]));
    let next_body = sent_after[5].body.to_string();
    lacks! { &next_body; FACT_GONE };
    has! { &next_body; FACT_KEPT };
    let paired = paired_tool_result(&sent_after[5], "call_search_alpha");
    let parsed: Value = serde_json::from_str(vs(paired, "content")).unwrap();
    let hits = parsed["hits"].as_array().unwrap();
    let gone_hit = hits.iter().find(|h| h["ref"] == gone_ref).unwrap();
    let kept_hit = hits.iter().find(|h| h["ref"] == kept_ref).unwrap();
    assert_eq!(gone_hit["excerpt"], "This item was forgotten.");
    assert_eq!(kept_hit["excerpt"], FACT_KEPT);
    drop(core);

    // 3. Restart both alpha and beta with the pre-forget journal restored.
    c.batch_execute(
        "DELETE FROM talk.session_lines; INSERT INTO talk.session_lines SELECT * FROM old_journal;",
    )
    .await
    .unwrap();
    let (after, core) = run(&db, rs! { says("Alpha resumed."), says("Beta resumed.") });
    say_ok(&core, "Resume alpha.").await;
    done(&post(&core, "beta", "Resume beta.").await);

    let alpha_restart = after.requests()[0].body.to_string();
    lacks! { &alpha_restart; FACT_GONE };
    has! { &alpha_restart; FACT_KEPT };
    let _ = paired_tool_result(&after.requests()[0], "call_search_alpha");

    let after_reqs = after.requests();
    let beta_restart = after_reqs[1].body.to_string();
    lacks! { &beta_restart; FACT_GONE };
    has! { &beta_restart; FACT_KEPT };
    let beta_paired = paired_tool_result(&after_reqs[1], "call_search_beta");
    let beta_parsed: Value = serde_json::from_str(vs(beta_paired, "content")).unwrap();
    let beta_hits = beta_parsed["hits"].as_array().unwrap();
    assert_eq!(
        beta_hits.iter().find(|h| h["ref"] == gone_ref).unwrap()["excerpt"],
        "This item was forgotten."
    );
    assert_eq!(
        beta_hits.iter().find(|h| h["ref"] == kept_ref).unwrap()["excerpt"],
        FACT_KEPT
    );

    // 4. The person's own message that first said FACT_GONE is unchanged.
    let owner_after = qrow(
        &db,
        "SELECT content, forgotten_at IS NULL FROM talk.messages WHERE message_id = $1",
        &[&owner_msg],
    )
    .await;
    assert!(owner_after.get::<_, bool>(1));
    assert!(owner_after.get::<_, String>(0).contains(FACT_GONE));
}

#[tokio::test]
async fn forget_source_span_and_page_redact_search_and_open_results() {
    // 1. Source: forgets its span and citing external line while keeping another hit and pairing intact.
    {
        const SRC_BODY: &str = "Harbor ledger: velvet kelp drying crates sit on pier nine.";
        const OTHER_FACT: &str = "Harbor ledger: cedar rope coils sit on pier two.";
        let (db, _, _) = start_agents("talk_forget_search_source", &["alpha"], vec![]);
        page(&db, PAGE, "*", "").await;
        let (_f, core) = run(&db, rs! { says("Kept.") });
        say_ok(&core, "Save the harbor ledger.").await;
        drop(core);

        let row = qrow(
            &db,
            "SELECT turn_id, message_id FROM talk.messages WHERE speaker = 'owner' ORDER BY message_id LIMIT 1",
            &[],
        )
        .await;
        let (turn, msg): (uuid::Uuid, i64) = (row.get(0), row.get(1));
        let (src_id, span_id) = insert_source_span(
            &db,
            "alpha",
            turn,
            msg,
            "https://example.org/ledger",
            SRC_BODY,
            (15, SRC_BODY.len() as i32),
        )
        .await;
        let ext_line = line(
            &db,
            PAGE,
            "external",
            "velvet kelp drying crates sit on pier nine.",
        )
        .await;
        db_exec(
            &db,
            "INSERT INTO memory.line_sources (line_id, message_id, span_id, agent_id) VALUES ($1, $2, $3, '*')",
            &[&ext_line, &msg, &span_id],
        )
        .await;
        let _other_line = line(&db, PAGE, "agent", OTHER_FACT).await;
        let src_ref = format!("source:{src_id}");
        let span_ref = format!("span:{span_id}");

        let (m, core) = run(
            &db,
            rs! {
                rcall!("call_search_src", search {"query": "harbor kelp pier"}),
                rcall!("call_open_span", open {"ref": &span_ref}),
                says("Found."),
                rcall!("call_forget_src", forget {"refs": [&src_ref]}),
                says("Forgotten."),
            },
        );
        say_ok(&core, "Look up harbor kelp.").await;
        say_ok(&core, &format!("Forget {src_ref}.")).await;
        let next = m.requests().last().unwrap().clone();
        lacks! { &next.body.to_string(); "velvet kelp drying crates" };
        has! { &next.body.to_string(); OTHER_FACT, "This item was forgotten." };
        let src_search = paired_tool_result(&next, "call_search_src");
        has! { vs(src_search, "content"); "This item was forgotten.", OTHER_FACT };
        let src_open = paired_tool_result(&next, "call_open_span");
        has! { vs(src_open, "content"); "This item was forgotten." };
        drop(core);

        let (after, core) = run(&db, rs! { says("Ready.") });
        say_ok(&core, "Resume.").await;
        lacks! { &after.requests()[0].body.to_string(); "velvet kelp drying crates" };
        has! { &after.requests()[0].body.to_string(); OTHER_FACT };
    }

    // 2. Span: forgets only the targeted span and its citing external line; sibling span stays in same <external-data>.
    {
        const SRC_BODY: &str = "amber moss grows on ridge one; silver fern grows on ridge two";
        let (db, _, _) = start_agents("talk_forget_search_span", &["alpha"], vec![]);
        page(&db, PAGE, "*", "").await;
        let (_f, core) = run(&db, rs! { says("Kept.") });
        say_ok(&core, "Save the ridge survey.").await;
        drop(core);

        let row = qrow(
            &db,
            "SELECT turn_id, message_id FROM talk.messages WHERE speaker = 'owner' ORDER BY message_id LIMIT 1",
            &[],
        )
        .await;
        let (turn, msg): (uuid::Uuid, i64) = (row.get(0), row.get(1));
        let (_src, span_gone) = insert_source_span(
            &db,
            "alpha",
            turn,
            msg,
            "https://example.org/ridge",
            SRC_BODY,
            (0, 29),
        )
        .await;
        let span_kept: i64 = q1(
            &db,
            "INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
             SELECT sp.source_id, sp.agent_id, 31, 61,
                 encode(sha256(convert_to(substr(s.body, 32, 30), 'UTF8')), 'hex')
             FROM memory.spans AS sp JOIN memory.sources AS s USING (source_id)
             WHERE sp.span_id = $1 RETURNING span_id",
            &[&span_gone],
        )
        .await;
        let gone_line = line(&db, PAGE, "external", "amber moss grows on ridge one").await;
        let kept_line = line(&db, PAGE, "external", "silver fern grows on ridge two").await;
        db_exec(
            &db,
            "INSERT INTO memory.line_sources (line_id, message_id, span_id, agent_id) VALUES ($1, $2, $3, '*')",
            &[&gone_line, &msg, &span_gone],
        )
        .await;
        db_exec(
            &db,
            "INSERT INTO memory.line_sources (line_id, message_id, span_id, agent_id) VALUES ($1, $2, $3, '*')",
            &[&kept_line, &msg, &span_kept],
        )
        .await;
        let span_ref = format!("span:{span_gone}");

        let (m, core) = run(
            &db,
            rs! {
                rcall!("call_search_span", search {"query": "ridge"}),
                says("Found."),
                rcall!("call_forget_span", forget {"refs": [&span_ref]}),
                says("Forgotten."),
            },
        );
        say_ok(&core, "Search ridges.").await;
        say_ok(&core, &format!("Forget {span_ref}.")).await;
        let next = m.requests().last().unwrap().clone();
        lacks! { &next.body.to_string(); "amber moss grows on ridge one" };
        has! { &next.body.to_string(); "silver fern grows on ridge two" };
        let span_search = paired_tool_result(&next, "call_search_span");
        has! { vs(span_search, "content"); "This item was forgotten.", "silver fern grows on ridge two" };
        drop(core);

        let (after, core) = run(&db, rs! { says("Ready.") });
        say_ok(&core, "Resume.").await;
        lacks! { &after.requests()[0].body.to_string(); "amber moss grows on ridge one" };
        has! { &after.requests()[0].body.to_string(); "silver fern grows on ridge two" };
    }

    // 3. Page: forgets the page and its lines while keeping another page hit intact.
    {
        const GONE_TEXT: &str = "cobalt lighthouse beam flashes three times.";
        const KEPT_TEXT: &str = "vermilion beacon flashes twice.";
        let (db, _, _) = start_agents("talk_forget_search_page", &["alpha"], vec![]);
        db_exec(
            &db,
            "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
             VALUES ('topic-gone', '*', 'concept', 'Coast Gone', $1),
                    ('topic-kept', '*', 'concept', 'Coast Kept', $2)",
            &[&GONE_TEXT, &KEPT_TEXT],
        )
        .await;
        let _gone_line = line(&db, "topic-gone", "agent", GONE_TEXT).await;
        let _kept_line = line(&db, "topic-kept", "agent", KEPT_TEXT).await;

        let (m, core) = run(
            &db,
            rs! {
                rcall!("call_search_page", search {"query": "flashes"}),
                rcall!("call_open_page", open {"ref": "page:topic-gone"}),
                says("Found."),
                rcall!("call_forget_page", forget {"refs": ["page:topic-gone"]}),
                says("Forgotten."),
            },
        );
        say_ok(&core, "Search flashes.").await;
        say_ok(&core, "Forget page:topic-gone.").await;
        let next = m.requests().last().unwrap().clone();
        lacks! { &next.body.to_string(); GONE_TEXT };
        has! { &next.body.to_string(); KEPT_TEXT };
        let page_search = paired_tool_result(&next, "call_search_page");
        has! { vs(page_search, "content"); "This item was forgotten.", KEPT_TEXT };
        let page_open = paired_tool_result(&next, "call_open_page");
        has! { vs(page_open, "content"); "This item was forgotten." };
        drop(core);

        let (after, core) = run(&db, rs! { says("Ready.") });
        say_ok(&core, "Resume.").await;
        lacks! { &after.requests()[0].body.to_string(); GONE_TEXT };
        has! { &after.requests()[0].body.to_string(); KEPT_TEXT };
    }
}

#[tokio::test]
async fn forget_line_withdraws_compaction_summary_carrying_search_result() {
    const FACT_GONE: &str = "Rowan hides saffron jars behind the pantry clock.";
    const FACT_KEPT: &str = "Rowan keeps ginger jars on the top shelf.";
    let db = alpha_db("talk_forget_search_summary");
    db_exec(
        &db,
        "UPDATE world.agents SET context_window = 4000 WHERE agent_id = 'alpha'",
        &[],
    )
    .await;
    page(&db, PAGE, "*", "").await;
    let gone_id = line(&db, PAGE, "agent", FACT_GONE).await;
    let _kept_id = line(&db, PAGE, "agent", FACT_KEPT).await;
    let gone_ref = format!("line:{gone_id}");

    let padding = "filler words for compaction. ".repeat(220);
    let r = rs! {
        rcall!("call_search_sum", search {"query": "jars"}),
        Reply::Stream(vec![format!("Found jars. {padding}")], Some(json!({"prompt_tokens": 500}))),
        Reply::Stream(vec!["Second reply.".into()], Some(json!({"prompt_tokens": 3500}))),
        says(&format!("Earlier search quoted: {FACT_GONE} and {FACT_KEPT}")),
        Reply::Stream(vec!["Third reply.".into()], Some(json!({"prompt_tokens": 500}))),
        rcall!("call_forget_sum", forget {"refs": [&gone_ref]}),
        says("Forgotten."),
    };
    let (m, core) = run(&db, r);
    say_ok(&core, "Find jars.").await;
    say_ok(&core, "Second turn.").await;
    say_ok(&core, "Third turn.").await;
    assert!(db_cnt(&db, "memory.summaries").await >= 1);

    let c = owner(&db).await;
    c.batch_execute("CREATE TEMP TABLE old_journal AS SELECT * FROM talk.session_lines")
        .await
        .unwrap();

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    assert_eq!(db_cnt(&db, "memory.summaries").await, 0);
    let next = m.requests().last().unwrap().clone();
    lacks! { &next.body.to_string(); FACT_GONE };
    has! { &next.body.to_string(); FACT_KEPT };
    drop(core);

    c.batch_execute(
        "DELETE FROM talk.session_lines;
        INSERT INTO talk.session_lines SELECT * FROM old_journal;
        UPDATE world.agents SET context_window = 100000 WHERE agent_id = 'alpha'",
    )
    .await
    .unwrap();
    let (after, core) = run(&db, rs! { says("Ready.") });
    say_ok(&core, "Resume.").await;
    let body = after.requests()[0].body.to_string();
    lacks! { &body; FACT_GONE };
    has! { &body; FACT_KEPT };
}

#[tokio::test]
async fn forget_line_in_same_turn_as_search_and_open_page_keeps_other_entries() {
    const GONE: &str = "Rowan keeps turquoise compasses in the attic.";
    const KEPT: &str = "Rowan keeps pewter astrolabes in the attic.";
    let db = alpha_db("talk_forget_same_turn");
    page(&db, PAGE, "*", "").await;
    let gone_id = line(&db, PAGE, "agent", GONE).await;
    let kept_id = line(&db, PAGE, "agent", KEPT).await;
    let gone_ref = format!("line:{gone_id}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_search_same", search {"query": "attic"}),
            rcall!("call_open_same_page", open {"ref": "page:person:owner"}),
            rcall!("call_forget_same", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let sent = m.requests();
    let after_forget = sent.last().unwrap();
    let body = after_forget.body.to_string();
    lacks! { &body; GONE };
    has! { &body; KEPT };
    let search_res = paired_tool_result(after_forget, "call_search_same");
    has! { vs(search_res, "content"); "This item was forgotten.", KEPT };
    let page_res = paired_tool_result(after_forget, "call_open_same_page");
    has! {
        vs(page_res, "content");
        &format!("[{gone_ref}] This item was forgotten."),
        &format!("[line:{kept_id}]"),
        KEPT
    };
}

#[tokio::test]
async fn forget_line_redacts_paginated_open_page_continuation_starting_mid_line() {
    const FACT_TAIL: &str = "Rowan keeps obsidian compasses in the vault.";
    const FACT_KEPT: &str = "Rowan keeps copper sundials in the garden.";
    let db = alpha_db("talk_forget_page_slice");
    page(&db, PAGE, "*", "").await;
    // Exceed open's 8000-char page window so at=8000 starts mid-line without its [line:<id>] header.
    let long_fact = format!("{} {FACT_TAIL}", "long note padding ".repeat(450));
    let gone_id = line(&db, PAGE, "agent", &long_fact).await;
    let kept_id = line(&db, PAGE, "agent", FACT_KEPT).await;
    let gone_ref = format!("line:{gone_id}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_page_p0", open {"ref": "page:person:owner"}),
            rcall!("call_open_page_p1", open {"ref": "page:person:owner", "at": 8000}),
            says("Read both pages."),
            rcall!("call_forget_slice", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Read my person page.").await;
    let before = m.requests();
    let p1_before = vs(
        paired_tool_result(&before[2], "call_open_page_p1"),
        "content",
    );
    let p1_before_parsed: Value = serde_json::from_str(p1_before).unwrap();
    // open repeats the originating [line:<id>] header on mid-line continuation slices.
    assert!(
        vs(&p1_before_parsed, "text").starts_with(&format!("[{gone_ref}] ")),
        "expected repeated line header on continuation slice: {p1_before_parsed}"
    );
    has! { p1_before; FACT_TAIL, FACT_KEPT };

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let after_forget = m.requests().last().unwrap().clone();
    lacks! { &after_forget.body.to_string(); FACT_TAIL };
    has! { &after_forget.body.to_string(); FACT_KEPT };
    let p1_after = vs(
        paired_tool_result(&after_forget, "call_open_page_p1"),
        "content",
    );
    has! {
        p1_after;
        &format!("[{gone_ref}] This item was forgotten."),
        &format!("[line:{kept_id}]"),
        FACT_KEPT
    };
    drop(core);

    let (restarted, core) = run(&db, rs! { says("Ready.") });
    say_ok(&core, "Resume.").await;
    let restart_reqs = restarted.requests();
    lacks! { &restart_reqs[0].body.to_string(); FACT_TAIL };
    has! { &restart_reqs[0].body.to_string(); FACT_KEPT };
    let _ = paired_tool_result(&restart_reqs[0], "call_open_page_p1");
}

#[tokio::test]
async fn forget_line_preserves_paginated_open_page_continuation_in_kept_line() {
    const FACT_GONE: &str = "Rowan keeps amber keys behind the stair.";
    const FACT_KEPT_TAIL: &str = "Rowan keeps silver bells beside the gate.";
    let db = alpha_db("talk_forget_kept_slice");
    page(&db, PAGE, "*", "").await;
    // Empty compiled_truth with a short forgotten line followed by a long kept line so at=8000 lands inside the kept line.
    let gone_id = line(&db, PAGE, "agent", FACT_GONE).await;
    let long_kept = format!("{} {FACT_KEPT_TAIL}", "kept note padding ".repeat(450));
    let kept_id = line(&db, PAGE, "agent", &long_kept).await;
    let gone_ref = format!("line:{gone_id}");
    let kept_ref = format!("line:{kept_id}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_kept_p0", open {"ref": "page:person:owner"}),
            rcall!("call_open_kept_p1", open {"ref": "page:person:owner", "at": 8000}),
            says("Read both pages."),
            rcall!("call_forget_other", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Read my person page.").await;
    let before = m.requests();
    let p1_before: Value = serde_json::from_str(vs(
        paired_tool_result(&before[2], "call_open_kept_p1"),
        "content",
    ))
    .unwrap();
    assert!(
        vs(&p1_before, "text").starts_with(&format!("[{kept_ref}] ")),
        "expected kept line header on continuation slice: {p1_before}"
    );
    has! { vs(&p1_before, "text"); FACT_KEPT_TAIL };

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let after_forget = m.requests().last().unwrap().clone();
    lacks! { &after_forget.body.to_string(); FACT_GONE };
    has! { &after_forget.body.to_string(); FACT_KEPT_TAIL };
    let p0_after = vs(
        paired_tool_result(&after_forget, "call_open_kept_p0"),
        "content",
    );
    has! { p0_after; &format!("[{gone_ref}] This item was forgotten."), &kept_ref };
    let p1_after = vs(
        paired_tool_result(&after_forget, "call_open_kept_p1"),
        "content",
    );
    lacks! { p1_after; "This item was forgotten." };
    has! { p1_after; FACT_KEPT_TAIL };
}

#[tokio::test]
async fn forget_line_distinguishes_legacy_unheaded_page_slices_by_originating_entry() {
    const FACT_GONE_TAIL: &str = "Rowan keeps jet talismans inside the well.";
    const FACT_KEPT_TAIL: &str = "Rowan keeps ivory whistles near the loft.";
    let db = alpha_db("talk_forget_legacy_slice");
    page(&db, PAGE, "*", "").await;
    let gone_id = line(
        &db,
        PAGE,
        "agent",
        &format!("{} {FACT_GONE_TAIL}", "gone pad ".repeat(900)),
    )
    .await;
    let kept_id = line(
        &db,
        PAGE,
        "agent",
        &format!("{} {FACT_KEPT_TAIL}", "kept pad ".repeat(900)),
    )
    .await;
    let gone_ref = format!("line:{gone_id}");

    // Seed an earlier conversation turn carrying two pre-upgrade unheaded continuation slices.
    let c = owner(&db).await;
    let conv_id = uuid::Uuid::new_v4();
    let turn_id = uuid::Uuid::new_v4();
    c.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'app', 'sys')",
        &[&conv_id],
    )
    .await
    .unwrap();
    c.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'medium')",
        &[&turn_id, &conv_id],
    )
    .await
    .unwrap();
    let legacy_gone = json!({
        "ref": "page:person:owner", "kind": "page", "title": "owner",
        "text": format!("e pad  {FACT_GONE_TAIL}\n[line:{kept_id}] 2026-11-20 agent kept"), "next": null
    })
    .to_string();
    let legacy_kept = json!({
        "ref": "page:person:owner", "kind": "page", "title": "owner",
        "text": format!("t pad {FACT_KEPT_TAIL}"), "next": null
    })
    .to_string();
    for (idx, (call_id, content)) in [("legacy_gone", legacy_gone), ("legacy_kept", legacy_kept)]
        .into_iter()
        .enumerate()
    {
        c.execute(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, scope, content, content_sha256, ts, tool_call_id, tool_name)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'tool', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now(), $5, 'open')",
            &[&format!("agent:alpha:legacy:{idx}"), &conv_id.to_string(), &turn_id, &content, &call_id],
        )
        .await
        .unwrap();
    }

    let (_, core) = run(
        &db,
        rs! { rcall!("call_forget_legacy", forget {"refs": [&gone_ref]}), says("Forgotten.") },
    );
    say_ok(&core, &format!("Forget {gone_ref}.")).await;

    let gone_after: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'legacy_gone'",
        &[],
    )
    .await;
    lacks! { &gone_after; FACT_GONE_TAIL };
    has! { &gone_after; "This item was forgotten.", &format!("[line:{kept_id}]") };

    let kept_after: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'legacy_kept'",
        &[],
    )
    .await;
    has! { &kept_after; FACT_KEPT_TAIL };
    lacks! { &kept_after; "This item was forgotten." };
}

#[tokio::test]
async fn forget_line_redacts_earlier_compiled_results_after_stale_compiled() {
    const FACT_GONE: &str = "Rowan stores vermilion wax seals in the desk.";
    const FACT_KEPT: &str = "Rowan stores green ink bottles on the ledge.";
    let db = alpha_db("talk_forget_stale_compiled");
    page(&db, PAGE, "*", FACT_GONE).await;
    let gone_id = line(&db, PAGE, "agent", FACT_GONE).await;
    let kept_id = line(&db, PAGE, "agent", FACT_KEPT).await;
    let gone_ref = format!("line:{gone_id}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_search_compiled", search {"query": "vermilion seals"}),
            rcall!("call_open_compiled", open {"ref": "page:person:owner"}),
            says("Found compiled page."),
            rcall!("call_forget_compiled", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Find the wax seals.").await;
    // Simulate a normal line update clearing compiled_truth before forget runs.
    db_exec(&db, "SELECT memory.stale_compiled($1)", &[&PAGE]).await;
    say_ok(&core, &format!("Forget {gone_ref}.")).await;

    let after_forget = m.requests().last().unwrap().clone();
    lacks! { &after_forget.body.to_string(); FACT_GONE };
    has! { &after_forget.body.to_string(); FACT_KEPT };
    let search_after = vs(
        paired_tool_result(&after_forget, "call_search_compiled"),
        "content",
    );
    let search_json: Value = serde_json::from_str(search_after).unwrap();
    let page_hit = search_json["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["ref"] == "page:person:owner")
        .unwrap();
    assert_eq!(page_hit["excerpt"], "This item was forgotten.");
    let open_after = vs(
        paired_tool_result(&after_forget, "call_open_compiled"),
        "content",
    );
    lacks! { open_after; FACT_GONE };
    has! { open_after; "This item was forgotten.", &format!("[line:{kept_id}]"), FACT_KEPT };
    drop(core);

    let (restarted, core) = run(&db, rs! { says("Ready.") });
    say_ok(&core, "Resume.").await;
    let body = restarted.requests()[0].body.to_string();
    lacks! { &body; FACT_GONE };
    has! { &body; FACT_KEPT };
}

#[tokio::test]
async fn forget_line_redacts_earlier_compiled_results_after_replacement() {
    const FACT_GONE: &str = "Rowan stores indigo inkhorns in the study.";
    const FACT_NEW: &str = "Rowan stores copper nibs in the study.";
    const FACT_KEPT: &str = "Rowan stores birch blotters on the shelf.";
    let db = alpha_db("talk_forget_replaced_line_compiled");
    page(&db, PAGE, "*", FACT_GONE).await;
    let gone_id = line(&db, PAGE, "agent", FACT_GONE).await;
    let kept_id = line(&db, PAGE, "agent", FACT_KEPT).await;
    let gone_ref = format!("line:{gone_id}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_search_repl", search {"query": "indigo inkhorns"}),
            rcall!("call_open_repl", open {"ref": "page:person:owner"}),
            says("Found compiled page."),
            rcall!("call_forget_repl", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Find the inkhorns.").await;
    // Replace the line through memory.write_line (state='replaced', calls stale_compiled).
    let src_msg_id: i64 = db_one(
        &db,
        "SELECT message_id FROM talk.messages WHERE role = 'user' AND content LIKE '%Find the inkhorns%'",
    )
    .await;
    let c = owner(&db).await;
    c.batch_execute("BEGIN; SELECT set_config('lina.agent_id', 'alpha', true);")
        .await
        .unwrap();
    let (write_outcome, _new_id): (String, i64) = {
        let row = c
            .query_one(
                "SELECT outcome, line_id FROM memory.write_line($1, NULL, '2026-11-21', $2, ARRAY[$3::bigint], NULL, '{}', 'used', $4, NULL)",
                &[&PAGE, &FACT_NEW, &src_msg_id, &gone_id],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    c.batch_execute("COMMIT").await.unwrap();
    assert_eq!(write_outcome, "added");
    let state: String = q1(
        &db,
        "SELECT state FROM memory.lines WHERE line_id = $1",
        &[&gone_id],
    )
    .await;
    assert_eq!(state, "replaced");

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let after_forget = m.requests().last().unwrap().clone();
    lacks! { &after_forget.body.to_string(); FACT_GONE };
    has! { &after_forget.body.to_string(); FACT_KEPT };
    let search_after = vs(
        paired_tool_result(&after_forget, "call_search_repl"),
        "content",
    );
    let search_json: Value = serde_json::from_str(search_after).unwrap();
    let page_hit = search_json["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["ref"] == "page:person:owner")
        .unwrap();
    assert_eq!(page_hit["excerpt"], "This item was forgotten.");
    let open_after = vs(
        paired_tool_result(&after_forget, "call_open_repl"),
        "content",
    );
    lacks! { open_after; FACT_GONE };
    has! { open_after; "This item was forgotten.", &format!("[line:{kept_id}]"), FACT_KEPT };
    drop(core);

    let (restarted, core) = run(&db, rs! { says("Ready.") });
    say_ok(&core, "Resume.").await;
    let body = restarted.requests()[0].body.to_string();
    lacks! { &body; FACT_GONE };
    has! { &body; FACT_KEPT };
}

#[tokio::test]
async fn forget_line_selectively_redacts_externally_wrapped_open_tool_message() {
    const PLAIN_GONE: &str = "Rowan keeps coral marbles in the tin.";
    const PLAIN_KEPT: &str = "Rowan keeps jade buttons in the tin.";
    const EXT_GONE: &str = "Rowan keeps quartz dice in the tin.";
    const EXT_KEPT: &str = "Rowan keeps slate tiles in the tin.";
    let db = alpha_db("talk_forget_open_tool_msg");
    page(&db, PAGE, "*", "").await;
    let plain_gone_id = line(&db, PAGE, "agent", PLAIN_GONE).await;
    let plain_kept_id = line(&db, PAGE, "agent", PLAIN_KEPT).await;
    let ext_gone_id = line(&db, PAGE, "external", EXT_GONE).await;
    let ext_kept_id = line(&db, PAGE, "external", EXT_KEPT).await;
    let plain_gone_ref = format!("line:{plain_gone_id}");
    let ext_gone_ref = format!("line:{ext_gone_id}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_search_mix", search {"query": "tin"}),
            says("Found mix."),
        },
    );
    say_ok(&core, "Search the tin.").await;
    let search_uid: String = db_one(
        &db,
        "SELECT uid FROM talk.messages WHERE role = 'tool' AND tool_name = 'search' ORDER BY message_id DESC LIMIT 1",
    )
    .await;
    drop(core);
    let _ = m;
    let open_ref = format!("msg:{search_uid}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_tool_msg", open {"ref": &open_ref}),
            says("Opened tool message."),
            rcall!("call_forget_mix", forget {"refs": [&plain_gone_ref, &ext_gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Open the search result.").await;
    let before = m.requests();
    let opened_before: Value = serde_json::from_str(vs(
        paired_tool_result(&before[1], "call_open_tool_msg"),
        "content",
    ))
    .unwrap();
    assert!(opened_before.get("text").is_none());
    let wrapped_before = vs(&opened_before, "external");
    has! { wrapped_before; PLAIN_GONE, PLAIN_KEPT, EXT_GONE, EXT_KEPT };

    say_ok(
        &core,
        &format!("Forget {plain_gone_ref} and {ext_gone_ref}."),
    )
    .await;
    let after_forget = m.requests().last().unwrap().clone();
    lacks! { &after_forget.body.to_string(); PLAIN_GONE, EXT_GONE };
    has! { &after_forget.body.to_string(); PLAIN_KEPT, EXT_KEPT };
    let opened_after: Value = serde_json::from_str(vs(
        paired_tool_result(&after_forget, "call_open_tool_msg"),
        "content",
    ))
    .unwrap();
    let wrapped_after = vs(&opened_after, "external");
    has! {
        wrapped_after;
        "This item was forgotten.",
        PLAIN_KEPT,
        EXT_KEPT,
        &format!("line:{plain_kept_id}"),
        &format!("line:{ext_kept_id}"),
        "&lt;external-data>"
    };
    lacks! { wrapped_after; PLAIN_GONE, EXT_GONE };
}

#[tokio::test]
async fn forget_line_preserves_kept_hit_through_three_nested_open_tool_messages() {
    const FACT_GONE: &str = "Rowan hides opal pins in the box.";
    const FACT_KEPT: &str = "Rowan keeps brass pins in the box.";
    let db = alpha_db("talk_forget_nested_open_3");
    page(&db, PAGE, "*", "").await;
    let gone_id = line(&db, PAGE, "agent", FACT_GONE).await;
    let kept_id = line(&db, PAGE, "agent", FACT_KEPT).await;
    let gone_ref = format!("line:{gone_id}");

    // Produce search -> open1 -> open2 -> open3 chain so redaction must unwrap 3 nested envelopes.
    let (_, core) = run(
        &db,
        rs! { rcall!("call_search_nest", search {"query": "pins"}), says("Searched.") },
    );
    say_ok(&core, "Search pins.").await;
    drop(core);

    let mut prev_ref = format!(
        "msg:{}",
        db_one::<String>(
            &db,
            "SELECT uid FROM talk.messages WHERE role = 'tool' AND tool_name = 'search' ORDER BY message_id DESC LIMIT 1",
        )
        .await
    );
    for step in 1..=3 {
        let call_id = format!("call_open_nest_{step}");
        let (_, core) = run(
            &db,
            rs! { rcall!(&call_id, open {"ref": &prev_ref}), says("Opened.") },
        );
        say_ok(&core, &format!("Open step {step}.")).await;
        drop(core);
        prev_ref = format!(
            "msg:{}",
            db_one::<String>(
                &db,
                "SELECT uid FROM talk.messages WHERE role = 'tool' AND tool_name = 'open' ORDER BY message_id DESC LIMIT 1",
            )
            .await
        );
    }

    let (_, core) = run(
        &db,
        rs! { rcall!("call_forget_nest", forget {"refs": [&gone_ref]}), says("Forgotten.") },
    );
    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    drop(core);

    for step in 1..=3 {
        let call_id = format!("call_open_nest_{step}");
        let content: String = q1(
            &db,
            "SELECT content FROM talk.messages WHERE tool_call_id = $1",
            &[&call_id],
        )
        .await;
        lacks! { &content; FACT_GONE };
        has! { &content; "This item was forgotten.", FACT_KEPT, &format!("line:{kept_id}") };
    }
}

#[tokio::test]
async fn forget_concurrent_lines_on_different_pages_keep_both_redactions() {
    const FACT_A: &str = "Rowan keeps quasar maps in room A.";
    const FACT_B: &str = "Rowan keeps quasar charts in room B.";
    let (db, _, _) = start_agents("talk_forget_concurrent", &["alpha", "beta"], vec![]);
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-a', '*', 'concept', 'Room A', ''),
                ('page-b', '*', 'concept', 'Room B', '')",
        &[],
    )
    .await;
    let line_a = line(&db, "page-a", "agent", FACT_A).await;
    let line_b = line(&db, "page-b", "agent", FACT_B).await;

    let (_, core) = run(
        &db,
        rs! { rcall!("call_search_conc", search {"query": "quasar"}), says("Found both.") },
    );
    say_ok(&core, "Search quasar.").await;
    drop(core);

    let search_id: i64 = db_one(
        &db,
        "SELECT message_id FROM talk.messages WHERE tool_call_id = 'call_search_conc'",
    )
    .await;
    let before: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE message_id = $1",
        &[&search_id],
    )
    .await;
    has! { &before; FACT_A, FACT_B };

    // Insert running owner forget orders for alpha (line_a) and beta (line_b).
    let setup = owner(&db).await;
    let mut orders = Vec::new();
    for (agent, target) in [("alpha", line_a), ("beta", line_b)] {
        setup
            .execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, $2, 'app', 'sys')
                 ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING",
                &[&uuid::Uuid::new_v4(), &agent],
            )
            .await
            .unwrap();
        let conv_id: uuid::Uuid = setup
            .query_one(
                "SELECT conversation_id FROM talk.conversations WHERE agent_id = $1 AND kind = 'app'",
                &[&agent],
            )
            .await
            .unwrap()
            .get(0);
        let turn_id = uuid::Uuid::new_v4();
        setup
            .execute(
                "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 VALUES ($1, $2, $3, 'running', 'test-model', 'medium')",
                &[&turn_id, &agent, &conv_id],
            )
            .await
            .unwrap();
        let text = format!("Forget line:{target}.");
        let msg_id: i64 = setup
            .query_one(
                "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
                 VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'owner', 'agent', $5, encode(sha256(convert_to($5, 'UTF8')), 'hex'), now())
                 RETURNING message_id",
                &[&format!("owner:{agent}:{target}"), &agent, &conv_id.to_string(), &turn_id, &text],
            )
            .await
            .unwrap()
            .get(0);
        orders.push(msg_id);
    }

    let c1 = owner(&db).await;
    let c2 = owner(&db).await;
    let watcher = owner(&db).await;
    c1.batch_execute(
        "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
    )
    .await
    .unwrap();
    c1.query_one(
        "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
        &[&line_a, &orders[0]],
    )
    .await
    .unwrap();

    let c2_order = orders[1];
    let second = tokio::spawn(async move {
        c2.batch_execute(
            "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'beta', true);",
        )
        .await
        .unwrap();
        let out: String = c2
            .query_one(
                "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
                &[&line_b, &c2_order],
            )
            .await
            .unwrap()
            .get(0);
        c2.batch_execute("COMMIT").await.unwrap();
        out
    });

    // Wait until the second forget blocks on the row lock held by the first forget.
    until("second forget blocked on tool message lock", || async {
        let waiting: i64 = watcher
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE '%forget_line%'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        (waiting >= 1).then_some(())
    })
    .await;

    c1.batch_execute("COMMIT").await.unwrap();
    assert_eq!(second.await.unwrap(), "forgotten");

    let after: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE message_id = $1",
        &[&search_id],
    )
    .await;
    lacks! { &after; FACT_A, FACT_B };
    let parsed: Value = serde_json::from_str(&after).unwrap();
    let hits = parsed["hits"].as_array().unwrap();
    for id in [line_a, line_b] {
        let r = format!("line:{id}");
        assert_eq!(
            hits.iter().find(|h| h["ref"] == r).unwrap()["excerpt"],
            "This item was forgotten."
        );
    }
}

#[tokio::test]
async fn forget_line_preserves_kept_only_slice_of_paginated_large_search_result() {
    const FACT_GONE: &str = "Rowan hides garnet dice inside the clock.";
    const FACT_KEPT_TOP: &str = "Rowan keeps cedar pegs inside the drawer.";
    let db = alpha_db("talk_forget_large_search_slice");
    page(&db, PAGE, "*", "").await;
    // recall.rs caps memory hits at RECORDS=6, so fill past open's 8000-char page boundary with
    // older decision hits (PACK_CHARS=9000) while keeping FACT_GONE and FACT_KEPT_TOP in slice 0.
    let goal_id = uuid::Uuid::new_v4();
    let goal_conv = uuid::Uuid::new_v4();
    let setup = owner(&db).await;
    setup
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'goal', 'sys')",
            &[&goal_conv],
        )
        .await
        .unwrap();
    setup
        .execute(
            "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, changed_at)
             VALUES ($1, 'alpha', $2, 'Archive', 'Keep items', now() - interval '45 days')",
            &[&goal_id, &goal_conv],
        )
        .await
        .unwrap();
    let mut kept_facts = Vec::new();
    for i in 0..28 {
        let fact = format!("Kept archive decision #{i:02} stays intact.");
        let pad = format!("dnote{i:02} ").repeat(45);
        let sentence = format!("detail {fact} {pad}");
        setup
            .execute(
                "INSERT INTO goals.decisions (goal_id, agent, sentence, origin, at)
                 VALUES ($1, 'alpha', $2, 'agent', '2026-11-01'::timestamptz - make_interval(mins => $3))",
                &[&goal_id, &sentence, &i],
            )
            .await
            .unwrap();
        kept_facts.push(fact);
    }
    let kept_pad = "topnote ".repeat(45);
    line(
        &db,
        PAGE,
        "agent",
        &format!("detail {FACT_KEPT_TOP} {kept_pad}"),
    )
    .await;
    let gone_pad = "gonenote ".repeat(45);
    let gone_id = line(
        &db,
        PAGE,
        "agent",
        &format!("detail {FACT_GONE} {gone_pad}"),
    )
    .await;
    let gone_ref = format!("line:{gone_id}");

    let (_, core) = run(
        &db,
        rs! { rcall!("call_search_big", search {"query": "detail", "limit": 50}), says("Found many.") },
    );
    say_ok(&core, "Search details.").await;
    drop(core);

    let search_row = qrow(
        &db,
        "SELECT uid, length(content) FROM talk.messages WHERE tool_call_id = 'call_search_big'",
        &[],
    )
    .await;
    let search_uid: String = search_row.get(0);
    let search_len: i32 = search_row.get(1);
    assert!(
        search_len > 8_000,
        "expected search result > 8000 chars, got {search_len}"
    );
    let open_ref = format!("msg:{search_uid}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_big_0", open {"ref": &open_ref, "at": 0}),
            rcall!("call_open_big_1", open {"ref": &open_ref, "at": 8000}),
            says("Opened both slices."),
            rcall!("call_forget_big", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Open both slices of the search result.").await;
    let before = m.requests();
    let s0_before = vs(paired_tool_result(&before[2], "call_open_big_0"), "content");
    let s1_before = vs(paired_tool_result(&before[2], "call_open_big_1"), "content");
    has! { s0_before; FACT_GONE, FACT_KEPT_TOP };
    lacks! { s1_before; FACT_GONE };
    let s1_kept: Vec<&str> = kept_facts
        .iter()
        .map(String::as_str)
        .filter(|fact| s1_before.contains(fact))
        .collect();
    assert!(
        !s1_kept.is_empty(),
        "expected slice 1 to hold at least one kept fact, got {s1_before}"
    );

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let after_forget = m.requests().last().unwrap().clone();
    lacks! { &after_forget.body.to_string(); FACT_GONE };
    let s0_after = vs(
        paired_tool_result(&after_forget, "call_open_big_0"),
        "content",
    );
    let s1_after = vs(
        paired_tool_result(&after_forget, "call_open_big_1"),
        "content",
    );
    lacks! { s0_after; FACT_GONE };
    has! { s0_after; "This item was forgotten.", FACT_KEPT_TOP };
    assert_eq!(s1_after, s1_before);
}

#[tokio::test]
async fn forget_line_preserves_kept_hit_sharing_suffix_in_paginated_search_slice() {
    const SHARED_END: &str = "The archive inventory stays available for the next review.";
    const GONE_HEAD: &str = "Vault seal 01 rotated.";
    let fact_gone = format!("detail {GONE_HEAD} {SHARED_END}");
    let db = alpha_db("talk_forget_shared_suffix_slice");
    page(&db, PAGE, "*", "").await;

    let goal_id = uuid::Uuid::new_v4();
    let goal_conv = uuid::Uuid::new_v4();
    let setup = owner(&db).await;
    setup
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'goal', 'sys')",
            &[&goal_conv],
        )
        .await
        .unwrap();
    setup
        .execute(
            "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, changed_at)
             VALUES ($1, 'alpha', $2, 'Archive', 'Keep items', now() - interval '45 days')",
            &[&goal_id, &goal_conv],
        )
        .await
        .unwrap();
    // Every kept decision shares SHARED_END so whichever kept hit crosses char 8000 starts slice 1
    // with a suffix matching the forgotten line's ending.
    for i in 0..28 {
        let pad = format!("s{i:02} ").repeat(30);
        let sentence = format!("detail Kept record #{i:02} {pad}{SHARED_END}");
        setup
            .execute(
                "INSERT INTO goals.decisions (goal_id, agent, sentence, origin, at)
                 VALUES ($1, 'alpha', $2, 'agent', '2026-11-01'::timestamptz - make_interval(mins => $3))",
                &[&goal_id, &sentence, &i],
            )
            .await
            .unwrap();
    }
    let gone_id = line(&db, PAGE, "agent", &fact_gone).await;
    let gone_ref = format!("line:{gone_id}");

    let (_, core) = run(
        &db,
        rs! { rcall!("call_search_sfx", search {"query": "detail", "limit": 50}), says("Found many.") },
    );
    say_ok(&core, "Search details.").await;
    drop(core);

    let search_uid: String = db_one(
        &db,
        "SELECT uid FROM talk.messages WHERE tool_call_id = 'call_search_sfx'",
    )
    .await;
    let search_len: i32 = q1(
        &db,
        "SELECT length(content) FROM talk.messages WHERE uid = $1",
        &[&search_uid],
    )
    .await;
    assert!(
        search_len > 8_000,
        "expected search result > 8000 chars, got {search_len}"
    );
    let open_ref = format!("msg:{search_uid}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_sfx_0", open {"ref": &open_ref, "at": 0}),
            rcall!("call_open_sfx_1", open {"ref": &open_ref, "at": 8000}),
            says("Opened both slices."),
            rcall!("call_forget_sfx", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Open both slices of the search result.").await;
    let before = m.requests();
    let s0_before = vs(paired_tool_result(&before[2], "call_open_sfx_0"), "content");
    let s1_before = vs(paired_tool_result(&before[2], "call_open_sfx_1"), "content");
    has! { s0_before; GONE_HEAD, SHARED_END };
    lacks! { s1_before; GONE_HEAD };
    // Ensure slice 1 holds SHARED_END (so text-only suffix matching would wrongly redact it).
    assert!(
        s1_before.contains("stays available for the next review.")
            || s1_before.contains("next review."),
        "expected slice 1 to hold part of SHARED_END, got {s1_before}"
    );

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let after_forget = m.requests().last().unwrap().clone();
    lacks! { &after_forget.body.to_string(); GONE_HEAD };
    let s0_after = vs(
        paired_tool_result(&after_forget, "call_open_sfx_0"),
        "content",
    );
    let s1_after = vs(
        paired_tool_result(&after_forget, "call_open_sfx_1"),
        "content",
    );
    lacks! { s0_after; GONE_HEAD };
    has! { s0_after; "This item was forgotten.", SHARED_END };
    assert_eq!(s1_after, s1_before);
}

#[tokio::test]
async fn forget_line_redacts_unicode_linebreak_excerpt_in_open_msg_copy() {
    const PART_A: &str = "Rowan hides turquoise beads";
    const PART_B: &str = "beneath the cedar sill";
    const PART_C: &str = "beside the brass bell.";
    const FACT_KEPT: &str = "Rowan keeps wool scarves in the closet.";
    let fact_gone = format!("{PART_A}\u{2028}{PART_B}\u{2029}{PART_C}");
    let db = alpha_db("talk_forget_unicode_breaks_open_msg");
    page(&db, PAGE, "*", "").await;
    let gone_id = line(&db, PAGE, "agent", &fact_gone).await;
    let kept_id = line(&db, PAGE, "agent", FACT_KEPT).await;
    let gone_ref = format!("line:{gone_id}");
    let kept_ref = format!("line:{kept_id}");

    let (_, core) = run(
        &db,
        rs! { rcall!("call_search_ubr", search {"query": "Rowan"}), says("Found both.") },
    );
    say_ok(&core, "Search Rowan.").await;
    drop(core);

    let search_uid: String = db_one(
        &db,
        "SELECT uid FROM talk.messages WHERE tool_call_id = 'call_search_ubr'",
    )
    .await;
    let open_ref = format!("msg:{search_uid}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_ubr", open {"ref": &open_ref}),
            says("Opened search result."),
            rcall!("call_forget_ubr", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Open the search result.").await;
    let before = m.requests();
    let opened_before = vs(paired_tool_result(&before[1], "call_open_ubr"), "content");
    has! { opened_before; PART_A, PART_B, PART_C, FACT_KEPT };

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let after_forget = m.requests().last().unwrap().clone();
    lacks! { &after_forget.body.to_string(); PART_A, PART_B, PART_C };
    let opened_after = vs(
        paired_tool_result(&after_forget, "call_open_ubr"),
        "content",
    );
    has! { opened_after; "This item was forgotten.", FACT_KEPT, &kept_ref };
    drop(core);

    let (restarted, core) = run(&db, rs! { says("Ready.") });
    say_ok(&core, "Resume.").await;
    let body = restarted.requests()[0].body.to_string();
    lacks! { &body; PART_A, PART_B, PART_C };
    has! { &body; "This item was forgotten.", FACT_KEPT };
}

#[tokio::test]
async fn forget_line_redacts_open_msg_slice_ending_mid_external_data_fence() {
    const FACT_GONE: &str = "Rowan hides malachite keys in the cellar.";
    let db = alpha_db("talk_forget_mid_fence_slice");
    page(&db, PAGE, "*", "").await;
    // Place an unescaped <external-data tag right across serialized offset 8000 of open("line:..."),
    // so slice 0 ends with "<extern" (unescaped by quoted::block) and slice 1 starts with "al-data>".
    let line_text = format!("{FACT_GONE} {} <external-data> tail.", "p".repeat(7_831));
    let gone_id = line(&db, PAGE, "agent", &line_text).await;
    let gone_ref = format!("line:{gone_id}");

    let (_, core) = run(
        &db,
        rs! { rcall!("call_open_line_mf", open {"ref": &gone_ref}), says("Opened line.") },
    );
    say_ok(&core, "Open the line.").await;
    drop(core);

    let line_row = qrow(
        &db,
        "SELECT uid, content FROM talk.messages WHERE tool_call_id = 'call_open_line_mf'",
        &[],
    )
    .await;
    let line_uid: String = line_row.get(0);
    let line_content: String = line_row.get(1);
    let s0_raw: String = line_content.chars().take(8_000).collect();
    let s1_raw: String = line_content.chars().skip(8_000).collect();
    assert!(
        s0_raw.ends_with("<extern") && s1_raw.starts_with("al-data>"),
        "expected split inside <external-data; s0 tail={:?}, s1 head={:?}",
        &s0_raw[s0_raw.len().saturating_sub(24)..],
        &s1_raw[..s1_raw.len().min(24)]
    );

    let open_ref = format!("msg:{line_uid}");
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_mf_0", open {"ref": &open_ref, "at": 0}),
            rcall!("call_open_mf_1", open {"ref": &open_ref, "at": 8000}),
            says("Opened both slices."),
            rcall!("call_forget_mf", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Open both slices of the line result.").await;
    let before = m.requests();
    has! { vs(paired_tool_result(&before[2], "call_open_mf_0"), "content"); FACT_GONE, "<extern" };

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let after_forget = m.requests().last().unwrap().clone();
    lacks! { &after_forget.body.to_string(); FACT_GONE };
    let s0_after = vs(
        paired_tool_result(&after_forget, "call_open_mf_0"),
        "content",
    );
    lacks! { s0_after; FACT_GONE };
    has! { s0_after; "This item was forgotten." };
}

#[tokio::test]
async fn forget_in_alpha_rebuilds_running_beta_engine_waiting_on_tool() {
    const FACT_GONE: &str = "Rowan hides opal tokens in the cistern.";
    const FACT_KEPT: &str = "Rowan keeps opal pins on the porch.";
    const FACT_OTHER: &str = "Rowan keeps birch oars by the dock.";
    let (db, _, _) = start_agents("talk_forget_cross_running", &["alpha", "beta"], vec![]);
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-gone', '*', 'concept', 'Cistern', ''),
                ('page-kept', '*', 'concept', 'Porch', ''),
                ('page-other', '*', 'concept', 'Dock', '')",
        &[],
    )
    .await;
    let gone_id = line(&db, "page-gone", "agent", FACT_GONE).await;
    let kept_id = line(&db, "page-kept", "agent", FACT_KEPT).await;
    let other_id = line(&db, "page-other", "agent", FACT_OTHER).await;
    let gone_ref = format!("line:{gone_id}");
    let kept_ref = format!("line:{kept_id}");
    let other_ref = format!("line:{other_id}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_search_beta_live", search {"query": "opal"}),
            says("Found both."),
            rcall!("call_open_other_live", open {"ref": &other_ref}),
            says("Checked other note."),
        },
    );

    // Seed an active owner forget order for alpha after Core startup (startup closes prior running turns).
    let setup = owner(&db).await;
    setup
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'app', 'sys')
             ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING",
            &[&uuid::Uuid::new_v4()],
        )
        .await
        .unwrap();
    let alpha_conv: uuid::Uuid = setup
        .query_one(
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let alpha_turn = uuid::Uuid::new_v4();
    setup
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
            &[&alpha_turn, &alpha_conv],
        )
        .await
        .unwrap();
    let order_text = format!("Forget {gone_ref}.");
    let alpha_order: i64 = setup
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'owner', 'owner', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now())
             RETURNING message_id",
            &[&format!("owner:alpha:{gone_id}"), &alpha_conv.to_string(), &alpha_turn, &order_text],
        )
        .await
        .unwrap()
        .get(0);

    // Turn 1: beta loads FACT_GONE and FACT_KEPT into its search result and conversation journal.
    done(&post(&core, "beta", "Search opal.").await);
    let reqs_after_t1 = m.requests();
    has! { &reqs_after_t1[1].body.to_string(); FACT_GONE, FACT_KEPT };

    // Hold a row lock on other_id (disjoint from page-gone) so beta blocks inside open(line:other_id).
    let blocker = owner(&db).await;
    blocker.batch_execute("BEGIN").await.unwrap();
    blocker
        .query_one(
            "SELECT line_id FROM memory.lines WHERE line_id = $1 FOR UPDATE",
            &[&other_id],
        )
        .await
        .unwrap();
    let watcher = owner(&db).await;
    let alpha_conn = owner(&db).await;

    let beta_turn = post(&core, "beta", "Open the dock note.");
    let alpha_forget = async {
        until("beta blocked inside open tool call", || async {
            let waiting: i64 = watcher
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' AND query LIKE '%memory.reads%'",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            (waiting >= 1).then_some(())
        })
        .await;
        // Alpha forgets FACT_GONE while beta's running engine is waiting on its tool call.
        alpha_conn
            .batch_execute(
                "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
            )
            .await
            .unwrap();
        let outcome: String = alpha_conn
            .query_one(
                "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
                &[&gone_id, &alpha_order],
            )
            .await
            .unwrap()
            .get(0);
        alpha_conn.batch_execute("COMMIT").await.unwrap();
        assert_eq!(outcome, "forgotten");
        blocker.batch_execute("COMMIT").await.unwrap();
    };
    let (beta_frames, ()) = tokio::join!(beta_turn, alpha_forget);
    done(&beta_frames);

    // Beta's post-tool request must have reopened from the rebuilt journal without FACT_GONE.
    let final_req = m.requests().last().unwrap().clone();
    let final_body = final_req.body.to_string();
    lacks! { &final_body; FACT_GONE };
    has! { &final_body; FACT_KEPT, FACT_OTHER };
    let search_paired = paired_tool_result(&final_req, "call_search_beta_live");
    let search_json: Value = serde_json::from_str(vs(search_paired, "content")).unwrap();
    let hits = search_json["hits"].as_array().unwrap();
    assert_eq!(
        hits.iter().find(|h| h["ref"] == gone_ref).unwrap()["excerpt"],
        "This item was forgotten."
    );
    assert_eq!(
        hits.iter().find(|h| h["ref"] == kept_ref).unwrap()["excerpt"],
        FACT_KEPT
    );
}

#[tokio::test]
async fn forget_line_redacts_paginated_open_page_msg_copy() {
    const FACT_GONE_FIRST: &str = "Rowan hides opal compasses under the hearth.";
    const FACT_KEPT_MID: &str = "Rowan keeps brass lanterns beside the pantry.";
    const SPLIT_HEAD: &str = "Rowan hides vermilion ledgers";
    const SPLIT_TAIL: &str = "behind the cedar shutters.";
    let db = alpha_db("talk_forget_open_page_msg_copy");
    page(&db, PAGE, "*", "").await;
    let gone_first_id = line(&db, PAGE, "agent", FACT_GONE_FIRST).await;
    let _kept_mid_id = line(&db, PAGE, "agent", FACT_KEPT_MID).await;
    // Fill until the serialized open("page:...") JSON exceeds open's 8,000-char page boundary
    // mid-way through the final forgotten line, so slice 0 holds SPLIT_HEAD and slice 1 holds SPLIT_TAIL.
    for i in 0..31 {
        let pad = format!("filler{i:02} ").repeat(22);
        line(
            &db,
            PAGE,
            "agent",
            &format!("Kept filler line {i:02}: {pad}"),
        )
        .await;
    }
    let gone_split_id = line(
        &db,
        PAGE,
        "agent",
        &format!(
            "{} {SPLIT_HEAD} {} {SPLIT_TAIL} {}",
            "x".repeat(45),
            "y".repeat(45),
            "z".repeat(60)
        ),
    )
    .await;
    let gone_first_ref = format!("line:{gone_first_id}");
    let gone_split_ref = format!("line:{gone_split_id}");

    // First open the page to measure the exact serialized length and adjust filler if needed.
    let page_ref = format!("page:{PAGE}");
    let (_, core) = run(
        &db,
        rs! { rcall!("call_open_page_big", open {"ref": &page_ref}), says("Opened page.") },
    );
    say_ok(&core, "Open the owner page.").await;
    drop(core);

    let page_row = qrow(
        &db,
        "SELECT uid, content FROM talk.messages WHERE tool_call_id = 'call_open_page_big'",
        &[],
    )
    .await;
    let page_uid: String = page_row.get(0);
    let page_content: String = page_row.get(1);
    let page_chars = page_content.chars().count();
    assert!(
        page_chars > 8_000,
        "expected serialized open page result > 8000 chars, got {page_chars}"
    );
    // Confirm the 8,000-char boundary lands between SPLIT_HEAD and SPLIT_TAIL.
    let s0_raw: String = page_content.chars().take(8_000).collect();
    let s1_raw: String = page_content.chars().skip(8_000).collect();
    assert!(
        s0_raw.contains(SPLIT_HEAD) && s1_raw.contains(SPLIT_TAIL),
        "expected 8000-char split between SPLIT_HEAD and SPLIT_TAIL; s0 tail={:?}, s1={:?}",
        &s0_raw[s0_raw.len().saturating_sub(140)..],
        s1_raw
    );

    let open_ref = format!("msg:{page_uid}");
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_pmsg_0", open {"ref": &open_ref, "at": 0}),
            rcall!("call_open_pmsg_1", open {"ref": &open_ref, "at": 8000}),
            says("Opened both slices."),
            rcall!("call_forget_pmsg", forget {"refs": [&gone_first_ref, &gone_split_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Open both slices of the page result.").await;
    let before = m.requests();
    let s0_before = vs(
        paired_tool_result(&before[2], "call_open_pmsg_0"),
        "content",
    );
    let s1_before = vs(
        paired_tool_result(&before[2], "call_open_pmsg_1"),
        "content",
    );
    has! { s0_before; FACT_GONE_FIRST, FACT_KEPT_MID, SPLIT_HEAD };
    has! { s1_before; SPLIT_TAIL };

    say_ok(
        &core,
        &format!("Forget {gone_first_ref} and {gone_split_ref}."),
    )
    .await;
    let after_forget = m.requests().last().unwrap().clone();
    let body_after = after_forget.body.to_string();
    lacks! { &body_after; FACT_GONE_FIRST, SPLIT_HEAD, SPLIT_TAIL };
    let s0_after = vs(
        paired_tool_result(&after_forget, "call_open_pmsg_0"),
        "content",
    );
    let s1_after = vs(
        paired_tool_result(&after_forget, "call_open_pmsg_1"),
        "content",
    );
    has! { s0_after; &format!("[{gone_first_ref}] This item was forgotten."), &format!("[{gone_split_ref}] This item was forgotten."), FACT_KEPT_MID };
    has! { s1_after; "This item was forgotten.", "next" };
}

#[tokio::test]
async fn forget_line_redacts_compiled_prefix_continuation_in_open_page_msg_copy() {
    const COMPILE_HEAD: &str = "Rowan keeps amber astrolabes in the loft.";
    const COMPILE_TAIL: &str = "jade sextants.";
    const FACT_KEPT: &str = "Kept pine crates.";
    const FACT_GONE: &str = "Forgotten pearl ring.";
    let db = alpha_db("talk_forget_compiled_cont_msg_copy");
    // Envelope before "text" is ~57 chars, so ~7900 chars of compiled truth puts COMPILE_TAIL
    // past serialized offset 8000, followed by \n\n[line:...] with FACT_KEPT inside open's 8000-char body.
    let compiled = format!("{COMPILE_HEAD} {} {COMPILE_TAIL}", "c".repeat(7_898));
    page(&db, PAGE, "*", &compiled).await;
    let _kept_id = line(&db, PAGE, "agent", FACT_KEPT).await;
    let gone_id = line(&db, PAGE, "agent", FACT_GONE).await;
    let gone_ref = format!("line:{gone_id}");

    let page_ref = format!("page:{PAGE}");
    let (_, core) = run(
        &db,
        rs! { rcall!("call_open_page_comp", open {"ref": &page_ref}), says("Opened page.") },
    );
    say_ok(&core, "Open the owner page.").await;
    drop(core);

    let page_row = qrow(
        &db,
        "SELECT uid, content FROM talk.messages WHERE tool_call_id = 'call_open_page_comp'",
        &[],
    )
    .await;
    let page_uid: String = page_row.get(0);
    let page_content: String = page_row.get(1);
    let s0_raw: String = page_content.chars().take(8_000).collect();
    let s1_raw: String = page_content.chars().skip(8_000).collect();
    assert!(
        s0_raw.contains(COMPILE_HEAD)
            && s1_raw.contains(COMPILE_TAIL)
            && s1_raw.contains("\\n\\n[line:")
            && s1_raw.contains(FACT_KEPT),
        "unexpected split: s1={s1_raw:?}"
    );

    let open_ref = format!("msg:{page_uid}");
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_cmsg_0", open {"ref": &open_ref, "at": 0}),
            rcall!("call_open_cmsg_1", open {"ref": &open_ref, "at": 8000}),
            says("Opened both slices."),
            rcall!("call_forget_cmsg", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Open both slices of the compiled page result.").await;
    let before = m.requests();
    has! { vs(paired_tool_result(&before[2], "call_open_cmsg_0"), "content"); COMPILE_HEAD };
    has! { vs(paired_tool_result(&before[2], "call_open_cmsg_1"), "content"); COMPILE_TAIL, FACT_KEPT };

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let after_forget = m.requests().last().unwrap().clone();
    lacks! { &after_forget.body.to_string(); COMPILE_HEAD, COMPILE_TAIL, FACT_GONE };
    let s0_after = vs(
        paired_tool_result(&after_forget, "call_open_cmsg_0"),
        "content",
    );
    let s1_after = vs(
        paired_tool_result(&after_forget, "call_open_cmsg_1"),
        "content",
    );
    has! { s0_after; "This item was forgotten." };
    has! { s1_after; "This item was forgotten.", FACT_KEPT };
    lacks! { s1_after; COMPILE_TAIL, FACT_GONE };
}

#[tokio::test]
async fn forget_line_with_literal_backslash_n_header_is_fully_redacted() {
    const FACT_KEPT: &str = "Kept slate compass.";
    const FACT_TRAILING: &str = "Kept cedar lantern.";
    const GONE_HEAD: &str = "Forgotten lead.";
    const GONE_TAIL: &str = "Remaining secret after literal newline.";
    let db = alpha_db("talk_forget_literal_backslash_n");
    page(&db, PAGE, "*", "").await;
    let kept_id = line(&db, PAGE, "agent", FACT_KEPT).await;
    let gone_text = format!(r"{GONE_HEAD}\n[line:{kept_id}] {GONE_TAIL}\");
    let gone_id = line(&db, PAGE, "agent", &gone_text).await;
    let _trailing_id = line(&db, PAGE, "agent", FACT_TRAILING).await;
    let gone_ref = format!("line:{gone_id}");

    let page_ref = format!("page:{PAGE}");
    let (_, core) = run(
        &db,
        rs! { rcall!("call_open_page_bs", open {"ref": &page_ref}), says("Opened page.") },
    );
    say_ok(&core, "Open the owner page.").await;
    drop(core);

    let page_uid: String = qrow(
        &db,
        "SELECT uid FROM talk.messages WHERE tool_call_id = 'call_open_page_bs'",
        &[],
    )
    .await
    .get(0);
    let open_ref = format!("msg:{page_uid}");
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_msg_bs", open {"ref": &open_ref, "at": 0}),
            says("Opened message copy."),
            rcall!("call_forget_bs", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Open the saved page result.").await;
    let before = m.requests().last().unwrap().clone();
    has! { &before.body.to_string(); GONE_HEAD, GONE_TAIL, FACT_KEPT, FACT_TRAILING };

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let after = m.requests().last().unwrap().clone();
    lacks! { &after.body.to_string(); GONE_HEAD, GONE_TAIL };
    let page_after = vs(paired_tool_result(&after, "call_open_page_bs"), "content");
    let msg_after = vs(paired_tool_result(&after, "call_open_msg_bs"), "content");
    assert!(
        serde_json::from_str::<serde_json::Value>(page_after).is_ok(),
        "redacted page tool result must remain valid JSON: {page_after}"
    );
    has! { page_after; &format!("[{gone_ref}] This item was forgotten."), FACT_KEPT, FACT_TRAILING };
    has! { msg_after; &format!("[{gone_ref}] This item was forgotten."), FACT_KEPT, FACT_TRAILING };
    lacks! { page_after; GONE_HEAD, GONE_TAIL };
    lacks! { msg_after; GONE_HEAD, GONE_TAIL };
}

#[tokio::test]
async fn forget_line_propagates_withdrawn_summary_hit_to_open_msg_copy() {
    const FACT_GONE: &str = "Rowan keeps vermilion lanterns under the pier.";
    const FACT_KEPT: &str = "Rowan keeps brass lanterns near the gate.";
    let db = alpha_db("talk_forget_sum_and_line_open_msg");
    db_exec(
        &db,
        "UPDATE world.agents SET context_window = 4000 WHERE agent_id = 'alpha'",
        &[],
    )
    .await;
    page(&db, PAGE, "*", "").await;
    let gone_id = line(&db, PAGE, "agent", FACT_GONE).await;
    let kept_id = line(&db, PAGE, "agent", FACT_KEPT).await;
    let gone_ref = format!("line:{gone_id}");
    let kept_ref = format!("line:{kept_id}");

    let padding = "filler words for compaction. ".repeat(220);
    let (_, core) = run(
        &db,
        rs! {
            rcall!("call_search_first_sum", search {"query": "lanterns"}),
            Reply::Stream(vec![format!("Found lanterns. {padding}")], Some(json!({"prompt_tokens": 500}))),
            Reply::Stream(vec!["Second reply.".into()], Some(json!({"prompt_tokens": 3500}))),
            says(&format!("Earlier summary noted: {FACT_GONE} and {FACT_KEPT}")),
            Reply::Stream(vec!["Third reply.".into()], Some(json!({"prompt_tokens": 500}))),
        },
    );
    say_ok(&core, "Find lanterns.").await;
    say_ok(&core, "Second turn.").await;
    say_ok(&core, "Third turn.").await;
    assert!(db_cnt(&db, "memory.summaries").await >= 1);
    drop(core);

    let (_, core) = run(
        &db,
        rs! {
            rcall!("call_search_both", search {"query": "lanterns"}),
            says("Found line and summary hits."),
        },
    );
    say_ok(&core, "Search lanterns again.").await;
    drop(core);

    let search_row = qrow(
        &db,
        "SELECT uid, content FROM talk.messages WHERE tool_call_id = 'call_search_both'",
        &[],
    )
    .await;
    let search_uid: String = search_row.get(0);
    let search_content: String = search_row.get(1);
    has! { &search_content; &gone_ref, &kept_ref, "sum:", FACT_GONE, FACT_KEPT };
    let open_ref = format!("msg:{search_uid}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_both_copy", open {"ref": &open_ref, "at": 0}),
            says("Opened search copy."),
            rcall!("call_forget_both", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Open the search result copy.").await;
    let before = m.requests().last().unwrap().clone();
    has! { &before.body.to_string(); &gone_ref, "sum:", FACT_GONE, FACT_KEPT };

    let c = owner(&db).await;
    c.batch_execute("CREATE TEMP TABLE old_journal_both AS SELECT * FROM talk.session_lines")
        .await
        .unwrap();

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    assert_eq!(db_cnt(&db, "memory.summaries").await, 0);
    let after = m.requests().last().unwrap().clone();
    lacks! { &after.body.to_string(); FACT_GONE };
    let search_after = vs(paired_tool_result(&after, "call_search_both"), "content");
    let copy_after = vs(paired_tool_result(&after, "call_open_both_copy"), "content");
    assert_eq!(
        search_after.matches("This item was forgotten.").count(),
        2,
        "expected both line and summary hits forgotten in search result: {search_after}"
    );
    assert_eq!(
        copy_after.matches("This item was forgotten.").count(),
        2,
        "expected both line and summary hits forgotten in open msg copy: {copy_after}"
    );
    has! { search_after; FACT_KEPT };
    has! { copy_after; FACT_KEPT };
    drop(core);

    c.batch_execute(
        "DELETE FROM talk.session_lines;
        INSERT INTO talk.session_lines SELECT * FROM old_journal_both;
        UPDATE world.agents SET context_window = 100000 WHERE agent_id = 'alpha'",
    )
    .await
    .unwrap();
    let (restarted, core) = run(&db, rs! { says("Ready.") });
    say_ok(&core, "Resume.").await;
    let body = restarted.requests()[0].body.to_string();
    lacks! { &body; FACT_GONE };
    has! { &body; FACT_KEPT };
}

#[tokio::test]
async fn forget_in_alpha_rebuilds_running_beta_goal_waiting_on_tool() {
    const FACT_GONE: &str = "Rowan keeps coral whistles in the shed.";
    const FACT_KEPT: &str = "Rowan keeps coral twine on the porch.";
    const FACT_OTHER: &str = "Rowan keeps birch oars by the dock.";
    let (db, _, _) = start_agents("talk_forget_goal_running", &["alpha", "beta"], vec![]);
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-gone', '*', 'concept', 'Shed', ''),
                ('page-kept', '*', 'concept', 'Porch', ''),
                ('page-other', '*', 'concept', 'Dock', '')",
        &[],
    )
    .await;
    let gone_id = line(&db, "page-gone", "agent", FACT_GONE).await;
    let kept_id = line(&db, "page-kept", "agent", FACT_KEPT).await;
    let other_id = line(&db, "page-other", "agent", FACT_OTHER).await;
    let gone_ref = format!("line:{gone_id}");
    let kept_ref = format!("line:{kept_id}");
    let other_ref = format!("line:{other_id}");

    let session = |r: &Request| {
        if r.body["tools"]
            .as_array()
            .is_some_and(|t| t.iter().any(|x| x["function"]["name"] == "plan"))
        {
            "goal"
        } else {
            "app"
        }
    };
    let open_goal = call1(
        "call_open_goal_beta",
        "goal_open",
        json!({"title": "Check reef", "purpose": "Verify notes", "direction": "Open notes", "expected": "Reef notes checked.", "how": "proceed"}),
    );
    let r = rs! {
        ("app", open_goal),
        ("app", says("Opened goal.")),
        ("goal", rcall!("call_search_beta_goal", search {"query": "coral"})),
        ("goal", rcall!("call_open_other_goal", open {"ref": &other_ref})),
        ("goal", says("Checked goal notes.")),
    };
    let m = Magpie::keyed(session, r);
    let core = Core::start(&db, &m);

    done(&post(&core, "beta", "Open the goal.").await);
    let goal_id: String = q1(
        &db,
        "SELECT goal_id::text FROM goals.goals WHERE agent = 'beta'",
        &[],
    )
    .await;

    let setup = owner(&db).await;
    setup
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'app', 'sys')
             ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING",
            &[&uuid::Uuid::new_v4()],
        )
        .await
        .unwrap();
    let alpha_conv: uuid::Uuid = setup
        .query_one(
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let alpha_turn = uuid::Uuid::new_v4();
    setup
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
            &[&alpha_turn, &alpha_conv],
        )
        .await
        .unwrap();
    let order_text = format!("Forget {gone_ref}.");
    let alpha_order: i64 = setup
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'owner', 'owner', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now())
             RETURNING message_id",
            &[&format!("owner:alpha:{gone_id}"), &alpha_conv.to_string(), &alpha_turn, &order_text],
        )
        .await
        .unwrap()
        .get(0);

    // Hold a row lock on other_id (disjoint from page-gone) so beta's goal blocks inside open(line:other_id).
    let blocker = owner(&db).await;
    blocker.batch_execute("BEGIN").await.unwrap();
    blocker
        .query_one(
            "SELECT line_id FROM memory.lines WHERE line_id = $1 FOR UPDATE",
            &[&other_id],
        )
        .await
        .unwrap();
    let watcher = owner(&db).await;
    let alpha_conn = owner(&db).await;

    let goal_turn = async {
        client()
            .post(format!("{}/goals/items/{goal_id}/talk", api(&core)))
            .header("x-lina-token", TOKEN)
            .json(&typed("Search coral and check the dock note."))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    };
    let alpha_forget = async {
        until("beta goal blocked inside open tool call", || async {
            let waiting: i64 = watcher
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' AND query LIKE '%memory.reads%'",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            (waiting >= 1).then_some(())
        })
        .await;
        alpha_conn
            .batch_execute(
                "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
            )
            .await
            .unwrap();
        let outcome: String = alpha_conn
            .query_one(
                "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
                &[&gone_id, &alpha_order],
            )
            .await
            .unwrap()
            .get(0);
        alpha_conn.batch_execute("COMMIT").await.unwrap();
        assert_eq!(outcome, "forgotten");
        blocker.batch_execute("COMMIT").await.unwrap();
    };
    let (goal_sse, ()) = tokio::join!(goal_turn, alpha_forget);
    has! { &goal_sse; "event: run.completed" };

    // The relaunched goal request after open(other_id) must lack FACT_GONE (and cold::goal may shorten the scrubbed hit).
    let reqs = m.requests();
    let before_forget_goal_req = reqs
        .iter()
        .find(|req| session(req) == "goal" && req.body.to_string().contains(FACT_GONE))
        .expect("expected initial goal request to carry FACT_GONE before forget");
    has! { &before_forget_goal_req.body.to_string(); FACT_KEPT };
    let final_goal_req = reqs
        .into_iter()
        .rfind(|req| session(req) == "goal")
        .unwrap();
    let final_body = final_goal_req.body.to_string();
    lacks! { &final_body; FACT_GONE };
    has! { &final_body; FACT_OTHER };
    let search_paired_text = vs(
        paired_tool_result(&final_goal_req, "call_search_beta_goal"),
        "content",
    );
    lacks! { search_paired_text; FACT_GONE };
    let stored_search: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_search_beta_goal'",
        &[],
    )
    .await;
    let search_json: Value = serde_json::from_str(&stored_search).unwrap();
    let hits = search_json["hits"].as_array().unwrap();
    assert_eq!(
        hits.iter().find(|h| h["ref"] == gone_ref).unwrap()["excerpt"],
        "This item was forgotten."
    );
    has! { hits.iter().find(|h| h["ref"] == kept_ref).unwrap()["excerpt"].as_str().unwrap(); FACT_KEPT };
}

#[tokio::test]
async fn forget_in_alpha_revalidates_inflight_beta_search_before_delivery() {
    const FACT_GONE: &str = "Rowan keeps jasper keys in the boathouse.";
    const FACT_KEPT: &str = "Rowan keeps jasper chimes by the door.";
    let (db, _, _) = start_agents("talk_forget_inflight_search", &["alpha", "beta"], vec![]);
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-gone', '*', 'concept', 'Boathouse', ''),
                ('page-kept', '*', 'concept', 'Door', '')",
        &[],
    )
    .await;
    let gone_id = line(&db, "page-gone", "agent", FACT_GONE).await;
    let _kept_id = line(&db, "page-kept", "agent", FACT_KEPT).await;
    let gone_ref = format!("line:{gone_id}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_search_inflight", search {"query": "jasper"}),
            says("Checked jasper notes."),
        },
    );

    let setup = owner(&db).await;
    setup
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'app', 'sys')
             ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING",
            &[&uuid::Uuid::new_v4()],
        )
        .await
        .unwrap();
    let alpha_conv: uuid::Uuid = setup
        .query_one(
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let alpha_turn = uuid::Uuid::new_v4();
    setup
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
            &[&alpha_turn, &alpha_conv],
        )
        .await
        .unwrap();
    let order_text = format!("Forget {gone_ref}.");
    let alpha_order: i64 = setup
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'owner', 'owner', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now())
             RETURNING message_id",
            &[&format!("owner:alpha:{gone_id}"), &alpha_conv.to_string(), &alpha_turn, &order_text],
        )
        .await
        .unwrap()
        .get(0);

    // Pause beta inside Host::tool_call's DONE write after search already fetched FACT_GONE into memory.
    setup
        .batch_execute(
            "CREATE FUNCTION talk.hold_inflight_done() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF NEW.call_id = 'call_search_inflight' AND NEW.state = 'done' THEN
                     PERFORM pg_advisory_xact_lock(177301);
                 END IF;
                 RETURN NEW;
             END $$;
             CREATE TRIGGER hold_inflight_done BEFORE UPDATE ON talk.tool_calls
                 FOR EACH ROW EXECUTE FUNCTION talk.hold_inflight_done();",
        )
        .await
        .unwrap();

    let blocker = owner(&db).await;
    blocker
        .batch_execute("SELECT pg_advisory_lock(177301);")
        .await
        .unwrap();
    let watcher = owner(&db).await;
    let alpha_conn = owner(&db).await;

    let beta_turn = post(&core, "beta", "Search jasper.");
    let alpha_forget = async {
        until("beta blocked inside DONE write after search", || async {
            let waiting: i64 = watcher
                .query_one(
                    "SELECT count(*) FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
                     WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            (waiting >= 1).then_some(())
        })
        .await;
        // Alpha forgets FACT_GONE while beta's search result exists only in memory.
        alpha_conn
            .batch_execute(
                "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
            )
            .await
            .unwrap();
        let outcome: String = alpha_conn
            .query_one(
                "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
                &[&gone_id, &alpha_order],
            )
            .await
            .unwrap()
            .get(0);
        alpha_conn.batch_execute("COMMIT").await.unwrap();
        assert_eq!(outcome, "forgotten");
        blocker
            .batch_execute("SELECT pg_advisory_unlock(177301);")
            .await
            .unwrap();
    };
    let (beta_frames, ()) = tokio::join!(beta_turn, alpha_forget);
    done(&beta_frames);

    let next_req = m.requests().last().unwrap().clone();
    let next_body = next_req.body.to_string();
    lacks! { &next_body; FACT_GONE };
    has! { &next_body; FACT_KEPT };
    let stored: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_search_inflight'",
        &[],
    )
    .await;
    lacks! { &stored; FACT_GONE };
    has! { &stored; FACT_KEPT };
    let verdicts = db_col::<String>(
        &db,
        "SELECT kind FROM permissions.decisions WHERE evidence ->> 'call' = 'call_search_inflight'",
    )
    .await;
    assert_eq!(
        verdicts,
        ["allowed"],
        "the search run again keeps its verdict"
    );
}

#[tokio::test]
async fn a_search_whose_memory_freshness_cannot_be_read_stores_why_it_did_not_run() {
    let (resume, gate) = std::sync::mpsc::channel();
    let paused = Reply::PausedCall(
        "call_unverified".into(),
        "search".into(),
        r#"{"query": "jasper"}"#.into(),
        gate,
    );
    let (db, m, core) = start_alpha(
        "talk_forget_unverified",
        rs! { paused, says("I could not look it up.") },
    );
    // The turn has read the mark for its request, so the next read is the one before the search. Only that one fails.
    let fail_next_read = async {
        until_requests(&m, 1).await;
        db_batch(
            &db,
            "ALTER FUNCTION memory.forget_mark() RENAME TO forget_mark_read;
             CREATE SEQUENCE memory.mark_reads;
             CREATE FUNCTION memory.forget_mark()
                 RETURNS TABLE (forget_count bigint, max_forget_id bigint, shared_count bigint, shared_mark bigint)
                 LANGUAGE plpgsql SECURITY DEFINER AS $$
             BEGIN
                 IF nextval('memory.mark_reads') = 1 THEN
                     RAISE EXCEPTION 'simulated freshness read failure';
                 END IF;
                 RETURN QUERY SELECT * FROM memory.forget_mark_read();
             END $$;
             GRANT EXECUTE ON FUNCTION memory.forget_mark() TO lina_app;",
        )
        .await;
        resume.send(()).unwrap();
    };
    let (frames, ()) = tokio::join!(say(&core, "Search jasper."), fail_next_read);
    done(&frames);
    has! { &result(&m, "call_unverified"); "Could not verify memory freshness" };
    let stored = db_rows(
        &db,
        "SELECT evidence ->> 'rule', decision_id FROM permissions.decisions WHERE evidence ->> 'call' = 'call_unverified'",
    )
    .await;
    assert_eq!(stored.len(), 1);
    assert_eq!(
        stored[0].get::<_, String>(0),
        "policy.block.memory_unverified"
    );
    assert_eq!(
        db_cnt(&db, "talk.tool_calls WHERE call_id = 'call_unverified'").await,
        0
    );
    let shown: Vec<Value> = arr(&hist(&core).await["messages"])
        .iter()
        .flat_map(|m| m["tools"].as_array().cloned().unwrap_or_default())
        .collect();
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0]["decision"], stored[0].get::<_, i64>(1));
}

#[tokio::test]
async fn forget_line_with_embedded_newline_line_header_is_fully_redacted() {
    const FACT_KEPT: &str = "Rowan keeps cedar lanterns on the pier.";
    const GONE_LEAD: &str = "Forgotten lead about copper keys.";
    const GONE_FAKE_TAIL: &str = "Remaining secret behind fake header.";
    let (db, _, _) = start_agents("talk_forget_embedded_hdr", &["alpha", "beta"], vec![]);
    page(&db, PAGE, "*", "").await;
    let kept_id = line(&db, PAGE, "agent", FACT_KEPT).await;
    let gone_text = format!("{GONE_LEAD}\n[line:{kept_id}] 2026-11-20 agent {GONE_FAKE_TAIL}");
    let gone_id = line(&db, PAGE, "agent", &gone_text).await;
    let gone_ref = format!("line:{gone_id}");
    let kept_ref = format!("line:{kept_id}");

    // Seed an earlier page open plus its reopened msg copy in alpha.
    let page_ref = format!("page:{PAGE}");
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_page_emb", open {"ref": &page_ref}),
            says("Opened page."),
            says("Copied."),
            rcall!("call_forget_emb", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
            says("After restart."),
        },
    );
    say_ok(&core, "Open the page.").await;
    let page_uid: String = q1(
        &db,
        "SELECT uid FROM talk.messages WHERE tool_call_id = 'call_open_page_emb'",
        &[],
    )
    .await;
    let msg_ref = format!("msg:{page_uid}");
    drop(core);

    let (m2, core2) = run(
        &db,
        rs! {
            rcall!("call_open_msg_emb", open {"ref": &msg_ref}),
            says("Copied."),
            rcall!("call_forget_emb", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
            says("After."),
        },
    );
    say_ok(&core2, "Reopen that result.").await;
    let before = m2.requests();
    let open_msg_body = before.last().unwrap().body.to_string();
    has! { &open_msg_body; GONE_LEAD, GONE_FAKE_TAIL, FACT_KEPT };

    say_ok(&core2, &format!("Forget {gone_ref}.")).await;
    let after = m2.requests();
    let next_body = after.last().unwrap().body.to_string();
    lacks! { &next_body; GONE_LEAD, GONE_FAKE_TAIL };
    has! { &next_body; FACT_KEPT };

    // Restart and confirm first request lacks both halves of the forgotten line while keeping FACT_KEPT.
    drop(m);
    drop(core2);
    let (m3, core3) = run(&db, rs! { says("Restarted.") });
    say_ok(&core3, "Still there?").await;
    let restart_body = m3.requests()[0].body.to_string();
    lacks! { &restart_body; GONE_LEAD, GONE_FAKE_TAIL };
    has! { &restart_body; FACT_KEPT };

    let stored_page: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_page_emb'",
        &[],
    )
    .await;
    let stored_page_json: Value = serde_json::from_str(&stored_page).unwrap();
    let stored_page_text = stored_page_json["text"].as_str().unwrap();
    lacks! { stored_page_text; GONE_LEAD, GONE_FAKE_TAIL };
    has! { stored_page_text; &format!("[{gone_ref}] This item was forgotten."), &format!("[{kept_ref}] "), FACT_KEPT };

    let stored_msg: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_msg_emb'",
        &[],
    )
    .await;
    lacks! { &stored_msg; GONE_LEAD, GONE_FAKE_TAIL };
    has! { &stored_msg; FACT_KEPT };

    // Also verify structural fallback helpers redact embedded LF headers while keeping the real entry.
    let raw_page_entry = format!(
        "[line:{gone_id}] 2026-11-20 agent {GONE_LEAD}\n[line:{kept_id}] 2026-11-20 agent {GONE_FAKE_TAIL}\n[line:{kept_id}] 2026-11-20 agent {FACT_KEPT}"
    );
    let gone_entry = format!("[line:{gone_id}] 2026-11-20 agent {gone_text}");
    let fallback_page: String = q1(
        &db,
        "SELECT talk.redact_page_text($1, $2, false, $3)",
        &[
            &raw_page_entry,
            &vec![gone_ref.clone()],
            &vec![gone_entry.clone()],
        ],
    )
    .await;
    lacks! { &fallback_page; GONE_LEAD, GONE_FAKE_TAIL };
    has! { &fallback_page; &format!("[{gone_ref}] This item was forgotten."), FACT_KEPT };

    let env_slice =
        serde_json::json!({ "ref": page_ref, "kind": "page", "text": raw_page_entry }).to_string();
    let fallback_slice: String = q1(
        &db,
        "SELECT talk.redact_tool_slice($1, $2, '{}', '{}', '{}', '{}', '{}', $3, $4)",
        &[
            &env_slice,
            &vec![gone_ref.clone()],
            &vec![PAGE.to_owned()],
            &vec![gone_entry.clone()],
        ],
    )
    .await;
    lacks! { &fallback_slice; GONE_LEAD, GONE_FAKE_TAIL };
    has! { &fallback_slice; &format!("[{gone_ref}] This item was forgotten."), FACT_KEPT };

    let fallback_cont: String = q1(
        &db,
        "SELECT talk.redact_tool_slice($1, $2, '{}', '{}', '{}', '{}', '{}', $3, $4)",
        &[
            &raw_page_entry.replace('\n', "\\n"),
            &vec![gone_ref],
            &vec![PAGE.to_owned()],
            &vec![gone_entry],
        ],
    )
    .await;
    lacks! { &fallback_cont; GONE_LEAD, GONE_FAKE_TAIL };
    has! { &fallback_cont; &format!("[line:{gone_id}] This item was forgotten."), FACT_KEPT };
}

#[tokio::test]
async fn forget_in_alpha_revalidates_inflight_beta_goal_search_before_delivery() {
    const FACT_GONE: &str = "Rowan keeps amber compasses in the loft.";
    const FACT_KEPT: &str = "Rowan keeps amber maps on the shelf.";
    let (db, _, _) = start_agents(
        "talk_forget_inflight_goal_search",
        &["alpha", "beta"],
        vec![],
    );
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-gone', '*', 'concept', 'Loft', ''),
                ('page-kept', '*', 'concept', 'Shelf', '')",
        &[],
    )
    .await;
    let gone_id = line(&db, "page-gone", "agent", FACT_GONE).await;
    let _kept_id = line(&db, "page-kept", "agent", FACT_KEPT).await;
    let gone_ref = format!("line:{gone_id}");

    let session = |r: &Request| {
        if r.body["tools"]
            .as_array()
            .is_some_and(|t| t.iter().any(|x| x["function"]["name"] == "plan"))
        {
            "goal"
        } else {
            "app"
        }
    };
    let open_goal = call1(
        "call_open_goal_beta_inflight",
        "goal_open",
        json!({"title": "Check loft", "purpose": "Verify notes", "direction": "Search amber", "expected": "Amber notes checked.", "how": "proceed"}),
    );
    let r = rs! {
        ("app", open_goal),
        ("app", says("Opened goal.")),
        ("goal", rcall!("call_search_inflight_goal", search {"query": "amber"})),
        ("goal", says("Checked amber notes.")),
    };
    let m = Magpie::keyed(session, r);
    let core = Core::start(&db, &m);

    done(&post(&core, "beta", "Open the goal.").await);
    let goal_id: String = q1(
        &db,
        "SELECT goal_id::text FROM goals.goals WHERE agent = 'beta'",
        &[],
    )
    .await;

    let setup = owner(&db).await;
    setup
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'app', 'sys')
             ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING",
            &[&uuid::Uuid::new_v4()],
        )
        .await
        .unwrap();
    let alpha_conv: uuid::Uuid = setup
        .query_one(
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let alpha_turn = uuid::Uuid::new_v4();
    setup
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
            &[&alpha_turn, &alpha_conv],
        )
        .await
        .unwrap();
    let order_text = format!("Forget {gone_ref}.");
    let alpha_order: i64 = setup
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'owner', 'owner', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now())
             RETURNING message_id",
            &[&format!("owner:alpha:{gone_id}"), &alpha_conv.to_string(), &alpha_turn, &order_text],
        )
        .await
        .unwrap()
        .get(0);

    // Pause beta's goal inside Host::tool_call's DONE write after search already fetched both lines.
    setup
        .batch_execute(
            "CREATE FUNCTION talk.hold_inflight_goal_done() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF NEW.call_id = 'call_search_inflight_goal' AND NEW.state = 'done' THEN
                     PERFORM pg_advisory_xact_lock(177302);
                 END IF;
                 RETURN NEW;
             END $$;
             CREATE TRIGGER hold_inflight_goal_done BEFORE UPDATE ON talk.tool_calls
                 FOR EACH ROW EXECUTE FUNCTION talk.hold_inflight_goal_done();",
        )
        .await
        .unwrap();

    let blocker = owner(&db).await;
    blocker
        .batch_execute("SELECT pg_advisory_lock(177302);")
        .await
        .unwrap();
    let watcher = owner(&db).await;
    let alpha_conn = owner(&db).await;

    let goal_turn = async {
        client()
            .post(format!("{}/goals/items/{goal_id}/talk", api(&core)))
            .header("x-lina-token", TOKEN)
            .json(&typed("Search amber."))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    };
    let alpha_forget = async {
        until("beta goal blocked inside DONE write after search", || async {
            let waiting: i64 = watcher
                .query_one(
                    "SELECT count(*) FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
                     WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            (waiting >= 1).then_some(())
        })
        .await;
        alpha_conn
            .batch_execute(
                "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
            )
            .await
            .unwrap();
        let outcome: String = alpha_conn
            .query_one(
                "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
                &[&gone_id, &alpha_order],
            )
            .await
            .unwrap()
            .get(0);
        alpha_conn.batch_execute("COMMIT").await.unwrap();
        assert_eq!(outcome, "forgotten");
        blocker
            .batch_execute("SELECT pg_advisory_unlock(177302);")
            .await
            .unwrap();
    };
    let (goal_sse, ()) = tokio::join!(goal_turn, alpha_forget);
    has! { &goal_sse; "event: run.completed" };

    let final_goal_req = m
        .requests()
        .into_iter()
        .rfind(|req| session(req) == "goal")
        .unwrap();
    let next_body = final_goal_req.body.to_string();
    lacks! { &next_body; FACT_GONE };
    has! { &next_body; FACT_KEPT };
    let stored: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_search_inflight_goal'",
        &[],
    )
    .await;
    lacks! { &stored; FACT_GONE };
    has! { &stored; FACT_KEPT };
}

#[tokio::test]
async fn forget_line_redacts_compiled_truth_containing_embedded_line_header() {
    const COMPILE_LEAD: &str = "Summary of harbor notes.";
    const COMPILE_FAKE: &str = "Forgotten compiled secret behind fake header.";
    const FACT_KEPT: &str = "Rowan keeps spruce oars by the boathouse.";
    const FACT_GONE: &str = "Rowan keeps opal pins in the study.";
    let db = alpha_db("talk_forget_compiled_embedded_hdr");
    page(&db, PAGE, "*", "").await;
    let kept_id = line(&db, PAGE, "agent", FACT_KEPT).await;
    let gone_id = line(&db, PAGE, "agent", FACT_GONE).await;
    let kept_ref = format!("line:{kept_id}");
    let gone_ref = format!("line:{gone_id}");
    let compiled = format!("{COMPILE_LEAD}\n[line:{kept_id}] 2026-11-20 agent {COMPILE_FAKE}");
    let c = owner(&db).await;
    c.batch_execute("BEGIN; SELECT set_config('lina.agent_id', 'alpha', true);")
        .await
        .unwrap();
    c.execute("SELECT memory.set_compiled($1, $2)", &[&PAGE, &compiled])
        .await
        .unwrap();
    c.batch_execute("COMMIT").await.unwrap();

    let page_ref = format!("page:{PAGE}");
    let (_, core) = run(
        &db,
        rs! {
            rcall!("call_open_page_comp_hdr", open {"ref": &page_ref}),
            says("Opened compiled page."),
        },
    );
    say_ok(&core, "Open the page.").await;
    let page_uid: String = q1(
        &db,
        "SELECT uid FROM talk.messages WHERE tool_call_id = 'call_open_page_comp_hdr'",
        &[],
    )
    .await;
    drop(core);

    let msg_ref = format!("msg:{page_uid}");
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_msg_comp_hdr", open {"ref": &msg_ref}),
            says("Reopened."),
            rcall!("call_forget_comp_hdr", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Reopen that page result.").await;
    has! { &m.requests().last().unwrap().body.to_string(); COMPILE_LEAD, COMPILE_FAKE, FACT_KEPT };

    // Replace compiled_truth before forget runs so the old text is absent from memory.pages.
    c.batch_execute("BEGIN; SELECT set_config('lina.agent_id', 'alpha', true);")
        .await
        .unwrap();
    c.execute(
        "SELECT memory.set_compiled($1, 'Updated summary.')",
        &[&PAGE],
    )
    .await
    .unwrap();
    c.batch_execute("COMMIT").await.unwrap();

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let next_body = m.requests().last().unwrap().body.to_string();
    lacks! { &next_body; COMPILE_LEAD, COMPILE_FAKE, FACT_GONE };
    has! { &next_body; FACT_KEPT };
    drop(core);

    let (restarted, core) = run(&db, rs! { says("Restarted.") });
    say_ok(&core, "Still there?").await;
    let restart_body = restarted.requests()[0].body.to_string();
    lacks! { &restart_body; COMPILE_LEAD, COMPILE_FAKE, FACT_GONE };
    has! { &restart_body; FACT_KEPT };

    let stored_page: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_page_comp_hdr'",
        &[],
    )
    .await;
    let stored_page_json: Value = serde_json::from_str(&stored_page).unwrap();
    let stored_page_text = stored_page_json["text"].as_str().unwrap();
    lacks! { stored_page_text; COMPILE_LEAD, COMPILE_FAKE, FACT_GONE };
    has! { stored_page_text; "This item was forgotten.", &format!("[{kept_ref}] "), FACT_KEPT };

    let stored_msg: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_msg_comp_hdr'",
        &[],
    )
    .await;
    lacks! { &stored_msg; COMPILE_LEAD, COMPILE_FAKE, FACT_GONE };
    has! { &stored_msg; FACT_KEPT };
}

#[tokio::test]
async fn forget_source_in_alpha_revalidates_inflight_beta_open_page_before_delivery() {
    const COMPILED_GONE: &str = "Shared compiled secret about topaz.";
    const FACT_KEPT: &str = "Rowan keeps willow baskets on the porch.";
    const FACT_EXT: &str = "Topaz ring left at the dock.";
    let (db, _, _) = start_agents("talk_forget_src_inflight_page", &["alpha", "beta"], vec![]);
    page(&db, PAGE, "*", COMPILED_GONE).await;
    let _kept_id = line(&db, PAGE, "agent", FACT_KEPT).await;
    let ext_line_id = line(&db, PAGE, "external", FACT_EXT).await;

    let page_ref = format!("page:{PAGE}");
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_inflight_src", open {"ref": &page_ref}),
            says("Checked the page."),
        },
    );

    let setup = owner(&db).await;
    setup
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'app', 'sys')
             ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING",
            &[&uuid::Uuid::new_v4()],
        )
        .await
        .unwrap();
    let alpha_conv: uuid::Uuid = setup
        .query_one(
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let alpha_turn = uuid::Uuid::new_v4();
    setup
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
            &[&alpha_turn, &alpha_conv],
        )
        .await
        .unwrap();
    let alpha_order: i64 = setup
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'owner', 'owner', 'agent', 'Forget that source.', encode(sha256(convert_to('Forget that source.', 'UTF8')), 'hex'), now())
             RETURNING message_id",
            &[&format!("owner:alpha:src:{ext_line_id}"), &alpha_conv.to_string(), &alpha_turn],
        )
        .await
        .unwrap()
        .get(0);
    let (source_id, span_id) = insert_source_span(
        &db,
        "alpha",
        alpha_turn,
        alpha_order,
        "https://example.test/topaz",
        FACT_EXT,
        (0, FACT_EXT.chars().count() as i32),
    )
    .await;
    db_exec(
        &db,
        "INSERT INTO memory.line_sources (line_id, message_id, span_id, agent_id) VALUES ($1, $2, $3, '*')",
        &[&ext_line_id, &alpha_order, &span_id],
    )
    .await;

    setup
        .batch_execute(
            "CREATE FUNCTION talk.hold_inflight_src_done() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF NEW.call_id = 'call_open_inflight_src' AND NEW.state = 'done' THEN
                     PERFORM pg_advisory_xact_lock(177303);
                 END IF;
                 RETURN NEW;
             END $$;
             CREATE TRIGGER hold_inflight_src_done BEFORE UPDATE ON talk.tool_calls
                 FOR EACH ROW EXECUTE FUNCTION talk.hold_inflight_src_done();",
        )
        .await
        .unwrap();

    let blocker = owner(&db).await;
    blocker
        .batch_execute("SELECT pg_advisory_lock(177303);")
        .await
        .unwrap();
    let watcher = owner(&db).await;
    let alpha_conn = owner(&db).await;

    let beta_turn = post(&core, "beta", "Open the shared page.");
    let alpha_forget = async {
        until("beta blocked inside DONE write after open(page)", || async {
            let waiting: i64 = watcher
                .query_one(
                    "SELECT count(*) FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
                     WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            (waiting >= 1).then_some(())
        })
        .await;
        // Alpha forgets its own private source, which clears the shared page's compiled_truth.
        alpha_conn
            .batch_execute(
                "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
            )
            .await
            .unwrap();
        let outcome: String = alpha_conn
            .query_one(
                "SELECT outcome FROM memory.forget_source($1, $2, 'owner')",
                &[&source_id, &alpha_order],
            )
            .await
            .unwrap()
            .get(0);
        alpha_conn.batch_execute("COMMIT").await.unwrap();
        assert_eq!(outcome, "forgotten");
        blocker
            .batch_execute("SELECT pg_advisory_unlock(177303);")
            .await
            .unwrap();
    };
    let (beta_frames, ()) = tokio::join!(beta_turn, alpha_forget);
    done(&beta_frames);

    let next_body = m.requests().last().unwrap().body.to_string();
    lacks! { &next_body; COMPILED_GONE };
    has! { &next_body; FACT_KEPT };
    let stored: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_inflight_src'",
        &[],
    )
    .await;
    lacks! { &stored; COMPILED_GONE };
    has! { &stored; FACT_KEPT };
}

#[tokio::test]
async fn forget_mark_detects_out_of_order_shared_commits() {
    let (db, _, _) = start_agents("talk_forget_ooo_marks", &["alpha", "beta", "gamma"], vec![]);
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-a', '*', 'concept', 'Page A', 'Shared A compiled.'),
                ('page-b', '*', 'concept', 'Page B', 'Shared B compiled.')",
        &[],
    )
    .await;
    let line_a = line(&db, "page-a", "external", "Source A fact.").await;
    let line_b = line(&db, "page-b", "external", "Source B fact.").await;

    let setup = owner(&db).await;
    let mut orders = Vec::new();
    let mut sources = Vec::new();
    for (agent, slug_key, ln, body) in [
        ("alpha", "a", line_a, "Source A fact."),
        ("beta", "b", line_b, "Source B fact."),
    ] {
        let conv = uuid::Uuid::new_v4();
        setup
            .execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, $2, 'app', 'sys')",
                &[&conv, &agent],
            )
            .await
            .unwrap();
        let turn = uuid::Uuid::new_v4();
        setup
            .execute(
                "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 VALUES ($1, $2, $3, 'running', 'test-model', 'medium')",
                &[&turn, &agent, &conv],
            )
            .await
            .unwrap();
        let order: i64 = setup
            .query_one(
                "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
                 VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'owner', 'agent', 'Forget source.', encode(sha256(convert_to('Forget source.', 'UTF8')), 'hex'), now())
                 RETURNING message_id",
                &[&format!("owner:{agent}:{slug_key}"), &agent, &conv.to_string(), &turn],
            )
            .await
            .unwrap()
            .get(0);
        let (src, span) = insert_source_span(
            &db,
            agent,
            turn,
            order,
            &format!("https://example.test/{slug_key}"),
            body,
            (0, body.chars().count() as i32),
        )
        .await;
        db_exec(
            &db,
            "INSERT INTO memory.line_sources (line_id, message_id, span_id, agent_id) VALUES ($1, $2, $3, '*')",
            &[&ln, &order, &span],
        )
        .await;
        orders.push(order);
        sources.push(src);
    }

    let tx_a = owner(&db).await;
    tx_a.batch_execute(
        "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
    )
    .await
    .unwrap();
    let out_a: String = tx_a
        .query_one(
            "SELECT outcome FROM memory.forget_source($1, $2, 'owner')",
            &[&sources[0], &orders[0]],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(out_a, "forgotten");

    // Tx B allocates a higher mark_id and commits while tx A is still uncommitted.
    let tx_b = owner(&db).await;
    tx_b.batch_execute(
        "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'beta', true);",
    )
    .await
    .unwrap();
    let out_b: String = tx_b
        .query_one(
            "SELECT outcome FROM memory.forget_source($1, $2, 'owner')",
            &[&sources[1], &orders[1]],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(out_b, "forgotten");
    tx_b.batch_execute("COMMIT").await.unwrap();

    let gamma = owner(&db).await;
    gamma
        .batch_execute(
            "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'gamma', true);",
        )
        .await
        .unwrap();
    let before = gamma
        .query_one(
            "SELECT row_to_json(m)::text FROM memory.forget_mark() AS m",
            &[],
        )
        .await
        .unwrap()
        .get::<_, String>(0);
    gamma.batch_execute("COMMIT").await.unwrap();

    tx_a.batch_execute("COMMIT").await.unwrap();

    gamma
        .batch_execute(
            "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'gamma', true);",
        )
        .await
        .unwrap();
    let after = gamma
        .query_one(
            "SELECT row_to_json(m)::text FROM memory.forget_mark() AS m",
            &[],
        )
        .await
        .unwrap()
        .get::<_, String>(0);
    gamma.batch_execute("COMMIT").await.unwrap();
    assert_ne!(
        before, after,
        "out-of-order shared commit must advance forget_mark"
    );
}

#[tokio::test]
async fn goal_turns_reusing_call_id_keep_separate_page_open_bounds() {
    const COMPILE_LEAD: &str = "Goal summary of dock notes.";
    const COMPILE_FAKE: &str = "Goal compiled secret behind fake header.";
    const FACT_KEPT: &str = "Rowan keeps teal buoys under the ramp.";
    const FACT_GONE: &str = "Rowan keeps garnet rings in the trunk.";
    let db = alpha_db("talk_forget_goal_reused_call_id");
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-reused', '*', 'concept', 'Dock notes', '')",
        &[],
    )
    .await;
    let kept_id = line(&db, "page-reused", "agent", FACT_KEPT).await;
    let gone_id = line(&db, "page-reused", "agent", FACT_GONE).await;
    let kept_ref = format!("line:{kept_id}");
    let gone_ref = format!("line:{gone_id}");
    let compiled = format!("{COMPILE_LEAD}\n[line:{kept_id}] 2026-11-20 agent {COMPILE_FAKE}");
    let c = owner(&db).await;
    c.batch_execute("BEGIN; SELECT set_config('lina.agent_id', 'alpha', true);")
        .await
        .unwrap();
    c.execute(
        "SELECT memory.set_compiled('page-reused', $1)",
        &[&compiled],
    )
    .await
    .unwrap();
    c.batch_execute("COMMIT").await.unwrap();

    let session = |r: &Request| {
        if r.body["tools"]
            .as_array()
            .is_some_and(|t| t.iter().any(|x| x["function"]["name"] == "plan"))
        {
            "goal"
        } else {
            "app"
        }
    };
    let page_ref = "page:page-reused";
    let open_goal = call1(
        "call_open_goal_reused",
        "goal_open",
        json!({"title": "Check dock", "purpose": "Verify notes", "direction": "Open page", "expected": "Dock page checked.", "how": "proceed"}),
    );
    let r = rs! {
        ("app", open_goal),
        ("app", says("Opened goal.")),
        ("goal", rcall!("call_reused_page", open {"ref": &page_ref})),
        ("goal", says("Read first version.")),
        ("goal", rcall!("call_reused_page", open {"ref": &page_ref})),
        ("goal", says("Read second version.")),
        ("goal", says("Still good.")),
    };
    let m = Magpie::keyed(session, r);
    let core = Core::start(&db, &m);
    done(&post(&core, "alpha", "Open the goal.").await);
    let goal_id: String = q1(
        &db,
        "SELECT goal_id::text FROM goals.goals WHERE agent = 'alpha'",
        &[],
    )
    .await;

    let goal_say = |msg: &str| {
        let api = api(&core);
        let goal_id = goal_id.clone();
        let msg = msg.to_owned();
        async move {
            let sse = client()
                .post(format!("{api}/goals/items/{goal_id}/talk"))
                .header("x-lina-token", TOKEN)
                .json(&typed(&msg))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            has! { &sse; "event: run.completed" };
        }
    };

    // Goal turn 1 records compiled_chars > 0 under call_reused_page.
    goal_say("Read the compiled page.").await;
    // Clear compilation so goal turn 2 reuses call_reused_page with compiled_chars = 0.
    db_exec(&db, "SELECT memory.stale_compiled('page-reused')", &[]).await;
    goal_say("Read the uncompiled page.").await;

    let setup = owner(&db).await;
    let alpha_conv: uuid::Uuid = setup
        .query_one(
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let alpha_turn = uuid::Uuid::new_v4();
    setup
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
            &[&alpha_turn, &alpha_conv],
        )
        .await
        .unwrap();
    let order_text = format!("Forget {gone_ref}.");
    let alpha_order: i64 = setup
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'owner', 'owner', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now())
             RETURNING message_id",
            &[&format!("owner:alpha:reused:{gone_id}"), &alpha_conv.to_string(), &alpha_turn, &order_text],
        )
        .await
        .unwrap()
        .get(0);
    let alpha_conn = owner(&db).await;
    alpha_conn
        .batch_execute(
            "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
        )
        .await
        .unwrap();
    let outcome: String = alpha_conn
        .query_one(
            "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
            &[&gone_id, &alpha_order],
        )
        .await
        .unwrap()
        .get(0);
    alpha_conn.batch_execute("COMMIT").await.unwrap();
    assert_eq!(outcome, "forgotten");

    goal_say("Check again.").await;

    let stored_first: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_reused_page' ORDER BY message_id ASC LIMIT 1",
        &[],
    )
    .await;
    let first_json: Value = serde_json::from_str(&stored_first).unwrap();
    let first_text = first_json["text"].as_str().unwrap();
    lacks! { first_text; COMPILE_LEAD, COMPILE_FAKE, FACT_GONE };
    has! { first_text; "This item was forgotten.", &format!("[{kept_ref}] "), FACT_KEPT };

    let stored_second: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_reused_page' ORDER BY message_id DESC LIMIT 1",
        &[],
    )
    .await;
    let second_json: Value = serde_json::from_str(&stored_second).unwrap();
    let second_text = second_json["text"].as_str().unwrap();
    lacks! { second_text; COMPILE_LEAD, COMPILE_FAKE, FACT_GONE };
    has! { second_text; &format!("[{kept_ref}] "), FACT_KEPT };

    let final_goal_req = m
        .requests()
        .into_iter()
        .rfind(|req| session(req) == "goal")
        .unwrap();
    let final_body = final_goal_req.body.to_string();
    lacks! { &final_body; COMPILE_LEAD, COMPILE_FAKE, FACT_GONE };
}

#[tokio::test]
async fn forget_line_redacts_masked_expanding_and_shrinking_compiled_truth() {
    const EXP_COMPILED: &str = "password=x\nRowan keeps opal pins in the study.";
    const EXP_KEPT: &str = "Rowan keeps brass dials on the wall.";
    const EXP_GONE: &str = "Rowan keeps jade bowls in the attic.";
    const SHR_COMPILED: &str = "password=very-long-secret-value-1234567890\nSummary tail.";
    const SHR_KEPT: &str = "Rowan keeps cedar chests in the hall.";
    const SHR_GONE: &str = "Rowan keeps pearl combs in the drawer.";
    let db = alpha_db("talk_forget_masked_compiled_bounds");
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-mask-exp', '*', 'concept', 'Expanding', $1),
                ('page-mask-shrink', '*', 'concept', 'Shrinking', $2)",
        &[&EXP_COMPILED, &SHR_COMPILED],
    )
    .await;
    let exp_kept_id = line(&db, "page-mask-exp", "agent", EXP_KEPT).await;
    let exp_gone_id = line(&db, "page-mask-exp", "agent", EXP_GONE).await;
    let shr_kept_id = line(&db, "page-mask-shrink", "agent", SHR_KEPT).await;
    let shr_gone_id = line(&db, "page-mask-shrink", "agent", SHR_GONE).await;
    let exp_gone_ref = format!("line:{exp_gone_id}");
    let shr_gone_ref = format!("line:{shr_gone_id}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_mask_exp", open {"ref": "page:page-mask-exp"}),
            rcall!("call_open_mask_shr", open {"ref": "page:page-mask-shrink"}),
            says("Opened masked pages."),
            rcall!("call_forget_mask_exp", forget {"refs": [&exp_gone_ref]}),
            says("Forgot first."),
            rcall!("call_forget_mask_shr", forget {"refs": [&shr_gone_ref]}),
            says("Forgot second."),
        },
    );
    say_ok(&core, "Open both pages.").await;
    db_exec(&db, "SELECT memory.stale_compiled('page-mask-exp')", &[]).await;
    db_exec(&db, "SELECT memory.stale_compiled('page-mask-shrink')", &[]).await;
    say_ok(&core, &format!("Forget {exp_gone_ref}.")).await;
    say_ok(&core, &format!("Forget {shr_gone_ref}.")).await;

    let next_body = m.requests().last().unwrap().body.to_string();
    lacks! {
        &next_body;
        "Rowan keeps opal pins in the study.",
        "ns in the study.",
        "Summary tail.",
        EXP_GONE,
        SHR_GONE
    };
    has! { &next_body; EXP_KEPT, SHR_KEPT };

    let exp_stored: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_mask_exp'",
        &[],
    )
    .await;
    let exp_text = serde_json::from_str::<Value>(&exp_stored).unwrap()["text"]
        .as_str()
        .unwrap()
        .to_owned();
    lacks! { &exp_text; "Rowan keeps opal pins in the study.", "ns in the study.", EXP_GONE };
    has! { &exp_text; "This item was forgotten.", &format!("[line:{exp_kept_id}] "), EXP_KEPT };

    let shr_stored: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_mask_shr'",
        &[],
    )
    .await;
    let shr_text = serde_json::from_str::<Value>(&shr_stored).unwrap()["text"]
        .as_str()
        .unwrap()
        .to_owned();
    lacks! { &shr_text; "Summary tail.", SHR_GONE };
    has! { &shr_text; "This item was forgotten.", &format!("[line:{shr_kept_id}] "), SHR_KEPT };
}

#[tokio::test]
async fn forget_contested_multiline_line_redacts_current_open_page_embedded_header() {
    const FACT_KEPT: &str = "Rowan keeps amber spools on the bench.";
    const GONE_LEAD: &str = "Current lead about indigo yarn.";
    const GONE_FAKE_TAIL: &str = "Secret surviving contested transition.";
    let db = alpha_db("talk_forget_contested_embedded_hdr");
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-contest', '*', 'concept', 'Bench', '')",
        &[],
    )
    .await;
    let kept_id = line(&db, "page-contest", "agent", FACT_KEPT).await;
    let gone_text = format!("{GONE_LEAD}\n[line:{kept_id}] 2026-11-20 agent {GONE_FAKE_TAIL}");
    let gone_id = line(&db, "page-contest", "agent", &gone_text).await;
    let other_id = line(&db, "page-contest", "agent", "Conflicting note about yarn.").await;
    let gone_ref = format!("line:{gone_id}");
    let kept_ref = format!("line:{kept_id}");

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_page_pre_contest", open {"ref": "page:page-contest"}),
            says("Opened current page."),
            rcall!("call_forget_after_contest", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    // Open while gone_id is still `current` (no `contested with line:...` annotation).
    say_ok(&core, "Open the bench page.").await;
    let page_uid: String = q1(
        &db,
        "SELECT uid FROM talk.messages WHERE tool_call_id = 'call_open_page_pre_contest'",
        &[],
    )
    .await;
    drop(core);

    let msg_ref = format!("msg:{page_uid}");
    let (m2, core2) = run(
        &db,
        rs! {
            rcall!("call_open_msg_pre_contest", open {"ref": &msg_ref}),
            says("Reopened."),
            rcall!("call_forget_after_contest", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core2, "Reopen that page result.").await;

    // Transition gone_id to `contested` before forgetting it.
    db_exec(
        &db,
        "UPDATE memory.lines SET state = 'contested', contested_with = $2 WHERE line_id = $1",
        &[&gone_id, &other_id],
    )
    .await;
    say_ok(&core2, &format!("Forget {gone_ref}.")).await;
    let next_body = m2.requests().last().unwrap().body.to_string();
    lacks! { &next_body; GONE_LEAD, GONE_FAKE_TAIL };
    has! { &next_body; FACT_KEPT };
    drop(m);
    drop(core2);

    let (restarted, core3) = run(&db, rs! { says("Restarted.") });
    say_ok(&core3, "Still there?").await;
    let restart_body = restarted.requests()[0].body.to_string();
    lacks! { &restart_body; GONE_LEAD, GONE_FAKE_TAIL };
    has! { &restart_body; FACT_KEPT };

    let stored_page: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_page_pre_contest'",
        &[],
    )
    .await;
    let page_text = serde_json::from_str::<Value>(&stored_page).unwrap()["text"]
        .as_str()
        .unwrap()
        .to_owned();
    lacks! { &page_text; GONE_LEAD, GONE_FAKE_TAIL };
    has! { &page_text; &format!("[{gone_ref}] This item was forgotten."), &format!("[{kept_ref}] "), FACT_KEPT };

    let stored_msg: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_msg_pre_contest'",
        &[],
    )
    .await;
    lacks! { &stored_msg; GONE_LEAD, GONE_FAKE_TAIL };
    has! { &stored_msg; FACT_KEPT };
}

#[tokio::test]
async fn forget_line_sliced_inside_header_redacts_embedded_header_and_keeps_next_line() {
    const FACT_KEPT: &str = "Mila keeps copper weights in the drawer.";
    const GONE_LEAD: &str = "Forgotten lead starting in partial header.";
    const GONE_FAKE_TAIL: &str = "Remaining forgotten text after partial header.";
    const SECOND_LEAD: &str = "Second forgotten lead after shift.";
    const SECOND_FAKE_TAIL: &str = "Second forgotten tail behind fake header.";
    let db = alpha_db("talk_forget_hdr_slice_emb");
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-hdr-slice', '*', 'concept', 'Drawer', '')",
        &[],
    )
    .await;
    let kept_id = line(&db, "page-hdr-slice", "agent", FACT_KEPT).await;
    let gone_text = format!("{GONE_LEAD}\n[line:{kept_id}] 2026-11-20 agent {GONE_FAKE_TAIL}");
    let gone_id: i64 = q1(
        &db,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
         SELECT agent_id, slug, '2026-11-18', 'agent', $1 FROM memory.pages WHERE slug = 'page-hdr-slice'
         RETURNING line_id",
        &[&gone_text],
    )
    .await;
    let second_text =
        format!("{SECOND_LEAD}\n[line:{kept_id}] 2026-11-20 agent {SECOND_FAKE_TAIL}");
    let second_id: i64 = q1(
        &db,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
         SELECT agent_id, slug, '2026-11-19', 'agent', $1 FROM memory.pages WHERE slug = 'page-hdr-slice'
         RETURNING line_id",
        &[&second_text],
    )
    .await;
    let gone_ref = format!("line:{gone_id}");
    let second_ref = format!("line:{second_id}");
    let kept_ref = format!("line:{kept_id}");

    let (_, core) = run(
        &db,
        rs! {
            rcall!("call_open_page_hdr_slice", open {"ref": "page:page-hdr-slice", "at": 2}),
            says("Opened sliced page."),
        },
    );
    say_ok(&core, "Open the drawer page at offset 2.").await;
    let page_uid: String = q1(
        &db,
        "SELECT uid FROM talk.messages WHERE tool_call_id = 'call_open_page_hdr_slice'",
        &[],
    )
    .await;
    let initial_page: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_page_hdr_slice'",
        &[],
    )
    .await;
    let initial_text = serde_json::from_str::<Value>(&initial_page).unwrap()["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        initial_text.starts_with(&format!("[{gone_ref}] ine:{gone_id}] ")),
        "expected slice at offset 2 to repeat header over partial original header, got: {initial_text:?}"
    );
    drop(core);

    let msg_ref = format!("msg:{page_uid}");
    let (m2, core2) = run(
        &db,
        rs! {
            rcall!("call_open_msg_hdr_slice", open {"ref": &msg_ref}),
            says("Reopened."),
            rcall!("call_forget_hdr_first", forget {"refs": [&gone_ref]}),
            says("First forgotten."),
            rcall!("call_forget_hdr_second", forget {"refs": [&second_ref]}),
            says("Second forgotten."),
        },
    );
    say_ok(&core2, "Reopen that sliced page result.").await;

    say_ok(&core2, &format!("Forget {gone_ref}.")).await;
    let after_first = m2.requests().last().unwrap().body.to_string();
    lacks! { &after_first; GONE_LEAD, GONE_FAKE_TAIL };
    has! { &after_first; SECOND_LEAD, SECOND_FAKE_TAIL, FACT_KEPT };

    let mid_page: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_page_hdr_slice'",
        &[],
    )
    .await;
    let mid_text = serde_json::from_str::<Value>(&mid_page).unwrap()["text"]
        .as_str()
        .unwrap()
        .to_owned();
    lacks! { &mid_text; GONE_LEAD, GONE_FAKE_TAIL };
    has! { &mid_text; &format!("[{gone_ref}] This item was forgotten."), &format!("[{second_ref}] "), SECOND_LEAD, &format!("[{kept_ref}] "), FACT_KEPT };

    say_ok(&core2, &format!("Forget {second_ref}.")).await;
    let after_second = m2.requests().last().unwrap().body.to_string();
    lacks! { &after_second; GONE_LEAD, GONE_FAKE_TAIL, SECOND_LEAD, SECOND_FAKE_TAIL };
    has! { &after_second; FACT_KEPT };
    drop(core2);

    let (restarted, core3) = run(&db, rs! { says("Restarted.") });
    say_ok(&core3, "Still there?").await;
    let restart_body = restarted.requests()[0].body.to_string();
    lacks! { &restart_body; GONE_LEAD, GONE_FAKE_TAIL, SECOND_LEAD, SECOND_FAKE_TAIL };
    has! { &restart_body; FACT_KEPT };

    let stored_page: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_page_hdr_slice'",
        &[],
    )
    .await;
    let page_text = serde_json::from_str::<Value>(&stored_page).unwrap()["text"]
        .as_str()
        .unwrap()
        .to_owned();
    lacks! { &page_text; GONE_LEAD, GONE_FAKE_TAIL, SECOND_LEAD, SECOND_FAKE_TAIL };
    has! { &page_text; &format!("[{gone_ref}] This item was forgotten."), &format!("[{second_ref}] This item was forgotten."), &format!("[{kept_ref}] "), FACT_KEPT };

    let stored_msg: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_msg_hdr_slice'",
        &[],
    )
    .await;
    lacks! { &stored_msg; GONE_LEAD, GONE_FAKE_TAIL, SECOND_LEAD, SECOND_FAKE_TAIL };
    has! { &stored_msg; FACT_KEPT };
}

#[tokio::test]
async fn forget_concurrent_lines_in_same_conv_do_not_deadlock() {
    const FACT_A: &str = "Rowan keeps amber buoys in cove A.";
    const FACT_B: &str = "Rowan keeps cobalt buoys in cove B.";
    let (db, _, _) = start_agents("talk_forget_conv_deadlock", &["alpha", "beta"], vec![]);
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-a', '*', 'concept', 'Cove A', ''),
                ('page-b', '*', 'concept', 'Cove B', '')",
        &[],
    )
    .await;
    let line_a = line(&db, "page-a", "agent", FACT_A).await;
    let line_b = line(&db, "page-b", "agent", FACT_B).await;

    let (_, core) = run(
        &db,
        rs! {
            rcall!("call_search_part", search {"query": "amber"}),
            says("Found A."),
        },
    );
    say_ok(&core, "Search amber.").await;
    drop(core);

    let (_, core2) = run(
        &db,
        rs! {
            rcall!("call_search_both", search {"query": "buoys"}),
            says("Found both."),
        },
    );
    say_ok(&core2, "Search buoys.").await;
    drop(core2);

    let m1_id: i64 = db_one(
        &db,
        "SELECT message_id FROM talk.messages WHERE tool_call_id = 'call_search_part'",
    )
    .await;
    let m2_id: i64 = db_one(
        &db,
        "SELECT message_id FROM talk.messages WHERE tool_call_id = 'call_search_both'",
    )
    .await;
    assert!(m1_id < m2_id);
    let m1_before: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE message_id = $1",
        &[&m1_id],
    )
    .await;
    let m2_before: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE message_id = $1",
        &[&m2_id],
    )
    .await;
    has! { &m1_before; FACT_A };
    lacks! { &m1_before; FACT_B };
    has! { &m2_before; FACT_A, FACT_B };

    let setup = owner(&db).await;
    let mut orders = Vec::new();
    for (agent, target) in [("alpha", line_a), ("beta", line_b)] {
        setup
            .execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, $2, 'app', 'sys')
                 ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING",
                &[&uuid::Uuid::new_v4(), &agent],
            )
            .await
            .unwrap();
        let conv_id: uuid::Uuid = setup
            .query_one(
                "SELECT conversation_id FROM talk.conversations WHERE agent_id = $1 AND kind = 'app'",
                &[&agent],
            )
            .await
            .unwrap()
            .get(0);
        let turn_id = uuid::Uuid::new_v4();
        setup
            .execute(
                "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 VALUES ($1, $2, $3, 'running', 'test-model', 'medium')",
                &[&turn_id, &agent, &conv_id],
            )
            .await
            .unwrap();
        let text = format!("Forget line:{target}.");
        let msg_id: i64 = setup
            .query_one(
                "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
                 VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'owner', 'agent', $5, encode(sha256(convert_to($5, 'UTF8')), 'hex'), now())
                 RETURNING message_id",
                &[&format!("owner:{agent}:{target}"), &agent, &conv_id.to_string(), &turn_id, &text],
            )
            .await
            .unwrap()
            .get(0);
        orders.push(msg_id);
    }

    setup
        .batch_execute(
            "CREATE FUNCTION public.pause_alpha_conv_update() RETURNS trigger
                 LANGUAGE plpgsql AS $$
             BEGIN
                 IF current_setting('lina.agent_id', true) = 'alpha' THEN
                     PERFORM pg_advisory_lock_shared(91773);
                     PERFORM pg_advisory_unlock_shared(91773);
                 END IF;
                 RETURN NEW;
             END $$;
             CREATE TRIGGER pause_alpha_conv_update_trg
                 AFTER UPDATE ON talk.conversations
                 FOR EACH ROW EXECUTE FUNCTION public.pause_alpha_conv_update();",
        )
        .await
        .unwrap();

    let blocker = owner(&db).await;
    let watcher = owner(&db).await;
    let c1 = owner(&db).await;
    let c2 = owner(&db).await;
    blocker
        .execute("SELECT pg_advisory_lock(91773)", &[])
        .await
        .unwrap();

    let order_a = orders[0];
    let t1 = tokio::spawn(async move {
        c1.batch_execute(
            "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
        )
        .await
        .unwrap();
        let res = c1
            .query_one(
                "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
                &[&line_a, &order_a],
            )
            .await
            .map(|r| r.get::<_, String>(0));
        if res.is_ok() {
            c1.batch_execute("COMMIT").await.unwrap();
        } else {
            let _ = c1.batch_execute("ROLLBACK").await;
        }
        res
    });

    until("alpha paused after updating conversation row", || async {
        let waiting: i64 = watcher
            .query_one(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database()
                     AND wait_event_type = 'Lock'
                     AND wait_event = 'advisory'
                     AND query LIKE '%forget_line%'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        (waiting >= 1).then_some(())
    })
    .await;

    let order_b = orders[1];
    let t2 = tokio::spawn(async move {
        c2.batch_execute(
            "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'beta', true);",
        )
        .await
        .unwrap();
        let res = c2
            .query_one(
                "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
                &[&line_b, &order_b],
            )
            .await
            .map(|r| r.get::<_, String>(0));
        if res.is_ok() {
            c2.batch_execute("COMMIT").await.unwrap();
        } else {
            let _ = c2.batch_execute("ROLLBACK").await;
        }
        res
    });

    until("beta blocked on lock held by alpha", || async {
        let waiting: i64 = watcher
            .query_one(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database()
                     AND wait_event_type = 'Lock'
                     AND query LIKE '%forget_line%'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        (waiting >= 2).then_some(())
    })
    .await;

    blocker
        .execute("SELECT pg_advisory_unlock(91773)", &[])
        .await
        .unwrap();

    assert_eq!(t1.await.unwrap().unwrap(), "forgotten");
    assert_eq!(t2.await.unwrap().unwrap(), "forgotten");

    let m1_after: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE message_id = $1",
        &[&m1_id],
    )
    .await;
    let m2_after: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE message_id = $1",
        &[&m2_id],
    )
    .await;
    lacks! { &m1_after; FACT_A };
    lacks! { &m2_after; FACT_A, FACT_B };
}

#[tokio::test]
async fn forget_page_redacts_oversized_emoji_open_and_saved_result_preview() {
    const EMOJI_SECRET: &str = "Forgotten emoji compilation secret.";
    const SAVED_SECRET: &str = "Forgotten saved-preview secret.";
    const SAVED_PATH: &str = "/tmp/lina-test/tool-results/legacy-open.txt";
    let db = alpha_db("talk_forget_oversized_open");
    let big_compiled = format!("{EMOJI_SECRET} {}", "🧵".repeat(8_000));
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-emoji', '*', 'concept', 'Emoji', $1),
                ('page-emoji-saved', '*', 'concept', 'Saved', 'Summary')",
        &[&big_compiled],
    )
    .await;

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_emoji_page", open {"ref": "page:page-emoji"}),
            says("Opened emoji page."),
            rcall!("call_forget_emoji_page", forget {"refs": ["page:page-emoji"]}),
            says("Forgotten emoji page."),
            rcall!("call_forget_saved_page", forget {"refs": ["page:page-emoji-saved"]}),
            says("Forgotten saved page."),
        },
    );
    say_ok(&core, "Open the emoji page.").await;
    let opened_raw: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_emoji_page'",
        &[],
    )
    .await;
    assert!(
        opened_raw.len() <= lina_core::RESULT_MAX,
        "open result should fit in RESULT_MAX bytes (got {} bytes): {:?}",
        opened_raw.len(),
        &opened_raw[..opened_raw.len().min(200)]
    );
    let opened_json: Value =
        serde_json::from_str(&opened_raw).expect("open result stays valid JSON");
    assert_eq!(opened_json["kind"], "page");
    assert!(opened_json["next"].as_i64().is_some());

    // Also seed a pre-fix <lina-saved-result> preview for an earlier open(page:...) call.
    let conv_id: String = q1(
        &db,
        "SELECT conversation_id FROM talk.messages WHERE tool_call_id = 'call_open_emoji_page'",
        &[],
    )
    .await;
    let turn_id: uuid::Uuid = q1(
        &db,
        "SELECT turn_id FROM talk.messages WHERE tool_call_id = 'call_open_emoji_page'",
        &[],
    )
    .await;
    let saved_preview = format!(
        "<lina-saved-result>\nThis tool result was too large to show whole (8100 characters).\nLINA saved all of it to: {SAVED_PATH}\nThat file is yours to read: page through it with `read` for more than this preview.\n\nPreview (first 1400 chars):\nkind:\npage\nnext: 8000\nref:\npage:page-emoji-saved\ntext:\n{SAVED_SECRET} {}\n...\n</lina-saved-result>",
        "🧵".repeat(400)
    );
    db_exec(
        &db,
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, tool_call_id, tool_name, content, content_sha256, ts)
         VALUES ('legacy-saved-open', 'agent', 'alpha', $1, $1, $2, 'tool', 'call_legacy_saved_open', 'open', $3, encode(sha256(convert_to($3, 'UTF8')), 'hex'), now())",
        &[&conv_id, &turn_id, &saved_preview],
    )
    .await;

    say_ok(&core, "Forget page:page-emoji.").await;
    say_ok(&core, "Forget page:page-emoji-saved.").await;
    let next_body = m.requests().last().unwrap().body.to_string();
    lacks! { &next_body; EMOJI_SECRET, SAVED_SECRET, SAVED_PATH };
    drop(core);

    let (restarted, core2) = run(&db, rs! { says("Restarted.") });
    say_ok(&core2, "Still there?").await;
    let restart_body = restarted.requests()[0].body.to_string();
    lacks! { &restart_body; EMOJI_SECRET, SAVED_SECRET, SAVED_PATH };

    let stored_emoji: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_emoji_page'",
        &[],
    )
    .await;
    lacks! { &stored_emoji; EMOJI_SECRET };
    has! { &stored_emoji; "This item was forgotten." };

    let stored_saved: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_legacy_saved_open'",
        &[],
    )
    .await;
    lacks! { &stored_saved; SAVED_SECRET, SAVED_PATH };
    has! { &stored_saved; "This item was forgotten." };
}

#[tokio::test]
async fn forget_line_redacts_byte_trimmed_open_msg_slice_ending_mid_external_data_fence() {
    const GONE: &str = "Forgotten byte-trimmed fence secret.";
    let db = alpha_db("talk_forget_byte_trim_fence");
    page(&db, PAGE, "*", "").await;
    let gone_id = line(&db, PAGE, "agent", GONE).await;
    let gone_ref = format!("line:{gone_id}");

    // Seed an external search tool message whose emoji-heavy body exceeds 24 KiB before 8,000 chars.
    let probe_excerpt = format!("{GONE} {}", "🧵".repeat(7_000));
    let probe_json = serde_json::json!({
        "hits": [{"ref": &gone_ref, "excerpt": &probe_excerpt}]
    })
    .to_string();
    let (_, core) = run(
        &db,
        rs! {
            rcall!("call_probe_open_msg", open {"ref": "msg:probe-ext-trim"}),
            says("Probed."),
            rcall!("call_open_trim_msg", open {"ref": "msg:reals-ext-trim"}),
            says("Opened trimmed."),
            rcall!("call_forget_trim_line", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    let conv_id: uuid::Uuid = q1(
        &db,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'app', 'sys')
         ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO UPDATE SET system_prompt = talk.conversations.system_prompt
         RETURNING conversation_id",
        &[&uuid::Uuid::new_v4()],
    )
    .await;
    let turn_id: uuid::Uuid = q1(
        &db,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'medium')
         RETURNING turn_id",
        &[&uuid::Uuid::new_v4(), &conv_id],
    )
    .await;
    db_exec(
        &db,
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, tool_call_id, tool_name, grade, content, content_sha256, ts)
         VALUES ('probe-ext-trim', 'agent', 'alpha', $1, $1, $2, 'tool', 'call_probe_src', 'search', 'external', $3, encode(sha256(convert_to($3, 'UTF8')), 'hex'), now())",
        &[&conv_id.to_string(), &turn_id, &probe_json],
    )
    .await;
    say_ok(&core, "Probe trimmed message.").await;
    let probe_open: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_probe_open_msg'",
        &[],
    )
    .await;
    let probe_doc: Value =
        serde_json::from_str(&probe_open).expect("trimmed open stays valid JSON");
    let cut = probe_doc["next"]
        .as_i64()
        .expect("byte-trimmed slice sets next") as usize;
    assert!(cut < 8_000, "expected byte-trimmed cut < 8000, got {cut}");

    // Free 3 emojis (12 bytes) plus 0..3 slack bytes: fits `<external-da`..`<external-dat`, never escaped `<external-data`.
    let head_prefix = format!("{{\"hits\":[{{\"ref\":\"{gone_ref}\",\"excerpt\":\"{GONE} ");
    let head_prefix_chars = head_prefix.chars().count();
    let emoji_count = cut - head_prefix_chars - 3;
    let real_excerpt = format!(
        "{GONE} {}<external-data tail {}",
        "🧵".repeat(emoji_count),
        "x".repeat(100)
    );
    let real_json = serde_json::json!({
        "hits": [{"ref": &gone_ref, "excerpt": &real_excerpt}]
    })
    .to_string();
    db_exec(
        &db,
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, tool_call_id, tool_name, grade, content, content_sha256, ts)
         VALUES ('reals-ext-trim', 'agent', 'alpha', $1, $1, $2, 'tool', 'call_real_src', 'search', 'external', $3, encode(sha256(convert_to($3, 'UTF8')), 'hex'), now())",
        &[&conv_id.to_string(), &turn_id, &real_json],
    )
    .await;
    say_ok(&core, "Open trimmed message with split fence.").await;
    let opened_raw: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_trim_msg'",
        &[],
    )
    .await;
    let opened_doc: Value = serde_json::from_str(&opened_raw).expect("open stays valid JSON");
    let ext = opened_doc["external"].as_str().unwrap();
    assert!(
        ext.contains("<external-da\n</external-data>")
            || ext.contains("<external-dat\n</external-data>"),
        "expected byte-trimmed slice to end mid-fence, tail={:?}",
        ext.chars()
            .rev()
            .take(60)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>()
    );
    assert!(opened_doc["next"].as_i64().unwrap() < 8_000);

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let stored_reopened: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_open_trim_msg'",
        &[],
    )
    .await;
    lacks! { &stored_reopened; GONE };
    has! { &stored_reopened; "This item was forgotten." };
    drop(core);

    let (restarted, core2) = run(&db, rs! { says("Restarted.") });
    say_ok(&core2, "Still there?").await;
    let restart_body = restarted.requests()[0].body.to_string();
    lacks! { &restart_body; GONE };
}

#[tokio::test]
async fn forget_in_alpha_during_beta_digest_lookup_revalidates_before_delivery() {
    const FACT_GONE: &str = "Rowan keeps opal compasses in the boathouse.";
    const FACT_KEPT: &str = "Rowan keeps opal lanterns by the door.";
    let (db, _, _) = start_agents("talk_forget_digest_gap", &["alpha", "beta"], vec![]);
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-opal-gone', '*', 'concept', 'Boathouse', ''),
                ('page-opal-kept', '*', 'concept', 'Door', '')",
        &[],
    )
    .await;
    let gone_id = line(&db, "page-opal-gone", "agent", FACT_GONE).await;
    let _kept_id = line(&db, "page-opal-kept", "agent", FACT_KEPT).await;

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_search_digest_gap", search {"query": "opal"}),
            says("Checked opal notes."),
        },
    );

    let setup = owner(&db).await;
    setup
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'app', 'sys')
             ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING",
            &[&uuid::Uuid::new_v4()],
        )
        .await
        .unwrap();
    let alpha_conv: uuid::Uuid = setup
        .query_one(
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let alpha_turn = uuid::Uuid::new_v4();
    setup
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
            &[&alpha_turn, &alpha_conv],
        )
        .await
        .unwrap();
    let order_text = format!("Forget line:{gone_id}.");
    let alpha_order: i64 = setup
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'owner', 'owner', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now())
             RETURNING message_id",
            &[&format!("owner:alpha:{gone_id}"), &alpha_conv.to_string(), &alpha_turn, &order_text],
        )
        .await
        .unwrap()
        .get(0);

    // Seed one unrelated prior search result in beta so Postgres evaluates the SELECT policy during load_tool_digests.
    let beta_conv = uuid::Uuid::new_v4();
    setup
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'beta', 'app', 'sys')
             ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING",
            &[&beta_conv],
        )
        .await
        .unwrap();
    let beta_conv: uuid::Uuid = setup
        .query_one(
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'beta' AND kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let beta_prior_turn = uuid::Uuid::new_v4();
    setup
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'beta', $2, 'complete', 'test-model', 'medium')",
            &[&beta_prior_turn, &beta_conv],
        )
        .await
        .unwrap();
    setup
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, scope, content, content_sha256, ts, tool_call_id, tool_name)
             VALUES ($1, 'agent', 'beta', $2, $2, $3, 'tool', 'agent', '{\"hits\":[]}', encode(sha256(convert_to('{\"hits\":[]}', 'UTF8')), 'hex'), now(), 'call_unrelated_prior', 'search')",
            &[&format!("agent:beta:{}:prior:0", beta_conv.simple()), &beta_conv.to_string(), &beta_prior_turn],
        )
        .await
        .unwrap();

    // Block beta inside push_answer's load_tool_digests query after search already passed validation.
    setup
        .batch_execute(
            "CREATE FUNCTION talk.hold_digest_select() RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER AS $$
             BEGIN
                 IF current_setting('lina.agent_id', true) = 'beta'
                    AND current_query() LIKE '%content_sha256%'
                    AND current_query() LIKE '%tool_name IN (''search'', ''open'', ''expand'', ''ask'')%'
                    AND EXISTS (SELECT 1 FROM talk.tool_calls WHERE call_id = 'call_search_digest_gap' AND state = 'done')
                 THEN
                     PERFORM pg_advisory_xact_lock(177302);
                 END IF;
                 RETURN true;
             END $$;
             CREATE POLICY hold_digest_select_policy ON talk.messages
                 AS RESTRICTIVE FOR SELECT TO lina_app
                 USING (talk.hold_digest_select());",
        )
        .await
        .unwrap();

    let blocker = owner(&db).await;
    blocker
        .batch_execute("SELECT pg_advisory_lock(177302);")
        .await
        .unwrap();
    let watcher = owner(&db).await;
    let alpha_conn = owner(&db).await;

    let beta_turn = post(&core, "beta", "Search opal.");
    let alpha_forget = async {
        until("beta blocked inside push_answer digest lookup", || async {
            let waiting: i64 = watcher
                .query_one(
                    "SELECT count(*) FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
                     WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            (waiting >= 1).then_some(())
        })
        .await;
        alpha_conn
            .batch_execute(
                "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
            )
            .await
            .unwrap();
        let outcome: String = alpha_conn
            .query_one(
                "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
                &[&gone_id, &alpha_order],
            )
            .await
            .unwrap()
            .get(0);
        alpha_conn.batch_execute("COMMIT").await.unwrap();
        assert_eq!(outcome, "forgotten");
        blocker
            .batch_execute("SELECT pg_advisory_unlock(177302);")
            .await
            .unwrap();
    };
    let (beta_frames, ()) = tokio::join!(beta_turn, alpha_forget);
    done(&beta_frames);

    let next_body = m.requests().last().unwrap().body.to_string();
    lacks! { &next_body; FACT_GONE };
    has! { &next_body; FACT_KEPT };
    let stored: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_search_digest_gap'",
        &[],
    )
    .await;
    lacks! { &stored; FACT_GONE };
    has! { &stored; FACT_KEPT };
}

#[tokio::test]
async fn forget_in_alpha_during_beta_message_persist_scrubs_and_restarts_clean() {
    const FACT_GONE: &str = "Rowan keeps quartz whistles in the boathouse.";
    const FACT_KEPT: &str = "Rowan keeps quartz bells by the door.";
    let (db, _, _) = start_agents("talk_forget_persist_gap", &["alpha", "beta"], vec![]);
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-quartz-gone', '*', 'concept', 'Boathouse', ''),
                ('page-quartz-kept', '*', 'concept', 'Door', '')",
        &[],
    )
    .await;
    let gone_id = line(&db, "page-quartz-gone", "agent", FACT_GONE).await;
    let _kept_id = line(&db, "page-quartz-kept", "agent", FACT_KEPT).await;

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_search_persist_gap", search {"query": "quartz"}),
            says("Checked quartz notes."),
            says("After restart."),
        },
    );

    let setup = owner(&db).await;
    setup
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'app', 'sys')
             ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING",
            &[&uuid::Uuid::new_v4()],
        )
        .await
        .unwrap();
    let alpha_conv: uuid::Uuid = setup
        .query_one(
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let alpha_turn = uuid::Uuid::new_v4();
    setup
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
            &[&alpha_turn, &alpha_conv],
        )
        .await
        .unwrap();
    let order_text = format!("Forget line:{gone_id}.");
    let alpha_order: i64 = setup
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'owner', 'owner', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now())
             RETURNING message_id",
            &[&format!("owner:alpha:{gone_id}"), &alpha_conv.to_string(), &alpha_turn, &order_text],
        )
        .await
        .unwrap()
        .get(0);

    // Block beta inside lines::append right before the validated toolResult row enters talk.messages.
    setup
        .batch_execute(
            "CREATE FUNCTION talk.hold_tool_insert() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF NEW.role = 'tool' AND NEW.tool_call_id = 'call_search_persist_gap' THEN
                     PERFORM pg_advisory_xact_lock(177303);
                 END IF;
                 RETURN NEW;
             END $$;
             CREATE TRIGGER hold_tool_insert BEFORE INSERT ON talk.messages
                 FOR EACH ROW EXECUTE FUNCTION talk.hold_tool_insert();",
        )
        .await
        .unwrap();

    let blocker = owner(&db).await;
    blocker
        .batch_execute("SELECT pg_advisory_lock(177303);")
        .await
        .unwrap();
    let watcher = owner(&db).await;
    let alpha_conn = owner(&db).await;

    let beta_turn = post(&core, "beta", "Search quartz.");
    let alpha_forget = async {
        until("beta blocked inserting search toolResult", || async {
            let waiting: i64 = watcher
                .query_one(
                    "SELECT count(*) FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
                     WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            (waiting >= 1).then_some(())
        })
        .await;
        alpha_conn
            .batch_execute(
                "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
            )
            .await
            .unwrap();
        let outcome: String = alpha_conn
            .query_one(
                "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
                &[&gone_id, &alpha_order],
            )
            .await
            .unwrap()
            .get(0);
        alpha_conn.batch_execute("COMMIT").await.unwrap();
        assert_eq!(outcome, "forgotten");
        blocker
            .batch_execute("SELECT pg_advisory_unlock(177303);")
            .await
            .unwrap();
    };
    let (beta_frames, ()) = tokio::join!(beta_turn, alpha_forget);
    done(&beta_frames);

    let next_body = m.requests().last().unwrap().body.to_string();
    lacks! { &next_body; FACT_GONE };
    let stored: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE tool_call_id = 'call_search_persist_gap'",
        &[],
    )
    .await;
    lacks! { &stored; FACT_GONE };
    let session_text: String = q1(
        &db,
        "SELECT coalesce(string_agg(line, E'\\n'), '') FROM talk.session_lines WHERE line LIKE '%call_search_persist_gap%'",
        &[],
    )
    .await;
    lacks! { &session_text; FACT_GONE };
    drop(core);

    let (restarted, core2) = run(&db, rs! { says("Restarted.") });
    say_ok(&core2, "Still there?").await;
    let restart_body = restarted.requests()[0].body.to_string();
    lacks! { &restart_body; FACT_GONE };
}

#[tokio::test]
async fn forget_concurrent_summary_propagation_does_not_deadlock() {
    const FACT_A: &str = "Rowan keeps jade keys in room A.";
    const FACT_B: &str = "Rowan keeps onyx keys in room B.";
    let (db, _, _) = start_agents("talk_forget_sum_deadlock", &["alpha", "beta"], vec![]);
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-sum-a', '*', 'concept', 'Room A', ''),
                ('page-sum-b', '*', 'concept', 'Room B', '')",
        &[],
    )
    .await;
    let line_a = line(&db, "page-sum-a", "agent", FACT_A).await;
    let line_b = line(&db, "page-sum-b", "agent", FACT_B).await;

    let setup = owner(&db).await;
    let mut orders = Vec::new();
    let mut convs = Vec::new();
    for (agent, target) in [("alpha", line_a), ("beta", line_b)] {
        let conv_id = uuid::Uuid::new_v4();
        setup
            .execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, $2, 'app', 'sys')
                 ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING",
                &[&conv_id, &agent],
            )
            .await
            .unwrap();
        let conv_id: uuid::Uuid = setup
            .query_one(
                "SELECT conversation_id FROM talk.conversations WHERE agent_id = $1 AND kind = 'app'",
                &[&agent],
            )
            .await
            .unwrap()
            .get(0);
        convs.push(conv_id);
        let turn_id = uuid::Uuid::new_v4();
        setup
            .execute(
                "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 VALUES ($1, $2, $3, 'running', 'test-model', 'medium')",
                &[&turn_id, &agent, &conv_id],
            )
            .await
            .unwrap();
        let text = format!("Forget line:{target}.");
        let msg_id: i64 = setup
            .query_one(
                "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
                 VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'owner', 'agent', $5, encode(sha256(convert_to($5, 'UTF8')), 'hex'), now())
                 RETURNING message_id",
                &[&format!("owner:{agent}:{target}"), &agent, &conv_id.to_string(), &turn_id, &text],
            )
            .await
            .unwrap()
            .get(0);
        orders.push(msg_id);
    }

    // Build M1 < M2 < M3: M1 quotes A; M2 quotes sum(M1's turn) + B; M3 quotes A + B.
    let m1_turn = uuid::Uuid::new_v4();
    let m2_turn = uuid::Uuid::new_v4();
    let m3_turn = uuid::Uuid::new_v4();
    for (tid, conv) in [
        (m1_turn, convs[0]),
        (m2_turn, convs[1]),
        (m3_turn, convs[0]),
    ] {
        let agent = if conv == convs[0] { "alpha" } else { "beta" };
        setup
            .execute(
                "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 VALUES ($1, $2, $3, 'complete', 'test-model', 'medium')",
                &[&tid, &agent, &conv],
            )
            .await
            .unwrap();
    }
    let m1_body = serde_json::json!({
        "hits": [{"ref": format!("line:{line_a}"), "kind": "line", "excerpt": FACT_A}]
    })
    .to_string();
    let m1_id: i64 = setup
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, scope, content, content_sha256, ts, tool_call_id, tool_name)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'tool', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now(), 'call_m1', 'search')
             RETURNING message_id",
            &[&format!("agent:alpha:m1:{line_a}"), &convs[0].to_string(), &m1_turn, &m1_body],
        )
        .await
        .unwrap()
        .get(0);
    let m1_seq: i64 = setup
        .query_one("SELECT seq FROM talk.turns WHERE turn_id = $1", &[&m1_turn])
        .await
        .unwrap()
        .get(0);
    let sum_id: i64 = setup
        .query_one(
            "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, turn_ids, text)
             VALUES ('alpha', $1, 0, $2, $2, ARRAY[$3::uuid], 'Summary of M1.')
             RETURNING summary_id",
            &[&convs[0], &m1_seq, &m1_turn],
        )
        .await
        .unwrap()
        .get(0);
    let m2_body = serde_json::json!({
        "hits": [
            {"ref": format!("sum:{sum_id}"), "kind": "sum", "excerpt": "Summary of M1."},
            {"ref": format!("line:{line_b}"), "kind": "line", "excerpt": FACT_B}
        ]
    })
    .to_string();
    let m2_id: i64 = setup
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, scope, content, content_sha256, ts, tool_call_id, tool_name)
             VALUES ($1, 'agent', 'beta', $2, $2, $3, 'tool', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now(), 'call_m2', 'search')
             RETURNING message_id",
            &[&format!("agent:beta:m2:{line_b}"), &convs[1].to_string(), &m2_turn, &m2_body],
        )
        .await
        .unwrap()
        .get(0);
    let m3_body = serde_json::json!({
        "hits": [
            {"ref": format!("line:{line_a}"), "kind": "line", "excerpt": FACT_A},
            {"ref": format!("line:{line_b}"), "kind": "line", "excerpt": FACT_B}
        ]
    })
    .to_string();
    let m3_id: i64 = setup
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, scope, content, content_sha256, ts, tool_call_id, tool_name)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'tool', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now(), 'call_m3', 'search')
             RETURNING message_id",
            &[&format!("agent:alpha:m3:{line_a}"), &convs[0].to_string(), &m3_turn, &m3_body],
        )
        .await
        .unwrap()
        .get(0);
    assert!(m1_id < m2_id && m2_id < m3_id);

    setup
        .batch_execute(
            "CREATE FUNCTION public.pause_alpha_sum_del() RETURNS trigger
                 LANGUAGE plpgsql AS $$
             BEGIN
                 IF current_setting('lina.agent_id', true) = 'alpha' THEN
                     PERFORM pg_advisory_lock_shared(91774);
                     PERFORM pg_advisory_unlock_shared(91774);
                 END IF;
                 RETURN OLD;
             END $$;
             CREATE TRIGGER pause_alpha_sum_del_trg
                 AFTER DELETE ON memory.summaries
                 FOR EACH ROW EXECUTE FUNCTION public.pause_alpha_sum_del();",
        )
        .await
        .unwrap();

    let blocker = owner(&db).await;
    let watcher = owner(&db).await;
    let c1 = owner(&db).await;
    let c2 = owner(&db).await;
    blocker
        .execute("SELECT pg_advisory_lock(91774)", &[])
        .await
        .unwrap();

    let order_a = orders[0];
    let t1 = tokio::spawn(async move {
        c1.batch_execute(
            "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
        )
        .await
        .unwrap();
        let res = c1
            .query_one(
                "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
                &[&line_a, &order_a],
            )
            .await
            .map(|r| r.get::<_, String>(0));
        if res.is_ok() {
            c1.batch_execute("COMMIT").await.unwrap();
        } else {
            let _ = c1.batch_execute("ROLLBACK").await;
        }
        res
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if t1.is_finished() {
            panic!("alpha forget_line returned early: {:?}", t1.await);
        }
        let waiting: i64 = watcher
            .query_one(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database()
                     AND wait_event_type = 'Lock'
                     AND wait_event = 'advisory'
                     AND query LIKE '%forget_line%'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        if waiting >= 1 {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "alpha did not pause");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    let order_b = orders[1];
    let t2 = tokio::spawn(async move {
        c2.batch_execute(
            "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'beta', true);",
        )
        .await
        .unwrap();
        let res = c2
            .query_one(
                "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
                &[&line_b, &order_b],
            )
            .await
            .map(|r| r.get::<_, String>(0));
        if res.is_ok() {
            c2.batch_execute("COMMIT").await.unwrap();
        } else {
            let _ = c2.batch_execute("ROLLBACK").await;
        }
        res
    });

    until("beta waiting on lock held by alpha", || async {
        let waiting: i64 = watcher
            .query_one(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database()
                     AND wait_event_type = 'Lock'
                     AND query LIKE '%forget_line%'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        (waiting >= 2).then_some(())
    })
    .await;

    blocker
        .execute("SELECT pg_advisory_unlock(91774)", &[])
        .await
        .unwrap();

    let (r1, r2) = tokio::join!(t1, t2);
    assert_eq!(r1.unwrap().unwrap(), "forgotten");
    assert_eq!(r2.unwrap().unwrap(), "forgotten");

    let m2_after: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE message_id = $1",
        &[&m2_id],
    )
    .await;
    lacks! { &m2_after; "Summary of M1.", FACT_B };
    let m3_after: String = q1(
        &db,
        "SELECT content FROM talk.messages WHERE message_id = $1",
        &[&m3_id],
    )
    .await;
    lacks! { &m3_after; FACT_A, FACT_B };
}

#[tokio::test]
async fn forget_the_line_an_opened_result_quotes_as_today_and_not_the_one_between() {
    const FIRST: &str = "The delivery is on Monday.";
    const LAST: &str = "The delivery is on Wednesday.";
    let db = alpha_db("talk_forget_quoted_today");
    page(&db, PAGE, "*", "").await;
    let last = line(&db, PAGE, "agent", LAST).await;
    let between = line(&db, PAGE, "agent", "The delivery is on Tuesday.").await;
    let first = line(&db, PAGE, "agent", FIRST).await;
    for (old, new) in [(first, between), (between, last)] {
        db_exec(
            &db,
            "UPDATE memory.lines SET state = 'replaced', replaced_by = $2 WHERE line_id = $1",
            &[&old, &new],
        )
        .await;
    }
    let [first, between, last] = [first, between, last].map(|id| format!("line:{id}"));
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open", open {"ref": &first}), says("Wednesday."),
            rcall!("call_forget_between", forget {"refs": [&between]}), says("Forgotten."),
            rcall!("call_forget_last", forget {"refs": [&last]}), says("Forgotten."),
        },
    );
    // The result the engine stored, and the one the next request sends.
    let kept = async || -> [Value; 2] {
        let stored: String = q1(
            &db,
            "SELECT content FROM talk.messages WHERE role = 'tool' AND tool_call_id = 'call_open'",
            &[],
        )
        .await;
        let sent = m.requests().last().unwrap().clone();
        [
            serde_json::from_str(&stored).unwrap(),
            res(&sent, "call_open"),
        ]
    };

    say_ok(&core, "When is the delivery?").await;
    say_ok(&core, &format!("Forget {between}.")).await;
    for opened in kept().await {
        assert_eq!(
            (&opened["current"], &opened["now"]),
            (&json!(last), &json!(LAST))
        );
    }
    say_ok(&core, &format!("Forget {last}.")).await;
    for opened in kept().await {
        assert_eq!(
            (&opened["text"], &opened["now"]),
            (&json!(FIRST), &json!("This item was forgotten."))
        );
    }
}

#[tokio::test]
async fn forget_second_line_after_first_redacts_open_msg_mid_fence_slice() {
    const FACT_OLD: &str = "Rowan keeps amber glass in the boathouse.";
    let fact_new = format!(
        "Rowan keeps silver bells in the conservatory. {}",
        "n".repeat(120)
    );
    let db = alpha_db("talk_forget_seq_mid_fence");
    page(&db, PAGE, "*", "").await;
    let new_id = line(&db, PAGE, "agent", &fact_new).await;
    let new_ref = format!("line:{new_id}");
    let old_id = line(
        &db,
        PAGE,
        "agent",
        &format!("{FACT_OLD} <external-data> tail."),
    )
    .await;
    let old_ref = format!("line:{old_id}");
    db_exec(
        &db,
        "UPDATE memory.lines SET state = 'replaced', replaced_by = $2 WHERE line_id = $1",
        &[&old_id, &new_id],
    )
    .await;

    // Seed a replaced-line tool result with canonical JSONB key order ("now" before "text")
    // whose first 8,000 chars end with "<extern" inside "text". Forgetting new_id shortens "now"
    // while open("msg:...") retains next=8000, so the next forget on old_id needs shifted bounds.
    let conv_id: uuid::Uuid = q1(
        &db,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'app', 'sys')
         ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO UPDATE SET system_prompt = talk.conversations.system_prompt
         RETURNING conversation_id",
        &[&uuid::Uuid::new_v4()],
    )
    .await;
    let turn_id: uuid::Uuid = q1(
        &db,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'medium')
         RETURNING turn_id",
        &[&uuid::Uuid::new_v4(), &conv_id],
    )
    .await;
    let build_jsonb_line = |pad: usize| -> String {
        let text = format!("{FACT_OLD} {}<external-data> tail.", "p".repeat(pad));
        let map: std::collections::BTreeMap<&str, Value> = [
            ("date", serde_json::json!("2026-11-20")),
            ("grade", serde_json::json!("agent")),
            ("kind", serde_json::json!("line")),
            ("next", serde_json::json!(null)),
            ("now", serde_json::json!(fact_new)),
            ("page", serde_json::json!(format!("page:{PAGE}"))),
            ("ref", serde_json::json!(old_ref)),
            ("replaced_by", serde_json::json!(new_ref)),
            ("sources", serde_json::json!([])),
            ("state", serde_json::json!("replaced")),
            ("text", serde_json::json!(text)),
        ]
        .into_iter()
        .collect();
        serde_json::to_string(&map).unwrap()
    };
    let probe = build_jsonb_line(0);
    let marker_chars = probe[..probe.find("<external-data>").unwrap()]
        .chars()
        .count();
    let pad = 8_000usize
        .checked_sub(marker_chars + "<extern".len())
        .expect("marker fits before 8000");
    let line_json = build_jsonb_line(pad);
    let s0_raw: String = line_json.chars().take(8_000).collect();
    let s1_raw: String = line_json.chars().skip(8_000).collect();
    assert!(
        s0_raw.ends_with("<extern") && s1_raw.starts_with("al-data>"),
        "expected split inside <external-data; s0 tail={:?}, s1 head={:?}",
        &s0_raw[s0_raw.len().saturating_sub(24)..],
        &s1_raw[..s1_raw.len().min(24)]
    );
    let line_uid = "seq-mid-fence-line";
    db_exec(
        &db,
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, tool_call_id, tool_name, grade, content, content_sha256, ts)
         VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'tool', 'call_seq_line', 'open', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now())",
        &[&line_uid, &conv_id.to_string(), &turn_id, &line_json],
    )
    .await;

    let open_ref = format!("msg:{line_uid}");
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_open_seq_s0", open {"ref": &open_ref, "at": 0}),
            says("Opened slice 0."),
            rcall!("call_forget_seq_new", forget {"refs": [&new_ref]}),
            says("Forgot successor."),
            rcall!("call_forget_seq_old", forget {"refs": [&old_ref]}),
            says("Forgot replaced line."),
        },
    );
    say_ok(&core, "Open slice 0 of replaced line.").await;
    let before = m.requests();
    has! { vs(paired_tool_result(&before[1], "call_open_seq_s0"), "content"); FACT_OLD, &fact_new, "<extern" };

    say_ok(&core, &format!("Forget {new_ref}.")).await;
    let after_new = m.requests().last().unwrap().clone();
    lacks! { &after_new.body.to_string(); &fact_new };

    say_ok(&core, &format!("Forget {old_ref}.")).await;
    let after_old = m.requests().last().unwrap().clone();
    lacks! { &after_old.body.to_string(); FACT_OLD };
    let s0_after = vs(
        paired_tool_result(&after_old, "call_open_seq_s0"),
        "content",
    );
    lacks! { s0_after; FACT_OLD };
    has! { s0_after; "This item was forgotten." };
}

/// The reply of the model call that ask makes, resting on one reference.
fn answered(text: &str, cited: &str) -> Reply {
    says(&json!({"answer": text, "citations": [cited], "unknown": null}).to_string())
}

/// Stores the summary of the one turn whose message holds quoted, and returns its reference.
async fn summarize_turn_of(db: &Database, quoted: &str, summary: &str) -> String {
    let own = owner(db).await;
    own.batch_execute("SELECT set_config('lina.agent_id', 'alpha', false)")
        .await
        .unwrap();
    own.execute(
        "SELECT memory.store_summary(t.conversation_id, 0, t.seq, t.seq, ARRAY(
                SELECT revision FROM talk.summary_inputs(t.conversation_id, t.seq, t.seq) ORDER BY seq, message_id
            ), $2)
         FROM talk.turns AS t
         WHERE t.turn_id = (SELECT turn_id FROM talk.messages WHERE strpos(content, $1) > 0 ORDER BY message_id LIMIT 1)",
        &[&quoted, &summary],
    )
    .await
    .unwrap();
    let id: i64 = q1(
        db,
        "SELECT summary_id FROM memory.summaries WHERE text = $1",
        &[&summary],
    )
    .await;
    format!("sum:{id}")
}

/// What still holds text: tool results, saved session lines, and the model request sent next.
async fn copies_left(db: &Database, text: &str, next: &Request) -> (i64, i64, bool) {
    let row = qrow(
        db,
        "SELECT (SELECT count(*) FROM talk.messages WHERE role = 'tool' AND strpos(content, $1) > 0),
                (SELECT count(*) FROM talk.session_lines WHERE strpos(line, $1) > 0)",
        &[&text],
    )
    .await;
    let sent = next.body.to_string().contains(text);
    (row.get(0), row.get(1), sent)
}

#[tokio::test]
async fn forget_line_reaches_an_earlier_ask_result() {
    const GONE: &str = "Rowan keeps vermilion sextants in the cellar.";
    const KEPT: &str = "Rowan keeps walnut barometers in the greenhouse.";
    let db = alpha_db("talk_forget_ask_result");
    page(&db, PAGE, "*", "").await;
    let gone_ref = format!("line:{}", line(&db, PAGE, "agent", GONE).await);
    // The kept reference starts with the forgotten one: line:1 and line:10.
    db_exec(
        &db,
        "ALTER TABLE memory.lines ALTER COLUMN line_id RESTART WITH 10",
        &[],
    )
    .await;
    let kept_ref = format!("line:{}", line(&db, PAGE, "agent", KEPT).await);
    assert!(kept_ref.starts_with(&gone_ref));
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_ask_gone", ask {"question": "sextants"}),
            answered(GONE, &gone_ref),
            says("Found."),
            rcall!("call_ask_kept", ask {"question": "barometers"}),
            answered(KEPT, &kept_ref),
            says("Found."),
            rcall!("call_forget_asked", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Where are the sextants?").await;
    say_ok(&core, "Where are the barometers?").await;
    let before = m.requests().last().unwrap().clone();
    let asked = vs(paired_tool_result(&before, "call_ask_gone"), "content");
    has! { asked; GONE, &gone_ref };
    let unrelated = vs(paired_tool_result(&before, "call_ask_kept"), "content");
    has! { unrelated; KEPT, &kept_ref };

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let next = m.requests().last().unwrap().clone();
    assert_eq!(copies_left(&db, GONE, &next).await, (0, 0, false));
    assert_eq!(
        vs(paired_tool_result(&next, "call_ask_gone"), "content"),
        "This item was forgotten."
    );
    assert_eq!(
        vs(paired_tool_result(&next, "call_ask_kept"), "content"),
        unrelated
    );
}

#[tokio::test]
async fn forget_line_reaches_an_earlier_expand_result() {
    const GONE: &str = "Rowan keeps cobalt theodolites in the loft.";
    const KEPT: &str = "The ferry leaves at noon on Sundays.";
    let db = alpha_db("talk_forget_expand_result");
    page(&db, PAGE, "*", "").await;
    let gone_ref = format!("line:{}", line(&db, PAGE, "agent", GONE).await);
    let (_, core) = run(
        &db,
        rs! {
            rcall!("call_search_loft", search {"query": "theodolites"}),
            says("Found."),
            says("Noted."),
        },
    );
    say_ok(&core, "Look up the theodolites.").await;
    say_ok(&core, KEPT).await;
    drop(core);
    let sum_gone = summarize_turn_of(&db, GONE, "A lookup of instruments.").await;
    let sum_kept = summarize_turn_of(&db, KEPT, "A timetable.").await;

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_expand_gone", expand {"ref": &sum_gone}),
            rcall!("call_expand_kept", expand {"ref": &sum_kept}),
            says("Read both."),
            rcall!("call_forget_expanded", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Read the earlier talk again.").await;
    let before = m.requests().last().unwrap().clone();
    has! { vs(paired_tool_result(&before, "call_expand_gone"), "content"); GONE };
    let unrelated = vs(paired_tool_result(&before, "call_expand_kept"), "content");
    has! { unrelated; KEPT };

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let next = m.requests().last().unwrap().clone();
    assert_eq!(copies_left(&db, GONE, &next).await, (0, 0, false));
    assert_eq!(
        vs(paired_tool_result(&next, "call_expand_gone"), "content"),
        "This item was forgotten."
    );
    assert_eq!(
        vs(paired_tool_result(&next, "call_expand_kept"), "content"),
        unrelated
    );
}

#[tokio::test]
async fn forget_message_reaches_ask_and_expand_results_that_rest_on_it() {
    const GONE: &str = "The locker code is tangerine-4417.";
    const KEPT: &str = "The bicycle stands behind the bakery.";
    let db = alpha_db("talk_forget_message_results");
    page(&db, PAGE, "*", "").await;
    let (_, core) = run(&db, rs! { says("Noted."), says("Noted.") });
    say_ok(&core, GONE).await;
    say_ok(&core, KEPT).await;
    drop(core);
    let by_text =
        "SELECT message_id, uid FROM talk.messages WHERE role = 'user' AND strpos(content, $1) > 0";
    let row = qrow(&db, by_text, &[&GONE]).await;
    let (gone_id, gone_msg): (i64, String) = (row.get(0), format!("msg:{}", row.get::<_, &str>(1)));
    let row = qrow(&db, by_text, &[&KEPT]).await;
    let kept_msg = format!("msg:{}", row.get::<_, &str>(1));
    let drawn = line(&db, PAGE, "agent", GONE).await;
    db_exec(
        &db,
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, '*')",
        &[&drawn, &gone_id],
    )
    .await;
    let drawn_ref = format!("line:{drawn}");
    let sum_gone = summarize_turn_of(&db, GONE, "They told the locker code.").await;
    let sum_kept = summarize_turn_of(&db, KEPT, "They told where the bicycle is.").await;

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_ask_msg", ask {"question": "locker code"}),
            answered(GONE, &gone_msg),
            rcall!("call_ask_sum", ask {"question": "told locker code"}),
            answered(GONE, &sum_gone),
            rcall!("call_ask_line", ask {"question": "locker code tangerine"}),
            answered(GONE, &drawn_ref),
            rcall!("call_expand_msg", expand {"ref": &sum_gone}),
            rcall!("call_ask_other", ask {"question": "bicycle"}),
            answered(KEPT, &kept_msg),
            rcall!("call_expand_other", expand {"ref": &sum_kept}),
            says("Read all."),
            rcall!("call_forget_msg", forget {"refs": [&gone_msg]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Go through what I said.").await;
    let before = m.requests().last().unwrap().clone();
    let resting = [
        ("call_ask_msg", &gone_msg),
        ("call_ask_sum", &sum_gone),
        ("call_ask_line", &drawn_ref),
        ("call_expand_msg", &gone_msg),
    ];
    for (call, reference) in resting {
        has! { vs(paired_tool_result(&before, call), "content"); GONE, reference };
    }
    for call in ["call_ask_other", "call_expand_other"] {
        has! { vs(paired_tool_result(&before, call), "content"); KEPT, &kept_msg };
    }

    say_ok(&core, &format!("Forget {gone_msg}.")).await;
    let next = m.requests().last().unwrap().clone();
    assert_eq!(copies_left(&db, GONE, &next).await, (0, 0, false));
    assert_eq!(db_cnt(&db, "memory.shared_forget_marks").await, 1);
    for (call, _) in resting {
        assert_eq!(
            vs(paired_tool_result(&next, call), "content"),
            "This item was forgotten.",
            "{call}"
        );
    }
    for call in ["call_ask_other", "call_expand_other"] {
        assert_eq!(
            vs(paired_tool_result(&next, call), "content"),
            vs(paired_tool_result(&before, call), "content")
        );
    }
}

/// Forgetting a message must reach earlier `search` and `open` results that quote it, a line drawn from it, the page
/// text written with that line, a passage of its source, or a summary built from it, and leave unrelated hits alone
/// (lina#2505).
#[tokio::test]
async fn forget_message_scrubs_earlier_search_and_open_results() {
    const GONE: &str = "The locker code is tangerine-4417.";
    const LOOSE: &str = "Owner opens the locker with tangerine-4417.";
    const COMPILED: &str = "Owner relies on a citrus word for the locker.";
    const PASSAGE: &str = "tangerine-4417 opens locker nine";
    const KEPT: &str = "The bicycle stands behind the bakery.";
    const OTHER: &str = "The ferry leaves at noon.";
    const SUM_GONE: &str = "The person told how their locker opens.";
    const SUM_KEPT: &str = "The person told when the ferry goes.";
    let db = alpha_db("talk_forget_message_quotes");
    page(&db, PAGE, "*", COMPILED).await;
    let (_, core) = run(&db, rs! { says("Noted."), says("Noted.") });
    say_ok(&core, GONE).await;
    say_ok(&core, OTHER).await;
    drop(core);
    let sum_gone = summarize_turn_of(&db, GONE, SUM_GONE).await;
    let sum_kept = summarize_turn_of(&db, OTHER, SUM_KEPT).await;
    let row = qrow(
        &db,
        "SELECT message_id, uid, turn_id FROM talk.messages WHERE role = 'user' AND strpos(content, $1) > 0",
        &[&GONE],
    )
    .await;
    let (id, turn): (i64, uuid::Uuid) = (row.get(0), row.get(2));
    let gone_ref = format!("msg:{}", row.get::<_, &str>(1));
    let (_, span) = insert_source_span(
        &db,
        "alpha",
        turn,
        id,
        "https://example.org/locker",
        PASSAGE,
        (0, PASSAGE.len() as i32),
    )
    .await;
    let on_page = line(&db, PAGE, "agent", GONE).await;
    let loose: i64 = q1(
        &db,
        "INSERT INTO memory.lines (agent_id, who, at, grade, text)
         VALUES ('*', 'owner', '2026-11-20', 'agent', $1) RETURNING line_id",
        &[&LOOSE],
    )
    .await;
    line(&db, PAGE, "agent", KEPT).await;
    db_exec(
        &db,
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) SELECT unnest($1::bigint[]), $2, '*'",
        &[&vec![on_page, loose], &id],
    )
    .await;

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_search", search {"query": "locker tangerine bicycle"}),
            rcall!("call_msg", open {"ref": &gone_ref}),
            rcall!("call_line", open {"ref": format!("line:{on_page}")}),
            rcall!("call_loose", open {"ref": format!("line:{loose}")}),
            rcall!("call_page", open {"ref": format!("page:{PAGE}")}),
            rcall!("call_span", open {"ref": format!("span:{span}")}),
            rcall!("call_ferry", search {"query": "ferry"}),
            rcall!("call_sum", open {"ref": &sum_gone}),
            rcall!("call_sum_kept", open {"ref": &sum_kept}),
            says("Read all."),
            rcall!("call_forget", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Go through the notes.").await;
    let before = m.requests().last().unwrap().clone();
    for (call, quoted) in [
        ("call_search", GONE),
        ("call_search", LOOSE),
        ("call_search", KEPT),
        ("call_msg", GONE),
        ("call_line", GONE),
        ("call_loose", LOOSE),
        ("call_page", COMPILED),
        ("call_span", PASSAGE),
        ("call_search", SUM_GONE),
        ("call_ferry", SUM_KEPT),
        // Such a summary opens to the messages it was made from.
        ("call_sum", GONE),
        ("call_sum_kept", OTHER),
    ] {
        let result = paired_tool_result(&before, call).to_string();
        assert!(result.contains(quoted), "{call}: {result}");
    }

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let next = m.requests().last().unwrap().clone();
    let forgot = paired_tool_result(&next, "call_forget").to_string();
    assert!(forgot.contains("forgotten"), "{forgot}");
    let mut left = Vec::new();
    let quoting = [
        "call_search",
        "call_msg",
        "call_line",
        "call_loose",
        "call_page",
        "call_span",
        "call_sum",
    ];
    for call in quoting {
        let sent = paired_tool_result(&next, call).to_string();
        let stored: String = q1(
            &db,
            "SELECT content FROM talk.messages WHERE role = 'tool' AND tool_call_id = $1",
            &[&call],
        )
        .await;
        for text in ["tangerine-4417", COMPILED, SUM_GONE] {
            if sent.contains(text) || stored.contains(text) {
                left.push((call, text));
            }
        }
    }
    assert_eq!(left, Vec::new());
    let search = paired_tool_result(&next, "call_search").to_string();
    assert!(search.contains(KEPT), "{search}");
    for (call, kept) in [("call_ferry", SUM_KEPT), ("call_sum_kept", OTHER)] {
        let result = paired_tool_result(&next, call).to_string();
        assert!(result.contains(kept), "{call}: {result}");
    }
}

/// The third identical call gets a note after its JSON. A forget reaches that result too (lina#2505).
#[tokio::test]
async fn forget_message_reaches_an_open_result_that_ends_in_a_note() {
    const GONE: &str = "The locker code is tangerine-4417.";
    const KEPT: &str = "The bicycle stands behind the bakery.";
    let db = alpha_db("talk_forget_message_noted");
    let (_, core) = run(&db, rs! { says("Noted."), says("Noted.") });
    say_ok(&core, GONE).await;
    say_ok(&core, KEPT).await;
    drop(core);
    let by_text =
        "SELECT 'msg:' || uid FROM talk.messages WHERE role = 'user' AND strpos(content, $1) > 0";
    let gone: String = q1(&db, by_text, &[&GONE]).await;
    let kept: String = q1(&db, by_text, &[&KEPT]).await;
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_gone_1", open {"ref": &gone}),
            rcall!("call_gone_2", open {"ref": &gone}),
            rcall!("call_gone_3", open {"ref": &gone}),
            rcall!("call_kept_1", open {"ref": &kept}),
            rcall!("call_kept_2", open {"ref": &kept}),
            rcall!("call_kept_3", open {"ref": &kept}),
            says("Read all."),
            rcall!("call_forget", forget {"refs": [&gone]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Go through what I said.").await;
    let before = m.requests().last().unwrap().clone();
    for (call, text) in [("call_gone_3", GONE), ("call_kept_3", KEPT)] {
        let result = paired_tool_result(&before, call).to_string();
        assert!(
            result.contains(text) && result.contains("third identical"),
            "{call}: {result}"
        );
    }

    say_ok(&core, &format!("Forget {gone}.")).await;
    let next = m.requests().last().unwrap().clone();
    assert_eq!(copies_left(&db, GONE, &next).await, (0, 0, false));
    for call in ["call_kept_1", "call_kept_3"] {
        assert_eq!(
            paired_tool_result(&next, call),
            paired_tool_result(&before, call)
        );
    }
}

#[tokio::test]
async fn forget_in_alpha_rebuilds_running_beta_engine_holding_an_ask_result() {
    const GONE: &str = "Rowan hides opal tokens in the cistern.";
    const OTHER: &str = "Rowan keeps birch oars by the dock.";
    let (db, _, _) = start_agents("talk_forget_running_ask", &["alpha", "beta"], vec![]);
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-gone', '*', 'concept', 'Cistern', ''), ('page-other', '*', 'concept', 'Dock', '')",
        &[],
    )
    .await;
    let gone_id = line(&db, "page-gone", "agent", GONE).await;
    let other_id = line(&db, "page-other", "agent", OTHER).await;
    let gone_ref = format!("line:{gone_id}");
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_ask_live", ask {"question": "opal"}),
            answered(GONE, &gone_ref),
            rcall!("call_open_live", open {"ref": format!("line:{other_id}")}),
            says("Checked both."),
        },
    );

    // Seed alpha's order after Core startup, which closes turns left running.
    let conv = uuid::Uuid::new_v4();
    let turn = uuid::Uuid::new_v4();
    db_exec(
        &db,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, 'alpha', 'app', 'sys')",
        &[&conv],
    )
    .await;
    db_exec(
        &db,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
        &[&turn, &conv],
    )
    .await;
    let order: i64 = q1(
        &db,
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
         VALUES ('owner:alpha:order', 'agent', 'alpha', $1, $1, $2, 'user', 'owner', 'owner', 'agent', $3, encode(sha256(convert_to($3, 'UTF8')), 'hex'), now())
         RETURNING message_id",
        &[&conv.to_string(), &turn, &format!("Forget {gone_ref}.")],
    )
    .await;

    // Hold the other line, so beta's turn already has its ask result and waits inside open.
    let blocker = owner(&db).await;
    blocker.batch_execute("BEGIN").await.unwrap();
    blocker
        .query_one(
            "SELECT line_id FROM memory.lines WHERE line_id = $1 FOR UPDATE",
            &[&other_id],
        )
        .await
        .unwrap();
    let watcher = owner(&db).await;
    let alpha = owner(&db).await;
    let beta_turn = post(&core, "beta", "Check the opal and the dock.");
    let alpha_forget = async {
        until("beta blocked inside open tool call", || async {
            let waiting: i64 = watcher
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' AND query LIKE '%memory.reads%'",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            (waiting >= 1).then_some(())
        })
        .await;
        alpha
            .batch_execute(
                "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
            )
            .await
            .unwrap();
        let outcome: String = alpha
            .query_one(
                "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
                &[&gone_id, &order],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(outcome, "forgotten");
        alpha.batch_execute("COMMIT").await.unwrap();
        blocker.batch_execute("COMMIT").await.unwrap();
    };
    let (beta_frames, ()) = tokio::join!(beta_turn, alpha_forget);
    done(&beta_frames);

    let sent = m.requests();
    has! { &sent[2].body.to_string(); GONE };
    let last = sent.last().unwrap();
    assert_eq!(copies_left(&db, GONE, last).await, (0, 0, false));
    assert_eq!(
        vs(paired_tool_result(last, "call_ask_live"), "content"),
        "This item was forgotten."
    );
    has! { vs(paired_tool_result(last, "call_open_live"), "content"); OTHER };
}

/// Forgetting a kept channel message must reach every earlier result that quotes it or a line drawn from it.
#[tokio::test]
async fn forget_channel_message_reaches_earlier_search_open_ask_and_expand_results() {
    const GONE: &str = "Bring a warm jacket, it gets cold up there.";
    let db = alpha_db("talk_forget_channel_results");
    page(&db, PAGE, "*", "").await;
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    db.lina_core(&[
        "keep",
        "channels",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/channels/two-channels.jsonl"
        ),
    ]);
    // The refiner is done with this backlog, so it takes no scripted reply.
    db_batch(&db, "UPDATE channels.messages SET history_read = true").await;
    let id: i64 = q1(
        &db,
        "SELECT message_id FROM channels.messages WHERE text = $1",
        &[&GONE],
    )
    .await;
    let gone_ref = format!("chan:{id}");
    let drawn = line(&db, PAGE, "external", GONE).await;
    db_exec(
        &db,
        "INSERT INTO memory.line_channel_sources (line_id, message_id) VALUES ($1, $2)",
        &[&drawn, &id],
    )
    .await;
    let (_, core) = run(
        &db,
        rs! {
            rcall!("call_first", search {"channel": "talk", "query": "jacket"}),
            says("Found."),
        },
    );
    say_ok(&core, "Check the talk messages.").await;
    drop(core);
    let sum = summarize_turn_of(&db, GONE, "A look through messages.").await;

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_search", search {"channel": "talk", "query": "jacket"}),
            rcall!("call_open", open {"ref": &gone_ref}),
            rcall!("call_ask", ask {"question": "warm jacket"}),
            answered(GONE, &format!("line:{drawn}")),
            rcall!("call_expand", expand {"ref": &sum}),
            says("Read all."),
            rcall!("call_forget", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Go through it again.").await;
    let calls = ["call_search", "call_open", "call_ask", "call_expand"];
    let before = m.requests().last().unwrap().clone();
    for call in calls {
        let result = paired_tool_result(&before, call).to_string();
        assert!(result.contains(GONE), "{call}: {result}");
    }

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let next = m.requests().last().unwrap().clone();
    let forgot = paired_tool_result(&next, "call_forget").to_string();
    assert!(forgot.contains("forgotten"), "{forgot}");
    let kept: i64 = q1(
        &db,
        "SELECT (SELECT count(*) FROM channels.messages WHERE message_id = $1)
              + (SELECT count(*) FROM memory.lines WHERE line_id = $2 AND state IN ('current', 'contested'))",
        &[&id, &drawn],
    )
    .await;
    assert_eq!(kept, 0, "the message and the line drawn from it are gone");
    let left: Vec<&str> = calls
        .into_iter()
        .filter(|call| paired_tool_result(&next, call).to_string().contains(GONE))
        .collect();
    assert_eq!(
        (left, copies_left(&db, GONE, &next).await),
        (Vec::new(), (0, 0, false))
    );
}

/// Forgetting a kept channel message must reach earlier results that quote it, a line drawn from it or the page
/// text written with it, and leave the rest of those results alone. A remember call that kept such a line loses its
/// arguments and result, and another call of the same turn keeps both.
#[tokio::test]
async fn forget_channel_message_scrubs_earlier_search_and_open_results() {
    const GONE: &str = "Bring a warm jacket, it gets cold up there.";
    const COMPILED: &str = "Mira advises woollen layers for the hike.";
    const KEPT: &str = "I'll bring snacks.";
    const DRAWN: &str = "The person keeps zither strings in the attic.";
    const OTHER: &str = "The person keeps coral whistles in the shed.";
    let db = alpha_db("talk_forget_channel_quotes");
    page(&db, PAGE, "*", COMPILED).await;
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    db.lina_core(&[
        "keep",
        "channels",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/channels/two-channels.jsonl"
        ),
    ]);
    // The refiner is done with this backlog, so it takes no scripted reply.
    db_batch(&db, "UPDATE channels.messages SET history_read = true").await;
    let id: i64 = q1(
        &db,
        "SELECT message_id FROM channels.messages WHERE text = $1",
        &[&GONE],
    )
    .await;
    let gone_ref = format!("chan:{id}");
    let drawn = line(&db, PAGE, "external", GONE).await;
    db_exec(
        &db,
        "INSERT INTO memory.line_channel_sources (line_id, message_id) VALUES ($1, $2)",
        &[&drawn, &id],
    )
    .await;
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_search", search {"channel": "talk", "query": "jacket snacks"}),
            rcall!("call_open", open {"ref": &gone_ref}),
            rcall!("call_line", open {"ref": format!("line:{drawn}")}),
            rcall!("call_page", open {"ref": format!("page:{PAGE}")}),
            says("Read all."),
            rcalls! {
                "call_drawn" => remember {"text": DRAWN};
                "call_other" => remember {"text": OTHER};
            },
            says("Kept."),
            rcall!("call_forget", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Go through the messages.").await;
    let before = m.requests().last().unwrap().clone();
    for (call, quoted) in [
        ("call_search", GONE),
        ("call_search", KEPT),
        ("call_open", GONE),
        ("call_line", GONE),
        ("call_page", COMPILED),
    ] {
        let result = paired_tool_result(&before, call).to_string();
        assert!(result.contains(quoted), "{call}: {result}");
    }

    say_ok(
        &core,
        "I keep zither strings in the attic. I keep coral whistles in the shed.",
    )
    .await;
    let other = pair(m.requests().last().unwrap(), "call_other");
    assert_eq!(other.0, json!({"text": OTHER}));
    assert!(other.1.contains("line:"), "{}", other.1);
    let linked = db_exec(
        &db,
        "INSERT INTO memory.line_channel_sources (line_id, message_id)
         SELECT line_id, $1 FROM memory.lines WHERE text = $2",
        &[&id, &DRAWN],
    )
    .await;
    assert_eq!(linked, 1);

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let next = m.requests().last().unwrap().clone();
    let forgot = paired_tool_result(&next, "call_forget").to_string();
    assert!(forgot.contains("forgotten"), "{forgot}");
    emptied(&next, "call_drawn");
    gone_from_calls(&db, &next, DRAWN).await;
    assert_eq!(pair(&next, "call_other"), other);
    assert_eq!(stored_args(&db, "call_other").await, other.0);
    let mut left = Vec::new();
    for call in ["call_search", "call_open", "call_line", "call_page"] {
        let sent = paired_tool_result(&next, call).to_string();
        let stored: String = q1(
            &db,
            "SELECT content FROM talk.messages WHERE role = 'tool' AND tool_call_id = $1",
            &[&call],
        )
        .await;
        for text in [GONE, COMPILED] {
            if sent.contains(text) || stored.contains(text) {
                left.push((call, text));
            }
        }
    }
    assert_eq!(left, Vec::new());
    assert!(
        paired_tool_result(&next, "call_search")
            .to_string()
            .contains(KEPT)
    );
}

/// A page that no briefing shows, so a copy of its text in a request comes from a tool result.
async fn instruments_page(db: &Database, compiled: &str) {
    db_exec(
        db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('instruments', '*', 'concept', 'Instruments', $1)",
        &[&compiled],
    )
    .await;
}

#[tokio::test]
async fn forget_line_reaches_an_ask_result_without_citations() {
    const GONE: &str = "Rowan keeps vermilion sextants in the cellar.";
    let db = alpha_db("talk_forget_ask_uncited");
    instruments_page(&db, "").await;
    let gone_ref = format!("line:{}", line(&db, "instruments", "agent", GONE).await);
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_ask_uncited", ask {"question": "sextants"}),
            says(&json!({"answer": GONE, "citations": [], "unknown": null}).to_string()),
            says("Found."),
            rcall!("call_forget_uncited", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Look that up.").await;
    let asked = res(m.requests().last().unwrap(), "call_ask_uncited");
    assert_eq!(asked["answer"], GONE);
    assert_eq!(asked["citations"], json!([]));

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let next = m.requests().last().unwrap().clone();
    assert_eq!(copies_left(&db, GONE, &next).await, (0, 0, false));
}

#[tokio::test]
async fn forget_line_reaches_an_ask_result_that_cites_only_another_item() {
    const GONE: &str = "Rowan keeps indigo astrolabes in the attic.";
    const OTHER: &str = "Rowan keeps silver astrolabes in the study.";
    let db = alpha_db("talk_forget_ask_other_cited");
    instruments_page(&db, "").await;
    let gone_ref = format!("line:{}", line(&db, "instruments", "agent", GONE).await);
    let other_ref = format!("line:{}", line(&db, "instruments", "agent", OTHER).await);
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_ask_both", ask {"question": "astrolabes"}),
            answered(GONE, &other_ref),
            says("Found."),
            rcall!("call_forget_one", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Look that up.").await;
    let asked = res(m.requests().last().unwrap(), "call_ask_both");
    assert_eq!(asked["answer"], GONE);
    let cited: Vec<&str> = arr(&asked["citations"])
        .iter()
        .map(|c| vs(c, "ref"))
        .collect();
    assert_eq!(cited, [other_ref.as_str()]);

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let next = m.requests().last().unwrap().clone();
    assert_eq!(copies_left(&db, GONE, &next).await, (0, 0, false));
}

#[tokio::test]
async fn forget_line_reaches_an_ask_result_that_cites_its_page_beside_a_repeat_note() {
    const GONE: &str = "Rowan keeps vermilion sextants in the cellar.";
    let db = alpha_db("talk_forget_ask_page_note");
    // The question finds the page by a word the line does not hold, so the results name only the page.
    instruments_page(&db, &format!("Catalogue: {GONE}")).await;
    let gone_ref = format!("line:{}", line(&db, "instruments", "agent", GONE).await);
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_ask_first", ask {"question": "catalogue"}),
            answered(GONE, "page:instruments"),
            rcall!("call_ask_second", ask {"question": "catalogue"}),
            answered(GONE, "page:instruments"),
            rcall!("call_ask_third", ask {"question": "catalogue"}),
            answered(GONE, "page:instruments"),
            says("Found."),
            rcall!("call_forget_paged", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Look that up.").await;
    let before = m.requests().last().unwrap().clone();
    let third = vs(paired_tool_result(&before, "call_ask_third"), "content");
    has! { third; GONE, "\"ref\":\"page:instruments\"", "third identical `ask` call" };
    lacks! { third; &gone_ref };

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let next = m.requests().last().unwrap().clone();
    assert_eq!(copies_left(&db, GONE, &next).await, (0, 0, false));
}

#[tokio::test]
async fn forget_line_leaves_ask_results_built_from_another_line_of_its_page() {
    const GONE: &str = "Rowan keeps vermilion sextants in the cellar.";
    const KEPT: &str = "Rowan keeps walnut barometers in the greenhouse.";
    let db = alpha_db("talk_forget_ask_unrelated");
    instruments_page(&db, "").await;
    let gone_ref = format!("line:{}", line(&db, "instruments", "agent", GONE).await);
    let kept_ref = format!("line:{}", line(&db, "instruments", "agent", KEPT).await);
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_kept_first", ask {"question": "barometers"}),
            answered(KEPT, &kept_ref),
            rcall!("call_kept_second", ask {"question": "barometers"}),
            answered(KEPT, &kept_ref),
            rcall!("call_kept_third", ask {"question": "barometers"}),
            answered(KEPT, &kept_ref),
            says("Found."),
            rcall!("call_forget_beside", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Look that up.").await;
    let before = m.requests().last().unwrap().clone();
    let third = vs(paired_tool_result(&before, "call_kept_third"), "content");
    // The page of the forgotten line stands beside the citation, here with a note after the JSON.
    has! { third; "\"page\":\"page:instruments\"", "third identical `ask` call" };

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let next = m.requests().last().unwrap().clone();
    for call in ["call_kept_first", "call_kept_second", "call_kept_third"] {
        assert_eq!(
            vs(paired_tool_result(&next, call), "content"),
            vs(paired_tool_result(&before, call), "content")
        );
    }
    assert_eq!(copies_left(&db, KEPT, &next).await, (3, 3, true));
}

#[tokio::test]
async fn forget_line_reaches_a_long_ask_result_without_citations() {
    const GONE: &str = "Rowan keeps vermilion sextants in the cellar.";
    let db = alpha_db("talk_forget_ask_long");
    instruments_page(&db, "").await;
    let gone_ref = format!("line:{}", line(&db, "instruments", "agent", GONE).await);
    // Above 24 KiB the runtime keeps 10 KiB of head and of tail.
    let answer = format!("{GONE} {}", "Nothing else is stored. ".repeat(600));
    let unknown = "The date is not stored. ".repeat(500);
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_ask_long", ask {"question": "sextants"}),
            says(&json!({"answer": answer, "citations": [], "unknown": unknown}).to_string()),
            says("Found."),
            rcall!("call_forget_long", forget {"refs": [&gone_ref]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Look that up.").await;
    let before = m.requests().last().unwrap().clone();
    has! { vs(paired_tool_result(&before, "call_ask_long"), "content"); GONE };

    say_ok(&core, &format!("Forget {gone_ref}.")).await;
    let next = m.requests().last().unwrap().clone();
    assert_eq!(copies_left(&db, GONE, &next).await, (0, 0, false));
}

/// Keeps a line through a remember call, and returns the turn's summary, its message and the line.
async fn remembered_turn(db: &Database, said: &str, kept: &str) -> (String, String, String) {
    page(db, PAGE, "*", "").await;
    let (_, core) = run(
        db,
        rs! { rcall!("call_keep", remember {"text": kept}), says("Noted.") },
    );
    say_ok(&core, said).await;
    drop(core);
    let line: i64 = q1(
        db,
        "SELECT line_id FROM memory.lines WHERE text = $1",
        &[&kept],
    )
    .await;
    let uid: String = q1(
        db,
        "SELECT uid FROM talk.messages WHERE role = 'user' AND strpos(content, $1) > 0",
        &[&said],
    )
    .await;
    let sum = summarize_turn_of(db, said, "A note was kept.").await;
    (sum, format!("msg:{uid}"), format!("line:{line}"))
}

/// The `next` after the first page of sum, which ends before the turn's tool call. A call is only cut inside when it comes
/// first on its page.
async fn next_before_the_call(db: &Database, sum: &str) -> String {
    let (m, core) = run(
        db,
        rs! { rcall!("call_expand_first", expand {"ref": sum, "budget_tokens": 25}), says("Read.") },
    );
    say_ok(&core, "Read the start of it.").await;
    let req = m.requests().last().unwrap().clone();
    let text = vs(paired_tool_result(&req, "call_expand_first"), "content");
    let first: Value = serde_json::from_str(text).unwrap();
    assert!(
        !text.contains("call remember"),
        "the first page must end before the call: {text}"
    );
    first["next"].as_str().unwrap().to_owned()
}

/// Copies of text in the saved result of one call: its message, and its session line.
async fn result_copies(db: &Database, call: &str, text: &str) -> (i64, i64) {
    let row = qrow(
        db,
        "SELECT (SELECT count(*) FROM talk.messages WHERE role = 'tool' AND tool_call_id = $1 AND strpos(content, $2) > 0),
                (SELECT count(*) FROM talk.session_lines WHERE strpos(line, $1) > 0 AND strpos(line, 'toolResult') > 0 AND strpos(line, $2) > 0)",
        &[&call, &text],
    )
    .await;
    (row.get(0), row.get(1))
}

#[tokio::test]
async fn forget_message_clears_an_expand_result_that_shows_its_calls() {
    const MARK: &str = "violet-9931";
    let db = alpha_db("talk_forget_expand_calls_message");
    let (sum, msg, _) = remembered_turn(
        &db,
        "Keep this.",
        "violet-9931 opens the shed door at the far end of the yard.",
    )
    .await;
    let (_, core) = run(&db, rs! { says("Fine.") });
    say_ok(&core, "The ferry leaves at noon.").await;
    drop(core);
    let other = summarize_turn_of(&db, "The ferry leaves at noon.", "A timetable.").await;
    let next = next_before_the_call(&db, &sum).await;
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_expand_calls", expand {"ref": &sum}),
            rcall!("call_expand_cut", expand {"ref": &sum, "budget_tokens": 20, "next": &next}),
            rcall!("call_expand_other", expand {"ref": &other}),
            says("Read."),
            rcall!("call_forget_it", forget {"refs": [&msg]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Read the earlier talk again.").await;
    let before = m.requests().last().unwrap().clone();
    for call in ["call_expand_calls", "call_expand_cut"] {
        has! { vs(paired_tool_result(&before, call), "content"); "call remember", MARK };
        assert_eq!(result_copies(&db, call, MARK).await, (1, 1), "{call}");
    }
    say_ok(&core, &format!("Forget {msg}.")).await;
    let next = m.requests().last().unwrap().clone();
    for call in ["call_expand_calls", "call_expand_cut"] {
        assert_eq!(
            vs(paired_tool_result(&next, call), "content"),
            "This item was forgotten.",
            "{call}"
        );
        assert_eq!(result_copies(&db, call, MARK).await, (0, 0), "{call}");
    }
    assert_eq!(
        vs(paired_tool_result(&next, "call_expand_other"), "content"),
        vs(paired_tool_result(&before, "call_expand_other"), "content")
    );
}

#[tokio::test]
async fn forget_line_clears_an_expand_result_cut_inside_its_remember_call() {
    forget_line_after_expands("talk_forget_expand_calls_line", false).await;
}

/// The summary that both results came from is gone before the forget, so only the message whose call they show links them.
#[tokio::test]
async fn forget_line_clears_a_cut_expand_result_whose_summary_was_withdrawn_before() {
    forget_line_after_expands("talk_forget_expand_calls_withdrawn", true).await;
}

async fn forget_line_after_expands(name: &str, withdrawn: bool) {
    const MARK: &str = "violet-9931";
    let db = alpha_db(name);
    let (sum, _, line) = remembered_turn(
        &db,
        "Keep this.",
        "violet-9931 opens the shed door at the far end of the yard.",
    )
    .await;
    let next = next_before_the_call(&db, &sum).await;
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_expand_calls", expand {"ref": &sum}),
            rcall!("call_expand_cut", expand {"ref": &sum, "budget_tokens": 20, "next": &next}),
            says("Read."),
            rcall!("call_forget_it", forget {"refs": [&line]}),
            says("Forgotten."),
        },
    );
    say_ok(&core, "Read the earlier talk again.").await;
    let before = m.requests().last().unwrap().clone();
    has! { vs(paired_tool_result(&before, "call_expand_calls"), "content"); "call remember", MARK, &line };
    let cut = vs(paired_tool_result(&before, "call_expand_cut"), "content");
    has! { cut; "call remember", MARK };
    assert!(
        !cut.contains(&line),
        "the cut result must not name the line: {cut}"
    );
    if withdrawn {
        db_batch(&db, "DELETE FROM memory.summaries").await;
    }
    say_ok(&core, &format!("Forget {line}.")).await;
    let whole = result_copies(&db, "call_expand_calls", MARK).await;
    let cut = result_copies(&db, "call_expand_cut", MARK).await;
    assert_eq!((whole, cut), ((0, 0), (0, 0)), "(whole result, cut result)");
}
