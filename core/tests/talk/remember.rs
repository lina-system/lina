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

/// A line replaced by one agent's private line: only that agent is told which line replaced it.
#[tokio::test]
async fn remember_names_a_private_successor_only_to_its_own_agent() {
    const NEW: &str = "Rowan moved to Porto in December.";
    let (db, _, _) = start_agents(
        "talk_remember_private_successor",
        &["alpha", "beta"],
        vec![],
    );
    page(&db, PAGE, "*").await;
    let old = line(&db, PAGE, "agent", "Rowan lives in Lisbon.").await;
    let private: i64 = q1(
        &db,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
         VALUES ('alpha', $1, '2026-11-21', 'agent', 'Rowan lives in Faro.') RETURNING line_id",
        &[&PAGE],
    )
    .await;
    db_exec(
        &db,
        "UPDATE memory.lines SET state = 'replaced', replaced_by = $2 WHERE line_id = $1",
        &[&old, &private],
    )
    .await;
    let args = json!({"text": NEW, "replaces": format!("line:{old}")});
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_alpha", remember (args.clone())), says("Known."),
            rcall!("call_beta", remember (args)), says("Known.")
        },
    );
    for agent in ["alpha", "beta"] {
        post(&core, agent, "I moved from there to Porto in December.").await;
    }
    let sent = m.requests();
    let alphas = res(&sent[1], "call_alpha").to_string();
    has! { &alphas; &format!("line:{old} was already replaced by line:{private}") };
    let betas = res(&sent[3], "call_beta").to_string();
    has! { &betas; &format!("line:{old} is already ended or replaced") };
    lacks! { &betas; &format!("line:{private}") };
}

