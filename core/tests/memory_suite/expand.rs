//! Invariant tests for `memory::expand` (lina#1929): depth-2 ordered path descent, bounded
//! continuation without duplicates, forgotten-input omission, identical generic `"partly omitted"`
//! marker across causes, picture part references, cross-agent/cross-holder RLS isolation, and the
//! tool output byte limit.

use std::collections::HashSet;

use lina_core::RESULT_MAX;
use lina_core::memory::expand;
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};
use tokio_postgres::Client;
use uuid::Uuid;

use crate::{db_init, open_conv, owner, store};

const FORBIDDEN_REASON_KEYS: &[&str] = &[
    "reason",
    "cause",
    "error",
    "omitted",
    "omitted_count",
    "forgotten",
    "unreadable",
    "truncated",
    "depth_reached",
    "budget_hit",
];

struct MsgRow<'a> {
    agent: &'a str,
    conv: Uuid,
    holder: &'a str,
    uid: &'a str,
    speaker: &'a str,
    content: &'a str,
    native: Value,
}

async fn insert_turn_msg(o: &Client, m: MsgRow<'_>) -> (i64, i64, String) {
    let role = if m.speaker == "agent" {
        "assistant"
    } else {
        "user"
    };
    let row = o
        .query_one(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES (gen_random_uuid(), $1, $2, 'complete', 'test-model', 'medium')
             RETURNING turn_id, seq",
            &[&m.agent, &m.conv],
        )
        .await
        .unwrap();
    let tid: Uuid = row.get(0);
    let seq: i64 = row.get(1);
    let msg = o
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, holder, role, scope, content, content_sha256, ts, turn_id, speaker, native)
             VALUES ($1, 'agent', $2, $3, $4, 'agent', $5, 'x', now(), $6, $7, $8)
             RETURNING message_id, message_id::text || ':' || xmin::text",
            &[&m.uid, &m.agent, &m.holder, &role, &m.content, &tid, &m.speaker, &m.native],
        )
        .await
        .unwrap();
    (seq, msg.get(0), msg.get(1))
}

async fn store_sum(
    s: &Store,
    agent: &str,
    conv: Uuid,
    depth: i32,
    range: (i64, i64),
    revs: &[String],
    text: &str,
) -> (i64, String) {
    let (first_seq, last_seq) = range;
    sc! { s, agent, |tx| {
        tx.execute(
            "SELECT memory.store_summary($1, $2, $3, $4, $5, $6)",
            &[&conv, &depth, &first_seq, &last_seq, &revs, &text],
        )
        .await?;
        let row = tx
            .query_one(
                "SELECT summary_id, summary_id::text || ':' || xmin::text
                 FROM memory.summaries
                 WHERE conversation_id = $1 AND depth = $2 AND from_turn = $3 AND to_turn = $4",
                &[&conv, &depth, &first_seq, &last_seq],
            )
            .await?;
        Ok((row.get(0), row.get(1)))
    } }
}

async fn run_expand(s: &Store, agent: &str, args: Value) -> Value {
    expand::run(
        s,
        &AgentId::new(agent),
        &args,
        RESULT_MAX.min(expand::EXPAND_MAX_BYTES),
    )
    .await
    .expect("expand should succeed")
}

fn assert_generic_omitted(resp: &Value) {
    eq!(resp["status"], json!(expand::PARTLY_OMITTED), "{resp}");
    let obj = resp.as_object().expect("response is object");
    for key in FORBIDDEN_REASON_KEYS {
        ok!(
            !obj.contains_key(*key),
            "leaked diagnostic key {key}: {resp}"
        );
    }
}

/// Follows `next` until the read ends and returns every page.
async fn read_pages(s: &Store, agent: &str, mut args: Value) -> Vec<Value> {
    let mut pages: Vec<Value> = Vec::new();
    loop {
        ok!(pages.len() < 20, "pagination did not terminate: {pages:?}");
        let res = run_expand(s, agent, args.clone()).await;
        let next = res.get("next").cloned();
        pages.push(res);
        let Some(next) = next else {
            return pages;
        };
        args["next"] = next;
    }
}

fn block_refs(pages: &[Value]) -> Vec<&str> {
    pages
        .iter()
        .flat_map(|p| p["blocks"].as_array().unwrap())
        .map(|b| b["ref"].as_str().unwrap())
        .collect()
}

/// A stored summary over exactly these messages, in this order.
async fn summary_over(o: &Client, conv: Uuid, turn: i64, messages: &[i64]) -> i64 {
    let id: i64 = q1!(
        o,
        "INSERT INTO memory.summaries (agent_id, holder, conversation_id, depth, from_turn, to_turn, text)
         VALUES ('alpha', 'owner', $1, 0, $2, $2, 'over') RETURNING summary_id",
        conv,
        turn
    );
    ex!(
        o,
        "INSERT INTO memory.summary_inputs (summary_id, ordinal, agent_id, holder, source_kind, source_id, revision)
         SELECT $1, u.ord - 1, 'alpha', 'owner', 'message', u.id::text, u.id || ':1'
         FROM unnest($2::bigint[]) WITH ORDINALITY AS u(id, ord)",
        id,
        messages
    );
    id
}

