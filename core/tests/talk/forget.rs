//! Talk-path forgetting: explicit selection, natural-language deictic resolution, core refusals,
//! compacted summary invalidation, and pre-dispatch briefing freshness checks (lina#95).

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
