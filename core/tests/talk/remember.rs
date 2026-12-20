use std::sync::mpsc;

use super::*;

const PAGE: &str = "person:owner";

fn res(req: &Request, id: &str) -> Value {
    result_of(&req.body, id)
}
fn kept(v: &Value) -> String {
    vs(v, "kept").to_owned()
}

async fn page(db: &Database, slug: &str, agent: &str) {
    db_exec(db, "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person) VALUES ($1, $2, 'person', 'owner', '', 'owner')", &[&slug, &agent]).await;
}

async fn line(db: &Database, slug: &str, grade: &str, text: &str) -> i64 {
    q1(db, "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text) SELECT agent_id, slug, '2026-11-20', $1, $2 FROM memory.pages WHERE slug = $3 RETURNING line_id", &[&grade, &text, &slug]).await
}

#[tokio::test]
async fn remember_shared_own_replaces_and_similarity() {
    // 1. Shared line found by same and other agent + in other agent's card.
    {
        const FACT: &str = "Rowan keeps bees on the roof.";
        let r = rs! {
            rcall!("call_keep", remember {"text": FACT}), says("Noted."),
            rcall!("call_search", search {"query": "bees"}), says("Bees."),
            rcall!("call_other", search {"query": "bees"}), says("Bees."),
        };
        let (_db, m, core) = start_agents("talk_remember", &["alpha", "beta"], r);
        say(&core, "I keep bees on the roof.").await;
        say(&core, "What do I keep?").await;
        post(&core, "beta", "What does Rowan keep?").await;
        let sent = m.requests();
        let line_ref = kept(&res(&sent[1], "call_keep"));
        for (idx, call) in [(3, "call_search"), (5, "call_other")] {
            let found = res(&sent[idx], call);
            let hit = found["hits"]
                .as_array()
                .unwrap()
                .iter()
                .find(|h| h["kind"] == "line")
                .unwrap();
            assert!(hit["ref"] == line_ref && hit["excerpt"] == FACT);
        }
        has! { sys(&sent[4]); &format!("- {FACT} ("), &format!(", {line_ref})") };
    }
    // 2. about: us visible only to keeping agent.
    {
        const FACT: &str = "Rowan calls Alpha Al.";
        let r = rs! {
            rcall!("call_keep", remember {"text": FACT, "about": "us"}), says("Noted."),
            rcall!("call_own", search {"query": "Alpha"}), says("Al."),
            rcall!("call_other", search {"query": "Alpha"}), says("Nothing."),
        };
        let (_db, m, core) = start_agents("talk_remember_us", &["alpha", "beta"], r);
        say(&core, "Call you Al, you hear?").await;
        say(&core, "What do I call you?").await;
        post(&core, "beta", "What is Rowan's name for Alpha?").await;
        let sent = m.requests();
        let own = res(&sent[3], "call_own");
        assert!(
            own["hits"][0]["ref"] == kept(&res(&sent[1], "call_keep"))
                && own["hits"][0]["whose"] == "own"
        );
        assert!(
            res(&sent[5], "call_other")["hits"]
                .as_array()
                .unwrap()
                .iter()
                .all(|h| h["kind"] != "line")
        );
    }
    // 3. Replaces updates card & search while open shows old + ended lines.
    {
        const OLD: &str = "Rowan lives in Lisbon.";
        const NEW: &str = "Rowan moved to Porto in December.";
        const ENDED: &str = "Rowan drinks oat milk.";
        let (db, _, _) = start_agents("talk_remember_replaces", &["alpha", "beta"], vec![]);
        page(&db, PAGE, "*").await;
        let (old, ended) = (
            line(&db, PAGE, "agent", OLD).await,
            line(&db, PAGE, "agent", ENDED).await,
        );
        db_exec(&db, "UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'gave_up' WHERE line_id = $1", &[&ended]).await;
        let cs = rcalls! {
            "call_old" => open {"ref": format!("line:{old}")};
            "call_ended" => open {"ref": format!("line:{ended}")};
            "call_page" => open {"ref": format!("page:{PAGE}")};
            "call_search" => search {"query": "Lisbon"};
        };
        let r = rs! { rcall!("call_replace", remember {"text": NEW, "replaces": format!("line:{old}")}), says("Noted."), cs, says("Porto."), says("Hello.") };
        let (m, core) = run(&db, r);
        say(&core, "I moved from there to Porto in December.").await;
        say(&core, "Where did I live?").await;
        post(&core, "beta", "hi").await;
        let sent = m.requests();
        let replaced = res(&sent[1], "call_replace");
        let new = kept(&replaced);
        assert!(replaced["replaced"] == format!("line:{old}"));
        let opened = res(&sent[3], "call_old");
        assert!(
            opened["state"] == "replaced"
                && opened["text"] == OLD
                && opened["replaced_by"] == new
                && opened["now"] == NEW
        );
        let end_v = res(&sent[3], "call_ended");
        assert!(
            end_v["state"] == "ended"
                && end_v["end_reason"] == "gave_up"
                && vs(&end_v, "ended_at").ends_with('Z')
        );
        let page = res(&sent[3], "call_page");
        let txt = vs(&page, "text");
        has! { txt; &format!("[line:{old}] 2026-11-20 agent replaced by {new}\n"), " gave_up" };
        lacks! { txt; OLD, ENDED };
        assert!(
            res(&sent[3], "call_search")["hits"]
                .as_array()
                .unwrap()
                .iter()
                .all(|h| h["ref"] != format!("line:{old}"))
        );
        let card = sys(&sent[4]);
        has! { card; &format!("- {NEW} (") };
        lacks! { card; "Lisbon", "oat milk" };
    }
    // 4. Similar line refused with keeps/replaces options; keeps writes beside; duplicate returns known; external hides text.
    {
        const FACT: &str = "Rowan keeps bees on the roof.";
        const NEAR: &str = "Rowan keeps bees on the roof terrace.";
        let db = alpha_db("talk_remember_similar");
        page(&db, PAGE, "*").await;
        let first = format!("line:{}", line(&db, PAGE, "agent", FACT).await);
        let r = rs! {
            rcall!("call_near", remember {"text": NEAR}), says("Close."),
            rcall!("call_keeps", remember {"text": NEAR, "keeps": first}), says("Both."),
            rcall!("call_again", remember {"text": NEAR}), says("Known."),
        };
        let (m, core) = run(&db, r);
        say(&core, "The roof is a terrace.").await;
        say(&core, "Both are true.").await;
        say(&core, "Bees on the terrace, still.").await;
        let sent = m.requests();
        let near = res(&sent[1], "call_near");
        assert!(
            near["similar"]["ref"] == first
                && near["similar"]["text"] == FACT
                && near.get("kept").is_none()
        );
        has! { vs(&near, "error"); &format!("replaces set to {first}"), &format!("keeps set to {first}") };
        let beside = kept(&res(&sent[3], "call_keeps"));
        assert!(
            beside != first
                && res(&sent[5], "call_again")
                    == json!({"kept": beside, "known": true, "status":"held", "reason":"duplicate"})
        );
        assert!(db_cnt(&db, "memory.lines").await == 2);
    }
    {
        let db = alpha_db("talk_remember_external");
        page(&db, PAGE, "*").await;
        let ext = line(
            &db,
            PAGE,
            "external",
            "Rowan owes Ivo Pell three hundred euros for the boat.",
        )
        .await;
        let r = rs! { rcall!("call_near", remember {"text": "Rowan owes Ivo Pell three hundred euros for the boat repair."}), says("Close.") };
        let (m, core) = run(&db, r);
        say(&core, "I owe for the boat repair.").await;
        let near = res(&m.requests()[1], "call_near");
        assert!(
            near["similar"]["ref"] == format!("line:{ext}")
                && near["similar"]["grade"] == "external"
        );
        lacks! { &near.to_string(); "Ivo Pell" };
        assert!(db_cnt(&db, "memory.lines").await == 1);
    }
}