struct Tree {
    conv: Uuid,
    root: i64,
    mids: [i64; 2],
    leaves: [i64; 4],
    msgs: Vec<(i64, String, String)>, // (message_id, uid, body)
}

async fn seed_depth_two(
    o: &Client,
    s: &Store,
    agent: &str,
    prefix: &str,
    bodies: [&str; 4],
) -> Tree {
    let conv = open_conv(o, agent, "app").await;
    let mut seqs = Vec::new();
    let mut revs = Vec::new();
    let mut msgs = Vec::new();
    for (i, body) in bodies.iter().enumerate() {
        let uid = format!("{prefix}:m{i}");
        let speaker = if i == 2 { "outside" } else { "owner" };
        let (seq, msg_id, rev) = insert_turn_msg(
            o,
            MsgRow {
                agent,
                conv,
                holder: "owner",
                uid: &uid,
                speaker,
                content: body,
                native: json!({}),
            },
        )
        .await;
        seqs.push(seq);
        revs.push(rev);
        msgs.push((msg_id, uid, (*body).to_owned()));
    }
    let mut leaves = [0i64; 4];
    let mut leaf_revs = Vec::new();
    for i in 0..4 {
        let (id, rev) = store_sum(
            s,
            agent,
            conv,
            0,
            (seqs[i], seqs[i]),
            std::slice::from_ref(&revs[i]),
            &format!("leaf {i}"),
        )
        .await;
        leaves[i] = id;
        leaf_revs.push(rev);
    }
    let (mid0, mid0_rev) = store_sum(
        s,
        agent,
        conv,
        1,
        (seqs[0], seqs[1]),
        &leaf_revs[0..2],
        "mid 0",
    )
    .await;
    let (mid1, mid1_rev) = store_sum(
        s,
        agent,
        conv,
        1,
        (seqs[2], seqs[3]),
        &leaf_revs[2..4],
        "mid 1",
    )
    .await;
    let (root, _) = store_sum(
        s,
        agent,
        conv,
        2,
        (seqs[0], seqs[3]),
        &[mid0_rev, mid1_rev],
        "root",
    )
    .await;
    Tree {
        conv,
        root,
        mids: [mid0, mid1],
        leaves,
        msgs,
    }
}

#[tokio::test]
async fn depth_two_summary_expands_originals_in_order_with_paths_and_no_model_calls() {
    let db = db_init("expand_depth_two", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 1).await;
    let tree = seed_depth_two(
        &o,
        &s,
        "alpha",
        "alpha",
        ["alpha zero", "alpha one", "external two", "alpha three"],
    )
    .await;

    let res = run_expand(&s, "alpha", json!({"ref": format!("sum:{}", tree.root)})).await;
    eq!(res["status"], json!(expand::COMPLETE), "{res}");
    ok!(res.get("next").is_none(), "{res}");
    eq!(cnt!(o, "public.model_calls"), 0);

    let blocks = res["blocks"].as_array().unwrap();
    eq!(blocks.len(), 4, "{res}");
    for (i, block) in blocks.iter().enumerate() {
        let mid = tree.mids[i / 2];
        let leaf = tree.leaves[i];
        let (_, ref uid, ref body) = tree.msgs[i];
        eq!(block["ref"], json!(format!("msg:{uid}")));
        eq!(block["kind"], json!("msg"));
        eq!(
            block["path"],
            json!(format!(
                "sum:{} > sum:{mid} > sum:{leaf} > msg:{uid}",
                tree.root
            ))
        );
        if i == 2 {
            ok!(
                block.get("text").is_none(),
                "external msg leaked plain text: {block}"
            );
            let ext = block["external"].as_str().unwrap();
            ok!(
                ext.contains("<external-data>") && ext.contains(body),
                "{ext}"
            );
        } else {
            eq!(block["text"], json!(body));
        }
    }
}