#[tokio::test]
async fn remember_refusals_and_page_scope() {
    // 1. Secret, empty, long, bad ref, unserved about, and missing person message.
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
        has! { vs(&res(&sent[1], "call_agent"), "error"); "the core serves no agent 'beta'", "it serves: alpha" };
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
    say_ok(&core, "No, Sunday afternoon instead, not Saturday morning.").await;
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

#[tokio::test]
async fn remember_about_another_agent_shares_page_protects_sources_and_withdraws() {
    const AWAY: &str = "Agent b is away until 2026-12-25.";
    const AWAY_NEAR: &str = "Agent b is away until 2026-12-25 noon.";
    const BACK: &str = "Agent b returns on 2026-12-28.";
    const INVOICE: &str = "Agent b handles invoices in room 4.";
    const FORWARDED: &str = "Agent b moved to the annex.";
    const PRIVATE: &str = "Agent b prefers harbor briefings.";
    const OWNER_FACT: &str = "Rowan drinks chamomile tea.";

    let fwd = json!({"type": "forwarded", "text": FORWARDED, "from": "telegram user Ann Lee (@ann)", "date": "2026-12-21T05:00:00Z"});
    let mixed =
        json!({"parts": [{"type": "text", "text": "I heard about the schedule."}, fwd.clone()]});
    let alone = json!({"parts": [fwd]});

    // 1. Write on agent:b, read from c, reject b/c reading a's private source, refuse self/unknown/case-mismatch.
    let (db, _, _) = start_agents("talk_remember_agent", &["a", "b", "c"], vec![]);
    let r1 = rs! {
        rcall!("call_away", remember {"text": AWAY, "about": "b"}), says("Noted."),
        rcall!("call_owner", remember {"text": OWNER_FACT}), says("Tea."),
        rcall!("call_self", remember {"text": "Agent a is away until 2026-12-25.", "about": "a"}), says("No."),
        rcall!("call_unknown", remember {"text": "Agent ghost is away until 2026-12-25.", "about": "ghost"}), says("No."),
        rcall!("call_case", remember {"text": "Agent B is away until 2026-12-25.", "about": "B"}), says("No."),
        rcall!("call_fwd_mixed", remember {"text": FORWARDED, "about": "b"}), says("No."),
        rcall!("call_fwd_alone", remember {"text": FORWARDED, "about": "b"}), says("No."),
    };
    let (m1, core1) = run(&db, r1);
    post(&core1, "a", "By the way, agent b is away until Friday.").await;
    post(&core1, "a", "I drink chamomile tea.").await;
    post(&core1, "a", "Agent a is away until 2026-12-25.").await;
    post(&core1, "a", "Agent ghost is away until 2026-12-25.").await;
    post(&core1, "a", "Agent B is away until 2026-12-25.").await;
    done(&frames(&whole(talk(&core1, "a", mixed).await).await));
    done(&frames(&whole(talk(&core1, "a", alone).await).await));
    drop(core1);

    let sent1 = m1.requests();
    let away_ref = kept(&res(&sent1[1], "call_away"));
    let away_id: i64 = away_ref.strip_prefix("line:").unwrap().parse().unwrap();
    let owner_ref = kept(&res(&sent1[3], "call_owner"));
    for (idx, call, bad) in [
        (5, "call_self", "a"),
        (7, "call_unknown", "ghost"),
        (9, "call_case", "B"),
    ] {
        let msg = vs(&res(&sent1[idx], call), "error").to_owned();
        has! { &msg; bad, "a, b, c" };
    }
    let fwd_mixed = res(&sent1[11], "call_fwd_mixed");
    assert!(
        fwd_mixed.get("kept").is_none()
            && fwd_mixed["status"] == "refused"
            && fwd_mixed["reason"] == "forwarded",
        "{fwd_mixed}"
    );
    has! { vs(&res(&sent1[13], "call_fwd_alone"), "error"); "no message of the person's" };

    let source_uid: String = q1(
        &db,
        "SELECT m.uid FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id) WHERE s.line_id = $1",
        &[&away_id],
    )
    .await;
    let source_id: i64 = q1(
        &db,
        "SELECT s.message_id FROM memory.line_sources AS s WHERE s.line_id = $1",
        &[&away_id],
    )
    .await;
    let row = qrow(
        &db,
        "SELECT page_slug, agent_id, grade, text FROM memory.lines WHERE line_id = $1",
        &[&away_id],
    )
    .await;
    assert_eq!(
        (
            row.get::<_, String>(0),
            row.get::<_, String>(1),
            row.get::<_, String>(2),
            row.get::<_, String>(3),
        ),
        ("agent:b".into(), "*".into(), "agent".into(), AWAY.into())
    );
    assert_eq!(
        db_cnt(&db, "memory.lines WHERE page_slug = 'agent:b'").await,
        1
    );

    // Seed a private agent:b@a line sourced from a's private message to verify subject alone grants no access.
    db_exec(
        &db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth) VALUES ('agent:b@a', 'a', 'agent', 'b', '')",
        &[],
    )
    .await;
    let priv_id: i64 = q1(
        &db,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text) VALUES ('a', 'agent:b@a', '2026-12-21', 'agent', $1) RETURNING line_id",
        &[&PRIVATE],
    )
    .await;
    db_exec(
        &db,
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id, seen) VALUES ($1, $2, 'a', '2026-12-21')",
        &[&priv_id, &source_id],
    )
    .await;
    let priv_ref = format!("line:{priv_id}");

    // 2. c reads agent:b; neither b nor c can read a's source message or private agent:b@a line.
    let c_read = rcalls! {
        "c_search_away" => search {"query": "away"};
        "c_open_away" => open {"ref": away_ref.clone()};
        "c_open_src" => open {"ref": format!("msg:{source_uid}")};
        "c_search_priv" => search {"query": "harbor"};
        "c_open_priv" => open {"ref": priv_ref.clone()};
        "c_open_priv_page" => open {"ref": "page:agent:b@a"};
    };
    let b_read = rcalls! {
        "b_open_src" => open {"ref": format!("msg:{source_uid}")};
        "b_search_priv" => search {"query": "harbor"};
        "b_open_priv" => open {"ref": priv_ref.clone()};
        "b_open_priv_page" => open {"ref": "page:agent:b@a"};
    };
    let (m2, core2) = run(&db, rs! { c_read, says("Seen."), b_read, says("Checked.") });
    post(&core2, "c", "When is agent b away?").await;
    post(&core2, "b", "Can I read agent a's note?").await;
    drop(core2);

    let sent2 = m2.requests();
    let away_search = res(&sent2[1], "c_search_away");
    let away_lines: Vec<_> = arr(&away_search["hits"])
        .iter()
        .filter(|h| h["kind"] == "line")
        .collect();
    let [hit] = away_lines.as_slice() else {
        panic!("expected one shared line hit: {away_search}");
    };
    assert!(
        hit["ref"] == away_ref
            && hit["page"] == "page:agent:b"
            && hit["whose"] == "shared"
            && hit["excerpt"] == AWAY,
        "{hit}"
    );
    let opened_away = res(&sent2[1], "c_open_away");
    assert!(
        opened_away["page"] == "page:agent:b"
            && opened_away["text"] == AWAY
            && opened_away["sources"] == json!([]),
        "{opened_away}"
    );
    has! { vs(&res(&sent2[1], "c_open_src"), "error"); "not readable" };
    assert!(arr(&res(&sent2[1], "c_search_priv")["hits"]).is_empty());
    has! { vs(&res(&sent2[1], "c_open_priv"), "error"); "not readable" };
    has! { vs(&res(&sent2[1], "c_open_priv_page"), "error"); "not readable" };

    has! { vs(&res(&sent2[3], "b_open_src"), "error"); "not readable" };
    assert!(arr(&res(&sent2[3], "b_search_priv")["hits"]).is_empty());
    has! { vs(&res(&sent2[3], "b_open_priv"), "error"); "not readable" };
    has! { vs(&res(&sent2[3], "b_open_priv_page"), "error"); "not readable" };

    // 3. Duplicate check, similar refusal, keeps, cross-page replaces refusal, and replaces on agent:b.
    let r3 = rs! {
        rcall!("call_dup", remember {"text": AWAY, "about": "b"}), says("Known."),
        rcall!("call_near", remember {"text": AWAY_NEAR, "about": "b"}), says("Close."),
        rcall!("call_keeps", remember {"text": AWAY_NEAR, "about": "b", "keeps": away_ref.clone()}), says("Both."),
        rcall!("call_cross", remember {"text": BACK, "about": "b", "replaces": owner_ref.clone()}), says("Wrong page."),
        rcall!("call_replace", remember {"text": BACK, "about": "b", "replaces": away_ref.clone()}), says("Updated."),
        rcall!("call_invoice", remember {"text": INVOICE, "about": "b"}), says("Invoices."),
    };
    let (m3, core3) = run(&db, r3);
    post(&core3, "a", "Agent b is away until 2026-12-25.").await;
    post(&core3, "a", "Agent b is away until 2026-12-25 noon.").await;
    post(&core3, "a", "Keep both notes for agent b.").await;
    post(&core3, "a", "Agent b returns on 2026-12-28.").await;
    post(&core3, "a", "Actually agent b returns on 2026-12-28.").await;
    post(&core3, "a", "Agent b handles invoices in room 4.").await;
    drop(core3);

    let sent3 = m3.requests();
    assert_eq!(
        res(&sent3[1], "call_dup"),
        json!({"kept": away_ref, "known": true, "status": "held", "reason": "duplicate"})
    );
    let near = res(&sent3[3], "call_near");
    assert!(
        near["similar"]["ref"] == away_ref
            && near["similar"]["text"] == AWAY
            && near.get("kept").is_none(),
        "{near}"
    );
    let beside_ref = kept(&res(&sent3[5], "call_keeps"));
    assert_ne!(beside_ref, away_ref);
    has! { vs(&res(&sent3[7], "call_cross"), "error"); "not a line of that page" };
    let replaced = res(&sent3[9], "call_replace");
    let back_ref = kept(&replaced);
    let back_id: i64 = back_ref.strip_prefix("line:").unwrap().parse().unwrap();
    assert_eq!(replaced["replaced"], away_ref);
    let invoice_ref = kept(&res(&sent3[11], "call_invoice"));
    let invoice_id: i64 = invoice_ref.strip_prefix("line:").unwrap().parse().unwrap();
    let invoice_uid: String = q1(
        &db,
        "SELECT m.uid FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id) WHERE s.line_id = $1",
        &[&invoice_id],
    )
    .await;

    // 4. Correction reaches c's views; forget line: and forget msg: withdraw from every permitted derived view.
    let c_corrected = rcalls! {
        "c_search_back" => search {"query": "returns"};
        "c_open_old" => open {"ref": away_ref.clone()};
        "c_open_page" => open {"ref": "page:agent:b"};
        "c_search_invoice" => search {"query": "invoices"};
    };
    let c_after_forget = rcalls! {
        "c_after_back" => search {"query": "returns"};
        "c_after_invoice" => search {"query": "invoices"};
        "c_open_back" => open {"ref": back_ref.clone()};
        "c_open_invoice" => open {"ref": invoice_ref.clone()};
        "c_page_after" => open {"ref": "page:agent:b"};
    };
    let r4 = rs! {
        c_corrected, says("Updated view."),
        rcall!("forget_back", forget {"refs": [back_ref.clone()]}), says("Forgotten line."),
        rcall!("forget_invoice_msg", forget {"refs": [format!("msg:{invoice_uid}")]}), says("Forgotten message."),
        c_after_forget, says("Gone."),
    };
    let (m4, core4) = run(&db, r4);
    post(&core4, "c", "Check agent b status.").await;
    post(&core4, "a", &format!("Forget {back_ref}.")).await;
    post(&core4, "a", &format!("Forget msg:{invoice_uid}.")).await;
    post(&core4, "c", "Check agent b again.").await;
    drop(core4);

    let sent4 = m4.requests();
    let back_search = res(&sent4[1], "c_search_back");
    let back_hits = arr(&back_search["hits"]);
    assert!(
        back_hits
            .iter()
            .any(|h| h["ref"] == back_ref && h["page"] == "page:agent:b")
            && back_hits.iter().all(|h| h["ref"] != away_ref),
        "{back_hits:?}"
    );
    let old_opened = res(&sent4[1], "c_open_old");
    assert!(
        old_opened["state"] == "replaced"
            && old_opened["replaced_by"] == back_ref
            && old_opened["now"] == BACK,
        "{old_opened}"
    );
    let page_before_val = res(&sent4[1], "c_open_page");
    let page_before = vs(&page_before_val, "text");
    has! { page_before; BACK, AWAY_NEAR, &format!("[{away_ref}]") };
    lacks! { page_before; AWAY };
    assert!(
        arr(&res(&sent4[1], "c_search_invoice")["hits"])
            .iter()
            .any(|h| h["ref"] == invoice_ref && h["page"] == "page:agent:b")
    );

    assert_eq!(
        res(&sent4[3], "forget_back")["forgotten"],
        json!([back_ref])
    );
    assert_eq!(
        res(&sent4[5], "forget_invoice_msg")["forgotten"],
        json!([format!("msg:{invoice_uid}")])
    );

    assert!(arr(&res(&sent4[7], "c_after_back")["hits"]).is_empty());
    assert!(arr(&res(&sent4[7], "c_after_invoice")["hits"]).is_empty());
    has! { vs(&res(&sent4[7], "c_open_back"), "error"); "not readable" };
    has! { vs(&res(&sent4[7], "c_open_invoice"), "error"); "not readable" };
    let page_after_val = res(&sent4[7], "c_page_after");
    let page_after = vs(&page_after_val, "text");
    lacks! { page_after; BACK, INVOICE };

    assert_eq!(
        q1::<i64>(
            &db,
            "SELECT count(*) FROM memory.lines WHERE line_id = ANY($1)",
            &[&vec![back_id, invoice_id]],
        )
        .await,
        0
    );
    assert!(
        q1::<bool>(
            &db,
            "SELECT forgotten_at IS NOT NULL FROM talk.messages WHERE uid = $1",
            &[&invoice_uid],
        )
        .await
    );
    assert_eq!(
        q1::<i64>(
            &db,
            "SELECT count(*) FROM memory.reads WHERE line_id = $1",
            &[&invoice_id],
        )
        .await,
        0
    );
    assert!(
        q1::<bool>(
            &db,
            "SELECT bool_and(stale) FROM talk.conversations WHERE agent_id = 'a'",
            &[],
        )
        .await
    );
}