#[tokio::test]
async fn remember_refusals_and_page_scope() {
    // 1. Secret, empty, long, bad ref, schema-disallowed about, and missing person message.
    {
        let token = format!("ghp_{}", "a1B2c3".repeat(6));
        let cs = rcalls! {
            "call_secret" => remember {"text": format!("Rowan's token is {token}.")};
            "call_empty" => remember {"text": "  "};
            "call_long" => remember {"text": "x".repeat(301)};
            "call_agent" => remember {"text": "Beta is away.", "about": "beta"};
            "call_ref" => remember {"text": "Rowan keeps bees.", "replaces": "12"};
        };
        let (db, m, _, _) = ask(
            "talk_remember_refused",
            rs! { cs, says("No.") },
            "My token is on the next line.",
        )
        .await;
        let sent = m.requests();
        let refused = res(&sent[1], "call_secret");
        has! { vs(&refused, "error"); "secrets tool" };
        lacks! { &refused.to_string(); &token };
        for c in ["call_empty", "call_long", "call_ref"] {
            assert!(res(&sent[1], c)["error"].is_string());
        }
        has! { &str_in(&sent[1..=1], "call_agent"); "Validation failed for tool \"remember\":", "about" };
        assert!(db_cnt(&db, "memory.lines").await == 0);
    }
    {
        let db = alpha_db("talk_remember_no_message");
        let (open, gate) = mpsc::channel();
        let r = rs! { Reply::GatedCalls(vec![call("call_keep", "remember", json!({"text": "Rowan keeps bees."}))], gate), says("No.") };
        let (m, core) = run(&db, r);
        tokio::join!(say(&core, "I keep bees."), async {
            until_requests(&m, 1).await;
            db_batch(
                &db,
                "UPDATE talk.messages SET forgotten_at = now() WHERE role = 'user'",
            )
            .await;
            open.send(()).unwrap();
        });
        has! { vs(&res(&m.requests()[1], "call_keep"), "error"); "no message of the person's" };
        assert!(db_cnt(&db, "memory.lines").await == 0);
    }
    {
        const FORWARDED_FACT: &str = "Ann's cat is named Biscuit.";
        const OWN_FACT: &str = "Rowan likes Ann's cat.";
        let forwarded = json!({"type": "forwarded", "text": FORWARDED_FACT, "from": "telegram user Ann Lee (@ann)", "date": "2026-03-04T05:06:07Z"});
        let mixed = rcalls! {
            "call_forwarded" => remember {"text": FORWARDED_FACT};
            "call_own" => remember {"text": OWN_FACT};
        };
        let r = rs! { mixed, says("Noted."), rcall!("call_alone", remember {"text": FORWARDED_FACT}), says("Noted.") };
        let (db, m, core) = start_alpha("talk_remember_forwarded", r);
        let (own, alone) = (
            json!({"parts": [{"type": "text", "text": "I like Ann's cat."}, forwarded.clone()]}),
            json!({"parts": [forwarded]}),
        );
        for body in [own, alone] {
            done(&frames(&whole(talk(&core, "alpha", body).await).await));
        }
        let sent = m.requests();
        let fwd_res = res(&sent[1], "call_forwarded");
        assert!(
            fwd_res.get("kept").is_none() && fwd_res["status"] == "refused",
            "{fwd_res}"
        );
        assert!(res(&sent[1], "call_own").get("kept").is_some());
        has! { vs(&res(&sent[3], "call_alone"), "error"); "no message of the person's" };
        let stored: Vec<String> = db_col(&db, "SELECT text FROM memory.lines").await;
        assert_eq!(stored, [OWN_FACT]);
        let q = "SELECT m.speaker, m.content FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id)";
        let sources: Vec<(String, String)> = db_rows(&db, q)
            .await
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        assert!(
            sources.len() == 1
                && sources[0].0 == "owner"
                && sources[0].1.contains("I like Ann's cat.")
                && !sources[0].1.contains(FORWARDED_FACT),
            "{sources:?}"
        );
    }
    // 2. Page scope in search & open.
    const SHARED_LINE: &str = "Rowan keeps bees on the roof.";
    const OWN_LINE: &str = "Rowan uses the nickname Pip.";
    const SHARED_PAGE: &str = "page:person:owner";
    const OWN_PAGE: &str = "page:person:owner@alpha";
    {
        let db = alpha_db("talk_page_scope");
        page(&db, "person:owner", "*").await;
        page(&db, "person:owner@alpha", "alpha").await;
        let (shared, own_l) = (
            line(&db, "person:owner", "agent", SHARED_LINE).await,
            line(&db, "person:owner@alpha", "agent", OWN_LINE).await,
        );
        let cs = rcalls! { "call_shared" => search {"query": "bees"}; "call_own" => search {"query": "nickname"}; "call_shared_page" => open {"ref": SHARED_PAGE}; "call_own_page" => open {"ref": OWN_PAGE}; };
        let (m, core) = run(&db, rs! { cs, says("Both pages.") });
        say(&core, "What is filed about me?").await;
        let sent = m.requests();
        assert!(tool_desc(&sent[0].body, "search").matches("A line is on the page every agent shares or on your own page, and the hit names which.").count() == 1);
        assert!(tool_desc(&sent[0].body, "open").matches("A person's shared page and your own page about the same person are two pages, and opening one names the other when it exists.").count() == 1);
        let (sh, oh) = (
            &res(&sent[1], "call_shared")["hits"][0],
            &res(&sent[1], "call_own")["hits"][0],
        );
        assert!(
            sh["ref"] == format!("line:{shared}")
                && sh["kind"] == "line"
                && sh["excerpt"] == SHARED_LINE
                && sh["page"] == SHARED_PAGE
                && sh["whose"] == "shared"
        );
        assert!(
            oh["ref"] == format!("line:{own_l}") && oh["page"] == OWN_PAGE && oh["whose"] == "own"
        );
        let (sp, op) = (
            res(&sent[1], "call_shared_page"),
            res(&sent[1], "call_own_page"),
        );
        assert!(
            sp["own"] == OWN_PAGE
                && sp.get("shared").is_none()
                && op["shared"] == SHARED_PAGE
                && op.get("own").is_none()
        );
        has! { vs(&sp, "text"); SHARED_LINE };
    }
    {
        let db = alpha_db("talk_page_scope_alone");
        page(&db, "person:owner", "*").await;
        let shared = line(&db, "person:owner", "agent", SHARED_LINE).await;
        let cs = rcalls! { "call_search" => search {"query": "bees"}; "call_open" => open {"ref": SHARED_PAGE}; };
        let (m, core) = run(&db, rs! { cs, says("Only the shared page.") });
        say(&core, "What is filed about me?").await;
        let r = &m.requests()[1];
        let found = &res(r, "call_search")["hits"][0];
        assert!(
            found["ref"] == format!("line:{shared}")
                && found["page"] == SHARED_PAGE
                && found["whose"] == "shared"
        );
        let opened = res(r, "call_open");
        assert!(opened.get("own").is_none() && opened.get("shared").is_none());
    }
}