#[tokio::test]
async fn budget_and_visit_cuts_continue_without_duplicates_or_skips() {
    let db = db_init("expand_continue", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 1).await;
    let bodies = [
        "first message payload aaa bbb ccc",
        "second message payload ddd eee fff",
        "third message payload ggg hhh iii",
        "fourth message payload jjj kkk lll",
    ];
    let tree = seed_depth_two(&o, &s, "alpha", "alpha", bodies).await;
    let expected_refs: Vec<String> = tree
        .msgs
        .iter()
        .map(|(_, u, _)| format!("msg:{u}"))
        .collect();

    // Budget cut: 15 tokens = 45 chars fits one message per call.
    let mut cursor: Option<String> = None;
    let mut seen_refs = Vec::new();
    let mut seen_set = HashSet::new();
    let mut pages = 0usize;
    loop {
        pages += 1;
        let mut args = json!({"ref": format!("sum:{}", tree.root), "budget_tokens": 15});
        if let Some(next) = &cursor {
            args["next"] = json!(next);
        }
        let res = run_expand(&s, "alpha", args).await;
        for block in res["blocks"].as_array().unwrap() {
            let r = block["ref"].as_str().unwrap().to_owned();
            ok!(
                seen_set.insert(r.clone()),
                "duplicate block {r} on page {pages}"
            );
            seen_refs.push(r);
        }
        if let Some(next) = res.get("next").and_then(Value::as_str) {
            assert_generic_omitted(&res);
            cursor = Some(next.to_owned());
        } else {
            eq!(res["status"], json!(expand::COMPLETE), "{res}");
            break;
        }
        ok!(pages <= 10, "pagination did not terminate");
    }
    ok!(pages >= 2, "expected multiple pages, got {pages}");
    eq!(seen_refs, expected_refs);

    // Depth-1 continuation using only ref and next preserves depth 1 and returns the full intermediate summary text without descending.
    let mid_long = "MID_SUMMARY_TEXT_0123456789_ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    ex!(
        o,
        "UPDATE memory.summaries SET text = $2 WHERE summary_id = $1",
        tree.mids[0],
        mid_long
    );
    let mut dcursor: Option<String> = None;
    let mut rebuilt_mid0 = String::new();
    let mut dpages = 0usize;
    let mut saw_mid1 = false;
    loop {
        dpages += 1;
        let mut args = json!({"ref": format!("sum:{}", tree.root), "budget_tokens": 8});
        if let Some(next) = &dcursor {
            args["next"] = json!(next);
        } else {
            args["depth"] = json!(1);
        }
        let res = run_expand(&s, "alpha", args).await;
        assert_generic_omitted(&res);
        for block in res["blocks"].as_array().unwrap() {
            eq!(
                block["kind"],
                json!("sum"),
                "depth=1 continuation descended: {block}"
            );
            if block["ref"] == json!(format!("sum:{}", tree.mids[0])) {
                rebuilt_mid0.push_str(block["text"].as_str().unwrap());
            } else if block["ref"] == json!(format!("sum:{}", tree.mids[1])) {
                saw_mid1 = true;
            }
        }
        if let Some(next) = res.get("next").and_then(Value::as_str) {
            dcursor = Some(next.to_owned());
        } else {
            break;
        }
        ok!(dpages <= 10, "depth-1 pagination did not terminate");
    }
    ok!(
        dpages >= 3 && saw_mid1,
        "expected multi-page depth-1 scan, pages={dpages}"
    );
    eq!(rebuilt_mid0, mid_long);

    // Visit cap: max_visits = 2 traverses the tree incrementally with no duplicates or skips.
    let mut cursor: Option<String> = None;
    let mut visit_refs = Vec::new();
    let mut visit_set = HashSet::new();
    let mut vpages = 0usize;
    loop {
        vpages += 1;
        let mut args = json!({"ref": format!("sum:{}", tree.root), "max_visits": 2});
        if let Some(next) = &cursor {
            args["next"] = json!(next);
        }
        let res = run_expand(&s, "alpha", args).await;
        for block in res["blocks"].as_array().unwrap() {
            let r = block["ref"].as_str().unwrap().to_owned();
            ok!(
                visit_set.insert(r.clone()),
                "duplicate block {r} on visit page {vpages}"
            );
            visit_refs.push(r);
        }
        if let Some(next) = res.get("next").and_then(Value::as_str) {
            assert_generic_omitted(&res);
            cursor = Some(next.to_owned());
        } else {
            eq!(res["status"], json!(expand::COMPLETE), "{res}");
            break;
        }
        ok!(vpages <= 20, "visit-capped pagination did not terminate");
    }
    ok!(vpages >= 2, "expected multiple visit pages, got {vpages}");
    eq!(visit_refs, expected_refs);
}