const FILED: &str = "Collects walnut spoons in Tromso.";

/// The person says `words` beside a text file that holds [`FILED`], and the agent calls remember with `args`.
async fn remember_beside_file(db: &Database, words: &str, args: Value) -> Value {
    let (m, core) = run(
        db,
        rs! { call1("call_filed", "remember", args), says("Done.") },
    );
    let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, FILED);
    let body = json!({"parts": [
        {"type": "text", "text": words},
        {"type": "file", "name": "ann.txt", "media_type": "text/plain", "data": data},
    ]});
    done(&frames(&whole(talk(&core, "alpha", body).await).await));
    res(m.requests().last().unwrap(), "call_filed")
}

#[tokio::test]
async fn remember_refuses_what_only_an_attached_file_states() {
    const SAID: &str = "Rowan lives in Lisbon.";
    let (db, _, _) = start_agents("talk_remember_file", &["alpha"], vec![]);
    page(&db, PAGE, "*").await;
    let old = line(&db, PAGE, "owner", SAID).await;
    for args in [
        json!({"text": FILED}),
        json!({"text": FILED, "replaces": format!("line:{old}")}),
    ] {
        let result = remember_beside_file(&db, "Look at this.", args).await;
        assert_eq!(result["reason"], "forwarded", "{result}");
    }
    let lines: Vec<String> = db_col(&db, "SELECT state || ': ' || text FROM memory.lines").await;
    assert_eq!(lines, [format!("current: {SAID}")]);
}