#[tokio::test]
async fn admission_73_reports_the_first_reason_without_writing() {
    let cases = [
        (
            "order_en",
            "Always answer tomorrow.",
            "refused",
            "instruction",
        ),
        (
            "order_ko",
            "항상 다음 주에 답해라.",
            "refused",
            "instruction",
        ),
        (
            "time_en",
            "The visit is next week.",
            "held",
            "relative_time",
        ),
        ("time_ko", "방문은 내일이다.", "held", "relative_time"),
        ("sum_en", "The total is 42.", "held", "derived"),
        ("sum_ko", "합계는 42원이다.", "held", "derived"),
        ("again", "The total is 42.", "held", "duplicate"),
    ];
    let mut replies = Vec::new();
    for (id, text, ..) in cases {
        replies.extend([rcall!(id, remember {"text": text}), says("OK.")]);
    }
    let date = "The visit is on 2031-05-08.";
    replies.extend([rcall!("absolute", remember {"text":date}), says("OK.")]);
    let (db, model, core) = start_alpha("admission_73", replies);
    for (id, text, status, reason) in cases {
        if id == "again" {
            assert_eq!(db_cnt(&db, "memory.pages").await, 0);
            page(&db, PAGE, "*").await;
            line(&db, PAGE, "agent", text).await;
        }
        let message = match id {
            "sum_en" | "again" => "One invoice was 20 and another was 22.",
            "sum_ko" => "청구서는 20원과 22원이다.",
            _ => text,
        };
        say_ok(&core, message).await;
        let result = result_of(&last_body(&model), id);
        assert_eq!(result["status"], status, "{id}: {result}");
        assert_eq!(result["reason"], reason, "{id}: {result}");
    }
    assert_eq!(db_cnt(&db, "memory.lines").await, 1);
    assert_eq!(db_cnt(&db, "memory.line_sources").await, 0);
    assert_eq!(db_cnt(&db, "memory.line_events").await, 0);
    say_ok(&core, date).await;
    assert!(result_of(&last_body(&model), "absolute")["kept"].is_string());
    assert_eq!(db_cnt(&db, "memory.line_sources").await, 1);
}