#[tokio::test]
async fn forgotten_input_is_omitted_and_marker_matches_budget_depth_and_unreadable() {
    let db = db_init("expand_omission_marker", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 1).await;
    let canary = "CANARY_FORGOTTEN_SECRET_98127";
    let tree = seed_depth_two(
        &o,
        &s,
        "alpha",
        "alpha",
        ["kept zero", canary, "kept two", "kept three"],
    )
    .await;

    // 1. Budget cut.
    let budget_res = run_expand(
        &s,
        "alpha",
        json!({"ref": format!("sum:{}", tree.root), "budget_tokens": 10}),
    )
    .await;
    assert_generic_omitted(&budget_res);
    ok!(budget_res.get("next").is_some(), "{budget_res}");

    // 2. Depth cut (depth 1 stops at mid summaries on a depth-2 tree).
    let depth_res = run_expand(
        &s,
        "alpha",
        json!({"ref": format!("sum:{}", tree.root), "depth": 1}),
    )
    .await;
    assert_generic_omitted(&depth_res);
    let depth_blocks = depth_res["blocks"].as_array().unwrap();
    ok!(
        depth_blocks.iter().all(|b| b["kind"] == json!("sum")),
        "depth=1 descended past summaries: {depth_res}"
    );

    // 3. Forgotten input in a surviving summary (e.g. summary_inputs referencing a forgotten row).
    let conv_surv = open_conv(&o, "alpha", "goal").await;
    let (s0, m0, _) = insert_turn_msg(
        &o,
        MsgRow {
            agent: "alpha",
            conv: conv_surv,
            holder: "owner",
            uid: "alpha:surv0",
            speaker: "owner",
            content: "live sibling",
            native: json!({}),
        },
    )
    .await;
    let (_, m1, _) = insert_turn_msg(
        &o,
        MsgRow {
            agent: "alpha",
            conv: conv_surv,
            holder: "owner",
            uid: "alpha:surv1",
            speaker: "owner",
            content: canary,
            native: json!({}),
        },
    )
    .await;
    ex!(
        o,
        "UPDATE talk.messages SET content = '', forgotten_at = now() WHERE message_id = $1",
        m1
    );
    let sum_surv: i64 = q1!(
        o,
        "INSERT INTO memory.summaries (agent_id, holder, conversation_id, depth, from_turn, to_turn, text)
         VALUES ('alpha', 'owner', $1, 0, $2, $2, 'surv') RETURNING summary_id",
        conv_surv,
        s0
    );
    ex!(
        o,
        "INSERT INTO memory.summary_inputs (summary_id, ordinal, agent_id, holder, source_kind, source_id, revision)
         VALUES ($1, 0, 'alpha', 'owner', 'message', $2, $2 || ':1'),
                ($1, 1, 'alpha', 'owner', 'message', $3, $3 || ':1')",
        sum_surv,
        m1.to_string(),
        m0.to_string()
    );
    let forgotten_res = run_expand(&s, "alpha", json!({"ref": format!("sum:{sum_surv}")})).await;
    assert_generic_omitted(&forgotten_res);
    let serialized = forgotten_res.to_string();
    ok!(
        !serialized.contains(canary),
        "forgotten text leaked: {serialized}"
    );
    ok!(
        !serialized.contains("alpha:surv1"),
        "forgotten ref leaked: {serialized}"
    );
    let fblocks = forgotten_res["blocks"].as_array().unwrap();
    eq!(fblocks.len(), 1, "{forgotten_res}");
    eq!(fblocks[0]["ref"], json!("msg:alpha:surv0"));

    // A budget cut after encountering a forgotten input preserves the generic marker on continuation.
    let (s2, m2, _) = insert_turn_msg(
        &o,
        MsgRow {
            agent: "alpha",
            conv: conv_surv,
            holder: "owner",
            uid: "alpha:surv2",
            speaker: "owner",
            content: "second live message here",
            native: json!({}),
        },
    )
    .await;
    let sum_paged: i64 = q1!(
        o,
        "INSERT INTO memory.summaries (agent_id, holder, conversation_id, depth, from_turn, to_turn, text)
         VALUES ('alpha', 'owner', $1, 0, $2, $2, 'paged') RETURNING summary_id",
        conv_surv,
        s2
    );
    ex!(
        o,
        "INSERT INTO memory.summary_inputs (summary_id, ordinal, agent_id, holder, source_kind, source_id, revision)
         VALUES ($1, 0, 'alpha', 'owner', 'message', $2, $2 || ':1'),
                ($1, 1, 'alpha', 'owner', 'message', $3, $3 || ':1'),
                ($1, 2, 'alpha', 'owner', 'message', $4, $4 || ':1')",
        sum_paged,
        m1.to_string(),
        m0.to_string(),
        m2.to_string()
    );
    let page1 = run_expand(
        &s,
        "alpha",
        json!({"ref": format!("sum:{sum_paged}"), "budget_tokens": 5}),
    )
    .await;
    assert_generic_omitted(&page1);
    let next1 = page1["next"]
        .as_str()
        .expect("expected continuation")
        .to_owned();
    let page2 = run_expand(
        &s,
        "alpha",
        json!({"ref": format!("sum:{sum_paged}"), "budget_tokens": 50, "next": next1}),
    )
    .await;
    assert_generic_omitted(&page2);
    ok!(page2.get("next").is_none(), "{page2}");
    ok!(!page2.to_string().contains(canary));

    // Real forget withdraws the summaries and leaves expansion with the same generic marker.
    ex!(
        o,
        "UPDATE talk.messages SET forgotten_at = now(), content = '' WHERE message_id = $1",
        tree.msgs[1].0
    );
    let withdrawn_res = run_expand(&s, "alpha", json!({"ref": format!("sum:{}", tree.root)})).await;
    assert_generic_omitted(&withdrawn_res);
    eq!(withdrawn_res["blocks"], json!([]));
    ok!(!withdrawn_res.to_string().contains(canary));

    // 4. Unreadable input (missing summary id).
    let unreadable_res = run_expand(&s, "alpha", json!({"ref": "sum:999999999"})).await;
    assert_generic_omitted(&unreadable_res);
    eq!(unreadable_res["blocks"], json!([]));

    // All four causes return the exact same marker string.
    let markers = [
        budget_res["status"].as_str().unwrap(),
        depth_res["status"].as_str().unwrap(),
        forgotten_res["status"].as_str().unwrap(),
        unreadable_res["status"].as_str().unwrap(),
    ];
    eq!(markers, [expand::PARTLY_OMITTED; 4]);
    ok!(tree.conv != Uuid::nil());
}