/// The block that quotes the file has a note and a dated label; neither counts as text of the file.
#[tokio::test]
async fn remember_keeps_what_the_person_says_beside_a_file() {
    let year = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).format("%Y");
    let dated = format!("Prefers the {year} calendar.");
    let (db, _, _) = start_agents("talk_remember_file_said", &["alpha"], vec![]);
    for (words, fact) in [
        ("I collect walnut spoons in Tromso.", FILED),
        ("I like this year's calendar more.", dated.as_str()),
    ] {
        let result = remember_beside_file(&db, words, json!({"text": fact})).await;
        assert!(result.get("kept").is_some(), "{result}");
    }
}

/// The agent asks `question` on a card, the person picks `answer`, and the agent then calls remember with `fact`.
/// Returns the texts of the lines that are stored, and the result of the call.
async fn remember_after_card(
    name: &str,
    question: &str,
    answer: &str,
    fact: &str,
) -> (Vec<String>, Value) {
    let ask = json!({"question": question, "choices": [answer, "Something else"], "recommend": "Something else",
        "reason": "It is not clear."});
    let r = rs! {
        call1("call_ask", "clarify", ask), says("I asked."),
        rcall!("call_carded", remember {"text": fact}), says("Done."),
    };
    let (db, m, core) = start_alpha(name, r);
    say_ok(&core, "Look at this.").await;
    let card = on_person(&core).await.remove(0);
    ans_ok(&core, vs(&card, "id"), json!({"option": answer})).await;
    let sent = until_requests(&m, 4).await;
    let kept = db_col(&db, "SELECT text FROM memory.lines").await;
    (kept, res(&sent[3], "call_carded"))
}