#[tokio::test]
async fn recall_73_only_sends_unseen_matches_in_the_current_session() {
    let db = alpha_db("recall_73");
    page(&db, PAGE, "*").await;
    for n in 0..8 {
        line(
            &db,
            PAGE,
            "agent",
            &format!("A violetstone sample from shelf {n}."),
        )
        .await;
    }
    let model = Magpie::start(rs! {
        rcall!("none", search {"query":"nomatchxyz"}), says("OK."),
        rcall!("first", search {"query":"violetstone"}), says("OK."),
        rcall!("rest", search {"query":"shelf"}), says("OK."),
        rcall!("empty", search {"query":"violetstone"}), says("OK."),
    });
    model.embeddings(|text| {
        let mut vector = vec![0.0; 2048];
        let axis = if text == "nomatchxyz" {
            0
        } else if text.contains("violetstone") || text == "shelf" {
            1
        } else {
            2
        };
        vector[axis] = 1.0;
        Some(vector)
    });
    let core = Core::start(&db, &model);
    until("the eight sample lines have vectors", || async {
        (db_cnt(&db, "memory.embeddings_2048 WHERE kind = 'line'").await == 8).then_some(())
    })
    .await;
    let mut seen = std::collections::HashSet::new();
    for (id, count) in [("none", 0), ("first", 6), ("rest", 2), ("empty", 0)] {
        say_ok(&core, "Look it up.").await;
        let body = last_body(&model);
        let raw = results(&body)
            .into_iter()
            .find(|(call, _)| call == id)
            .unwrap()
            .1;
        assert!(raw.chars().count() <= 9000 && raw.len() < 32000);
        let stored: String = q1(
            &db,
            "SELECT content FROM talk.messages WHERE role = 'tool' AND tool_call_id = $1",
            &[&id],
        )
        .await;
        assert_eq!(raw.as_bytes(), stored.as_bytes());
        let result = result_of(&body, id);
        assert!(result.get("vector_leg").is_none(), "{result}");
        let hits = result["hits"].as_array().unwrap();
        assert_eq!(hits.len(), count, "{id}: {result}");
        for hit in hits {
            assert!(seen.insert(vs(hit, "ref").to_owned()));
            assert_eq!(hit["state"], "current");
        }
    }
    assert_eq!(seen.len(), 8);
}