#[tokio::test]
async fn pictures_in_originals_are_named_by_part_reference() {
    let db = db_init("expand_pictures", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&o, "alpha", "app").await;

    let owner_parts = json!({
        "parts": [
            {"type": "text", "text": "See both photos"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,R0lGODlhAQAB"}}
        ]
    });
    let (s0, _, r0) = insert_turn_msg(
        &o,
        MsgRow {
            agent: "alpha",
            conv,
            holder: "owner",
            uid: "alpha:pic-owner",
            speaker: "owner",
            content: "See both photos\n[image]\n[image]",
            native: owner_parts,
        },
    )
    .await;
    let ext_parts = json!({
        "parts": [
            {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,/9j/4AAQSkZJRg=="}}
        ]
    });
    let (s1, _, r1) = insert_turn_msg(
        &o,
        MsgRow {
            agent: "alpha",
            conv,
            holder: "owner",
            uid: "alpha:pic-ext",
            speaker: "outside",
            content: "attached diagram",
            native: ext_parts,
        },
    )
    .await;
    let (sum_id, _) = store_sum(&s, "alpha", conv, 0, (s0, s1), &[r0, r1], "photos").await;

    let res = run_expand(&s, "alpha", json!({"ref": format!("sum:{sum_id}")})).await;
    eq!(res["status"], json!(expand::COMPLETE), "{res}");
    let blocks = res["blocks"].as_array().unwrap();
    eq!(blocks.len(), 2, "{res}");
    eq!(
        blocks[0]["parts"],
        json!([
            "msg:alpha:pic-owner/pictures/0",
            "msg:alpha:pic-owner/pictures/1"
        ])
    );
    let t0 = blocks[0]["text"].as_str().unwrap();
    ok!(
        t0.contains("msg:alpha:pic-owner/pictures/0")
            && t0.contains("msg:alpha:pic-owner/pictures/1"),
        "{t0}"
    );
    eq!(blocks[1]["parts"], json!(["msg:alpha:pic-ext/pictures/0"]));
    let ext = blocks[1]["external"].as_str().unwrap();
    ok!(ext.contains("msg:alpha:pic-ext/pictures/0"), "{ext}");
}

#[tokio::test]
async fn the_calls_of_an_original_are_read_with_its_text_and_cut_like_it() {
    let db = db_init("expand_calls", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&o, "alpha", "app").await;
    let call = |name: &str, arguments: &str| json!({"id": name, "type": "function", "function": {"name": name, "arguments": arguments}});
    let said = [
        (
            "",
            json!([
                call("find", r#"{"day":"Friday"}"#),
                call("book", r#"{"seat":"12A"}"#)
            ]),
            "\ncall find {\"day\":\"Friday\"}\ncall book {\"seat\":\"12A\"}",
        ),
        (
            "I sent it.\n[image]",
            json!([call("mail", "{}")]),
            "I sent it.\n[image: msg:alpha:c1/pictures/0]\ncall mail {}",
        ),
    ];
    let mut ids = Vec::new();
    let mut turn = 0;
    for (i, (content, calls, _)) in said.iter().enumerate() {
        let (seq, id, _) = insert_turn_msg(
            &o,
            MsgRow {
                agent: "alpha",
                conv,
                holder: "owner",
                uid: &format!("alpha:c{i}"),
                speaker: "agent",
                content,
                native: if i == 1 {
                    json!({"parts": [{"type": "image_url"}]})
                } else {
                    json!({})
                },
            },
        )
        .await;
        ex!(
            o,
            "UPDATE talk.messages SET tool_calls = $2 WHERE message_id = $1",
            id,
            calls
        );
        ids.push(id);
        turn = seq;
    }
    let sum = summary_over(&o, conv, turn, &ids).await;

    // 5 tokens are 15 characters, so each message is cut inside its calls.
    let pages = read_pages(
        &s,
        "alpha",
        json!({"ref": format!("sum:{sum}"), "budget_tokens": 5}),
    )
    .await;
    eq!(pages[0]["blocks"][0]["text"], json!("\ncall find {\"da"));
    eq!(pages.last().unwrap()["status"], json!(expand::COMPLETE));
    for (i, (_, _, whole)) in said.iter().enumerate() {
        let read: String = pages
            .iter()
            .flat_map(|p| p["blocks"].as_array().unwrap())
            .filter(|b| b["ref"] == json!(format!("msg:alpha:c{i}")))
            .map(|b| b["text"].as_str().unwrap())
            .collect();
        eq!(read, *whole);
    }
}

#[tokio::test]
async fn other_agent_and_other_holder_summaries_are_not_returned() {
    let db = db_init("expand_isolation", &["alpha", "beta"]);
    let o = owner(&db).await;
    let s = store(&db, 1).await;

    // Alpha's private conversation summary.
    let alpha_conv = open_conv(&o, "alpha", "app").await;
    let (as0, _, ar0) = insert_turn_msg(
        &o,
        MsgRow {
            agent: "alpha",
            conv: alpha_conv,
            holder: "owner",
            uid: "alpha:priv0",
            speaker: "owner",
            content: "ALPHA_PRIVATE_CANARY",
            native: json!({}),
        },
    )
    .await;
    let (alpha_sum, _) =
        store_sum(&s, "alpha", alpha_conv, 0, (as0, as0), &[ar0], "alpha priv").await;

    // Second person and foreign group summaries owned by alpha.
    let other_pid: i64 = q1!(
        o,
        "INSERT INTO memory.people (name, owner) VALUES ('Second', false) RETURNING person_id"
    );
    let foreign_gid: i64 = q1!(
        o,
        "INSERT INTO memory.groups (name) VALUES ('Foreign') RETURNING group_id"
    );
    let other_holder = format!("roster:{other_pid}");
    let foreign_group = format!("group:{foreign_gid}");
    for (holder, tag, canary) in [
        (other_holder.as_str(), "other", "OTHER_HOLDER_CANARY"),
        (foreign_group.as_str(), "group", "FOREIGN_GROUP_CANARY"),
    ] {
        let conv: Uuid = q1!(
            o,
            "INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
             VALUES (gen_random_uuid(), 'alpha', $1, 'app', '') RETURNING conversation_id",
            holder
        );
        let (_, msg_id, _) = insert_turn_msg(
            &o,
            MsgRow {
                agent: "alpha",
                conv,
                holder,
                uid: &format!("alpha:{tag}-m"),
                speaker: "owner",
                content: canary,
                native: json!({}),
            },
        )
        .await;
        let sum_id: i64 = q1!(
            o,
            "INSERT INTO memory.summaries (agent_id, holder, conversation_id, depth, from_turn, to_turn, text)
             VALUES ('alpha', $1, $2, 0, 1, 1, $3) RETURNING summary_id",
            holder,
            conv,
            canary
        );
        ex!(
            o,
            "INSERT INTO memory.summary_inputs (summary_id, ordinal, agent_id, holder, source_kind, source_id, revision)
             VALUES ($1, 0, 'alpha', $2, 'message', $3, $3 || ':1')",
            sum_id,
            holder,
            msg_id.to_string()
        );

        let res = run_expand(&s, "alpha", json!({"ref": format!("sum:{sum_id}")})).await;
        assert_generic_omitted(&res);
        eq!(res["blocks"], json!([]));
        ok!(!res.to_string().contains(canary));

        // Parent summary owned by owner referencing a foreign holder child summary leaks nothing.
        let parent_sum: i64 = q1!(
            o,
            "INSERT INTO memory.summaries (agent_id, holder, conversation_id, depth, from_turn, to_turn, text)
             VALUES ('alpha', 'owner', $1, 1, 90, 90, 'parent') RETURNING summary_id",
            alpha_conv
        );
        ex!(
            o,
            "INSERT INTO memory.summary_inputs (summary_id, ordinal, agent_id, holder, source_kind, source_id, revision)
             VALUES ($1, 0, 'alpha', 'owner', 'summary', $2, $2 || ':1')",
            parent_sum,
            sum_id.to_string()
        );
        let parent_res = run_expand(&s, "alpha", json!({"ref": format!("sum:{parent_sum}")})).await;
        assert_generic_omitted(&parent_res);
        eq!(parent_res["blocks"], json!([]));
        ok!(!parent_res.to_string().contains(canary));
        ex!(
            o,
            "DELETE FROM memory.summaries WHERE summary_id = $1",
            parent_sum
        );

        // Tampered continuation referencing a foreign holder summary also returns no data.
        let forged_cursor = format!("v2:d2:o0:a:{alpha_sum},{sum_id}");
        let resumed = run_expand(
            &s,
            "alpha",
            json!({"ref": format!("sum:{alpha_sum}"), "next": forged_cursor}),
        )
        .await;
        assert_generic_omitted(&resumed);
        eq!(resumed["blocks"], json!([]));
        ok!(!resumed.to_string().contains(canary));
    }

    // Beta cannot read alpha's private summary.
    let cross_agent = run_expand(&s, "beta", json!({"ref": format!("sum:{alpha_sum}")})).await;
    assert_generic_omitted(&cross_agent);
    eq!(cross_agent["blocks"], json!([]));
    ok!(!cross_agent.to_string().contains("ALPHA_PRIVATE_CANARY"));

    // With lina.holder_default_owner = 'off' (#144) and no active holder, unnamed access sees nothing.
    let app = crate::connect_pg(&db.app_dsn()).await;
    batch!(app, "BEGIN");
    ex!(app, "SELECT set_config('lina.agent_id', 'alpha', true)");
    ex!(app, "SELECT set_config('lina.holder', '', true)");
    ex!(
        app,
        "SELECT set_config('lina.holder_default_owner', 'off', true)"
    );
    let visible_sum: Option<i64> = app
        .query_opt(
            "SELECT summary_id FROM memory.summaries WHERE summary_id = $1",
            &[&alpha_sum],
        )
        .await
        .unwrap()
        .map(|r| r.get(0));
    let visible_inputs: i64 = q1!(
        app,
        "SELECT count(*) FROM memory.summary_inputs WHERE summary_id = $1",
        alpha_sum
    );
    batch!(app, "ROLLBACK");
    eq!(visible_sum, None);
    eq!(visible_inputs, 0);
}

#[tokio::test]
async fn multibyte_expansion_stays_under_tool_output_limit_without_losing_text() {
    let db = db_init("expand_byte_limit", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&o, "alpha", "app").await;
    let body = "가".repeat(14_000); // 42,000 UTF-8 bytes > 32,000 RESULT_MAX
    let (s0, _, r0) = insert_turn_msg(
        &o,
        MsgRow {
            agent: "alpha",
            conv,
            holder: "owner",
            uid: "alpha:ko0",
            speaker: "owner",
            content: &body,
            native: json!({}),
        },
    )
    .await;
    let (sum_id, _) = store_sum(&s, "alpha", conv, 0, (s0, s0), &[r0], "ko").await;

    ok!(expand::EXPAND_MAX_BYTES < RESULT_MAX);
    let mut cursor: Option<String> = None;
    let mut rebuilt = String::new();
    let mut pages = 0usize;
    loop {
        pages += 1;
        let mut args =
            json!({"ref": format!("sum:{sum_id}"), "budget_tokens": expand::MAX_BUDGET_TOKENS});
        if let Some(next) = &cursor {
            args["next"] = json!(next);
        }
        let res = run_expand(&s, "alpha", args).await;
        let bytes = serde_json::to_string(&res).unwrap().len();
        ok!(
            bytes <= expand::EXPAND_MAX_BYTES,
            "page {pages} exceeded byte limit: {bytes}"
        );
        rebuilt.push_str(res["blocks"][0]["text"].as_str().unwrap());
        if let Some(next) = res.get("next").and_then(Value::as_str) {
            assert_generic_omitted(&res);
            cursor = Some(next.to_owned());
        } else {
            eq!(res["status"], json!(expand::COMPLETE), "{res}");
            break;
        }
        ok!(pages <= 10, "byte-limited pagination did not terminate");
    }
    ok!(
        pages >= 2,
        "expected multiple pages for 42 KB Korean message"
    );
    eq!(rebuilt, body);
}

#[tokio::test]
async fn a_page_with_more_to_read_is_the_same_whether_or_not_an_input_is_hidden() {
    let db = db_init("expand_hidden_continuation", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&o, "alpha", "app").await;
    let mut ids = Vec::new();
    let mut turn = 0;
    for uid in ["first", "hidden", "second", "third"] {
        let (seq, id, _) = insert_turn_msg(
            &o,
            MsgRow {
                agent: "alpha",
                conv,
                holder: "owner",
                uid: &format!("alpha:{uid}"),
                speaker: "owner",
                content: &format!("the {uid} message"),
                native: json!({}),
            },
        )
        .await;
        ids.push(id);
        turn = seq;
    }
    ex!(
        o,
        "UPDATE talk.messages SET content = '', forgotten_at = now() WHERE message_id = $1",
        ids[1]
    );
    let sum = summary_over(&o, conv, turn, &ids).await;
    let limits = [json!({"budget_tokens": 7}), json!({"max_visits": 1})];

    let mut with_hidden = Vec::new();
    for limit in &limits {
        let mut args = limit.clone();
        args["ref"] = json!(format!("sum:{sum}"));
        with_hidden.push((read_pages(&s, "alpha", args.clone()).await, args));
    }
    // The same summary, now without the row of the hidden input.
    ex!(
        o,
        "DELETE FROM memory.summary_inputs WHERE summary_id = $1 AND source_id = $2",
        sum,
        ids[1].to_string()
    );
    for (hidden, args) in with_hidden {
        let plain = read_pages(&s, "alpha", args).await;
        eq!(
            block_refs(&plain),
            ["msg:alpha:first", "msg:alpha:second", "msg:alpha:third"]
        );
        eq!(hidden.len(), plain.len());
        let (hidden_end, hidden_pages) = hidden.split_last().unwrap();
        let (plain_end, plain_pages) = plain.split_last().unwrap();
        eq!(hidden_pages, plain_pages);
        eq!(hidden_end["blocks"], plain_end["blocks"]);
        assert_generic_omitted(hidden_end);
        eq!(plain_end["status"], json!(expand::COMPLETE));
    }
}

#[tokio::test]
async fn a_partial_read_says_how_to_go_on_and_survives_a_change_between_calls() {
    let db = db_init("expand_change_between_calls", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 1).await;
    let bodies = [
        "opening message of the talk",
        "a long second message that one small page cannot hold",
        "outside message",
        "closing message of the talk",
    ];
    let tree = seed_depth_two(&o, &s, "alpha", "alpha", bodies).await;
    let root = format!("sum:{}", tree.root);
    let kept = ["msg:alpha:m0", "msg:alpha:m2", "msg:alpha:m3"];

    // At the depth limit every block names a reference that reads on from there.
    let shallow = run_expand(&s, "alpha", json!({"ref": root, "depth": 1})).await;
    assert_generic_omitted(&shallow);
    ok!(shallow["note"].is_string(), "{shallow}");
    let mut below = Vec::new();
    for block in shallow["blocks"].as_array().unwrap() {
        below.extend(read_pages(&s, "alpha", json!({"ref": block["ref"]})).await);
    }
    let whole = run_expand(&s, "alpha", json!({"ref": root})).await;
    ok!(whole.get("note").is_none(), "{whole}");
    eq!(block_refs(&below), block_refs(std::slice::from_ref(&whole)));

    // The first page takes m0, and the second stops inside m1.
    let first = run_expand(&s, "alpha", json!({"ref": root, "budget_tokens": 10})).await;
    ok!(first["note"].is_string(), "{first}");
    let second = run_expand(
        &s,
        "alpha",
        json!({"ref": root, "budget_tokens": 10, "next": first["next"]}),
    )
    .await;
    eq!(
        block_refs(&[first.clone(), second.clone()]),
        ["msg:alpha:m0", "msg:alpha:m1"]
    );
    ok!(second["blocks"][0]["text"].as_str().unwrap().len() < bodies[1].len());

    // m1 is out of the reader's sight by the next call: the rest follows, whole and once.
    let other: i64 = q1!(
        o,
        "INSERT INTO memory.people (name, owner) VALUES ('Second', false) RETURNING person_id"
    );
    ex!(
        o,
        "UPDATE talk.messages SET holder = $2 WHERE message_id = $1",
        tree.msgs[1].0,
        format!("roster:{other}")
    );
    let rest = read_pages(&s, "alpha", json!({"ref": root, "next": second["next"]})).await;
    eq!(block_refs(&rest), kept[1..]);
    ok!(rest[0]["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|b| b.get("offset").is_none()));
    assert_generic_omitted(rest.last().unwrap());
    ex!(
        o,
        "UPDATE talk.messages SET holder = 'owner' WHERE message_id = $1",
        tree.msgs[1].0
    );

    // Forgetting m1 withdraws the tree. The old token then reads like a summary that never was.
    ex!(
        o,
        "UPDATE talk.messages SET forgotten_at = now(), content = '' WHERE message_id = $1",
        tree.msgs[1].0
    );
    let resumed = json!({"ref": root, "next": second["next"]});
    let mut never = run_expand(&s, "alpha", json!({"ref": "sum:999999999"})).await;
    never["ref"] = json!(root);
    eq!(run_expand(&s, "alpha", resumed.clone()).await, never);
    eq!(never["note"], json!(expand::NO_SOURCE));

    // Only the levels above m1 are gone. Rebuilt, they are new references: the old token stays closed, and the
    // new root reads what is left.
    let mut kept_sums: Vec<(i64, i64, String)> = Vec::new();
    for id in [tree.leaves[0], tree.mids[1]] {
        kept_sums.extend(rows!(
            o,
            "SELECT from_turn, to_turn, summary_id::text || ':' || xmin::text
             FROM memory.summaries WHERE summary_id = $1",
            id => |r| (r.get(0), r.get(1), r.get(2))
        ));
    }
    let [(first, first_to, leaf_rev), (_, last, mid_rev)] = &kept_sums[..] else {
        panic!("forgetting m1 withdrew a summary it is not under: {kept_sums:?}");
    };
    let (_, new_mid) = store_sum(
        &s,
        "alpha",
        tree.conv,
        1,
        (*first, *first_to),
        std::slice::from_ref(leaf_rev),
        "mid 0 again",
    )
    .await;
    let (rebuilt, _) = store_sum(
        &s,
        "alpha",
        tree.conv,
        2,
        (*first, *last),
        &[new_mid, mid_rev.clone()],
        "root again",
    )
    .await;
    eq!(run_expand(&s, "alpha", resumed).await, never);
    let again = read_pages(
        &s,
        "alpha",
        json!({"ref": format!("sum:{rebuilt}"), "budget_tokens": 10}),
    )
    .await;
    eq!(block_refs(&again), kept);
    eq!(again.last().unwrap()["status"], json!(expand::COMPLETE));
}

#[tokio::test]
async fn a_summary_with_no_readable_source_says_so_like_a_missing_one() {
    let db = db_init("expand_no_source", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&o, "alpha", "app").await;
    let other: i64 = q1!(
        o,
        "INSERT INTO memory.people (name, owner) VALUES ('Second', false) RETURNING person_id"
    );
    let other = format!("roster:{other}");
    let mut ids = Vec::new();
    let mut turn = 0;
    for (uid, holder) in [("alpha:gone", "owner"), ("alpha:theirs", other.as_str())] {
        let (seq, id, _) = insert_turn_msg(
            &o,
            MsgRow {
                agent: "alpha",
                conv,
                holder,
                uid,
                speaker: "owner",
                content: "not for this reader",
                native: json!({}),
            },
        )
        .await;
        ids.push(id);
        turn = seq;
    }
    ex!(
        o,
        "UPDATE talk.messages SET content = '', forgotten_at = now() WHERE message_id = $1",
        ids[0]
    );
    let sum = summary_over(&o, conv, turn, &ids).await;

    let res = run_expand(&s, "alpha", json!({"ref": format!("sum:{sum}")})).await;
    assert_generic_omitted(&res);
    eq!(res["blocks"], json!([]));
    eq!(res["note"], json!(expand::NO_SOURCE));
    let mut missing = run_expand(&s, "alpha", json!({"ref": "sum:999999999"})).await;
    missing["ref"] = res["ref"].clone();
    eq!(res, missing);
    // A call that asked for no level has read nothing, so it must not claim there is nothing.
    let none = run_expand(
        &s,
        "alpha",
        json!({"ref": format!("sum:{sum}"), "depth": 0}),
    )
    .await;
    ok!(none["note"] != json!(expand::NO_SOURCE), "{none}");
}