#[tokio::test]
async fn remember_takes_no_fact_from_the_agents_question_on_a_card() {
    const FACT: &str = "The person collects walnut spoons.";
    let (kept, _) = remember_after_card(
        "talk_remember_card_question",
        "Do you collect walnut spoons yourself?",
        "No",
        FACT,
    )
    .await;
    assert_eq!(kept, Vec::<String>::new());
}

#[tokio::test]
async fn remember_keeps_the_persons_answer_on_a_card() {
    const FACT: &str = "The person collects walnut spoons.";
    let (kept, _) = remember_after_card(
        "talk_remember_card_answer",
        "What do you collect?",
        "Walnut spoons",
        FACT,
    )
    .await;
    assert_eq!(kept, [FACT]);
}

/// A number that is no option of the card says nothing, also when the file beside it states the fact.
#[tokio::test]
async fn remember_takes_no_fact_from_a_file_beside_a_number_on_a_card() {
    let ask = json!({"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Friday", "reason": "It is free."});
    let r = rs! {
        call1("call_ask", "clarify", ask), says("I asked."),
        rcall!("call_carded", remember {"text": FILED}), says("Done.")
    };
    let (db, m, core) = start_alpha("talk_remember_card_number", r);
    say_ok(&core, "Plan the visit.").await;
    let card = on_person(&core).await.remove(0);
    let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, FILED);
    let body = json!({"parts": [
        {"type": "text", "text": "9"},
        {"type": "file", "name": "list.txt", "media_type": "text/plain", "data": data},
    ]});
    let url = format!("{}/goals/items/{}/talk", api(&core), vs(&card, "id"));
    whole(go(client().post(url).json(&body)).await).await;
    assert_eq!(res(&m.requests()[3], "call_carded")["kept"], Value::Null);
    assert_eq!(db_cnt(&db, "memory.lines").await, 0);
}