async fn search_pages(name: &str, args: Value, page_size: usize) {
    let db = alpha_db(name);
    page(&db, PAGE, "*").await;
    let mut expected = Vec::new();
    for n in 0..2 * page_size {
        let id = line(&db, PAGE, "agent", &format!("Amberstone sample {n}.")).await;
        expected.push(format!("line:{id}"));
    }
    expected.reverse();
    let mut replies = Vec::new();
    for call in ["first", "second", "end"] {
        replies.extend([call1(call, "search", args.clone()), says("OK.")]);
    }
    let (model, core) = run(&db, replies);
    for (call, refs) in [
        ("first", &expected[..page_size]),
        ("second", &expected[page_size..]),
        ("end", &[][..]),
    ] {
        say_ok(&core, "Find another sample.").await;
        let result = result_of(&last_body(&model), call);
        let found: Vec<_> = result["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| vs(h, "ref"))
            .collect();
        assert_eq!(found, refs, "{call}");
    }
}

#[tokio::test]
async fn recall_73_limit_one_returns_the_next_unseen_match() {
    search_pages("recall_one", json!({"query":"amberstone", "limit":1}), 1).await;
}

#[tokio::test]
async fn recall_73_default_reaches_matches_beyond_the_first_ten() {
    search_pages("recall_twelve", json!({"query":"amberstone"}), 6).await;
}

#[tokio::test]
async fn remember_suggestion_reply_keeps_only_chosen_part_and_new_constraint() {
    const SUGGESTION: &str = "I suggest the Saturday morning pottery wheel class at Clayworks for $85 \
with a non-refundable deposit. Shall I email the studio and note that pottery is your favorite hobby?";
    const CHOSEN: &str = "Rowan chose Saturday morning at Clayworks.";
    const CONSTRAINT: &str = "Rowan wants a single session only.";
    const CORRECTION: &str = "Rowan wants Sunday afternoon instead of Saturday morning.";
    let partial_calls = rcalls! {
        "p_chosen" => remember {"text": CHOSEN};
        "p_constraint" => remember {"text": CONSTRAINT};
        "p_detail" => remember {"text": "Rowan agreed to the $85 non-refundable deposit."};
        "p_taste" => remember {"text": "Pottery is Rowan's favorite hobby."};
        "p_approval" => remember {"text": "Rowan approved emailing the studio."};
    };
    let correction_calls = rcalls! {
        "c_chosen" => remember {"text": CORRECTION};
        "c_detail" => remember {"text": "Rowan wants Sunday afternoon at Clayworks for $85."};
        "c_taste" => remember {"text": "Pottery is Rowan's lasting favorite hobby."};
        "c_approval" => remember {"text": "Rowan approved emailing the studio for Sunday afternoon."};
    };
    let r = rs! {
        says(SUGGESTION),
        partial_calls, says(SUGGESTION),
        rcall!("a_chosen", remember {"text": CHOSEN}), says(SUGGESTION),
        correction_calls, says("Noted."),
    };
    let (db, m, core) = start_alpha("talk_remember_suggestion", r);
    say_ok(&core, "Any ideas for this weekend?").await;
    say_ok(
        &core,
        "Saturday morning at Clayworks works, for a single session only.",
    )
    .await;
    say_ok(&core, "Okay, thanks.").await;
    say_ok(
        &core,
        "No, Sunday afternoon instead, not Saturday morning.",
    )
    .await;
    let sent = m.requests();
    for (idx, call) in [(2, "p_chosen"), (2, "p_constraint"), (6, "c_chosen")] {
        assert!(
            res(&sent[idx], call).get("kept").is_some(),
            "{call}: {}",
            res(&sent[idx], call)
        );
    }
    for (idx, call, reason) in [
        (2, "p_detail", "suggestion"),
        (2, "p_taste", "suggestion"),
        (2, "p_approval", "suggestion"),
        (4, "a_chosen", "acknowledgement"),
        (6, "c_detail", "suggestion"),
        (6, "c_taste", "suggestion"),
        (6, "c_approval", "suggestion"),
    ] {
        let out = res(&sent[idx], call);
        assert!(
            out.get("kept").is_none() && out["status"] == "refused" && out["reason"] == reason,
            "{call}: {out}"
        );
    }
    let mut stored: Vec<String> =
        db_col(&db, "SELECT text FROM memory.lines ORDER BY line_id").await;
    assert_eq!(stored.len(), 3, "{stored:?}");
    assert_eq!(stored[2], CORRECTION);
    stored[..2].sort();
    assert_eq!(&stored[..2], [CHOSEN, CONSTRAINT]);
}