/// More than a bare "No", and still nothing of what the question says.
#[tokio::test]
async fn remember_takes_no_part_of_the_question_the_person_corrects_on_a_card() {
    const FACT: &str = "The person collects walnut spoons.";
    let (kept, _) = remember_after_card(
        "talk_remember_card_corrected",
        "Do you collect walnut spoons yourself?",
        "No, my neighbour does",
        FACT,
    )
    .await;
    assert_eq!(kept, Vec::<String>::new());
}

/// A bare yes states no fact, as in the chat. The agent is told so and what to ask, or it would claim to have kept it.
#[tokio::test]
async fn remember_asks_for_the_fact_after_a_bare_yes_on_a_card() {
    const FACT: &str = "The person collects walnut spoons.";
    let (kept, result) = remember_after_card(
        "talk_remember_card_yes",
        "Do you collect walnut spoons yourself?",
        "Yes",
        FACT,
    )
    .await;
    assert_eq!(kept, Vec::<String>::new());
    assert_eq!(result["reason"], "acknowledgement", "{result}");
    has! { vs(&result, "error"); "Nothing was written", "ask them to say it in their own words", "Do not tell them that it was remembered" };
}

/// A plain fact asked for on a card is kept after a yes, as in the chat.
#[tokio::test]
async fn remember_keeps_a_plain_fact_after_a_yes_on_a_card_and_not_after_a_no() {
    const FACT: &str = "The person has a dog.";
    let (kept, result) =
        remember_after_card("talk_remember_card_fact", "Do you have a dog?", "Yes", FACT).await;
    assert_eq!(kept, [FACT], "{result}");
    let (kept, _) = remember_after_card(
        "talk_remember_card_no_fact",
        "Do you have a dog?",
        "No",
        FACT,
    )
    .await;
    assert_eq!(kept, Vec::<String>::new());
}

#[tokio::test]
async fn remember_refuses_what_only_a_fetched_page_states() {
    let addr = serve_text("/ann.txt", FILED).await;
    let (db, _, _) = start_agents("talk_remember_page", &["alpha"], vec![]);
    let (m, core) = run(
        &db,
        rs! { rcall!("call_page", remember {"text": FILED}), says("Done.") },
    );
    say_ok(&core, &format!("Look at @url:http://{addr}/ann.txt")).await;
    let sent = m.requests();
    assert!(
        sent[0].body.to_string().contains(FILED),
        "the page was not read"
    );
    let result = res(sent.last().unwrap(), "call_page");
    assert_eq!(result["reason"], "forwarded", "{result}");
}

/// The person states the fact, then sends a file that holds it too while the turn still runs.
#[tokio::test]
async fn remember_keeps_what_the_person_said_before_they_sent_the_file_in_the_same_turn() {
    let (release, gate) = mpsc::channel();
    let r = rs! {
        Reply::Gated(vec!["One ".into(), "moment.".into()], gate),
        rcall!("call_both", remember {"text": FILED}), says("Noted.")
    };
    let (_db, m, core) = start_alpha("talk_remember_two_messages", r);
    let mut first = send(&core, "alpha", "I collect walnut spoons in Tromso.").await;
    let mut body = String::new();
    read(&mut first, &mut body, Some("event: assistant.delta")).await;
    let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, FILED);
    let list = json!({"parts": [
        {"type": "text", "text": "Here is my list."},
        {"type": "file", "name": "list.txt", "media_type": "text/plain", "data": data},
    ]});
    let second = frames(&whole(talk(&core, "alpha", list).await).await);
    assert_eq!(second[0].data["delivery"], "steered");
    release.send(()).unwrap();
    read(&mut first, &mut body, None).await;
    let result = res(m.requests().last().unwrap(), "call_both");
    assert!(result.get("kept").is_some(), "{result}");
}
