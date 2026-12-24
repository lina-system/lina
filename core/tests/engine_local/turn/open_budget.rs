//! Every page of `open` stays under its byte limit and moves on, whatever surrounds the text (lina#2359).

use super::line_chain::{parsed, turn};
use super::*;
use lina_core::artifacts;
use lina_core::goals::RunId;

const LIMIT: usize = 24 * 1024;

/// Opens `reference` from `at` to its end; the first page and the whole text.
async fn read_whole(c: &TurnCtx, name: &str, reference: &str, at: i64) -> (Value, String) {
    let (mut at, mut whole, mut first) = (at, String::new(), None);
    loop {
        let id: &str = format!("{name}-{at}").leak();
        let call = [(id, "open", json!({"ref": reference, "at": at}))];
        let page = turn(&c.core, &c.stand_in, "alpha", "Read it.", &call)
            .await
            .remove(0);
        let size = c.answer(id)["text"].as_str().unwrap().len();
        assert!(size <= LIMIT, "{name} at {at}: {size} bytes");
        assert!(page.get("error").is_none(), "{name} at {at}: {page}");
        match page["external"].as_str() {
            // The block opens with its tag, its note and the item's label, and ends with its closing tag.
            Some(block) => {
                let quoted: Vec<&str> =
                    block.lines().filter_map(|l| l.strip_prefix("> ")).collect();
                whole += &quoted.join("\n");
            }
            None => whole += page["text"].as_str().unwrap(),
        }
        let next = page["next"].as_i64();
        first.get_or_insert(page);
        let Some(next) = next else {
            return (first.unwrap(), whole);
        };
        assert!(next > at, "{name} at {at}: next is {next}");
        at = next;
    }
}

fn long(glyph: &str, name: &str) -> String {
    format!("{name} starts {} {name} ends", glyph.repeat(8_500))
}

async fn budget_ctx(name: &str) -> TurnCtx {
    let c = TurnCtx::new(name).await;
    c.owner
        .execute(
            "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth) VALUES ('depot', '*', 'concept', $1, $2)",
            &[&"🏷".repeat(9_000), &long("가", "page")],
        )
        .await
        .unwrap();
    c.stand_in.next(&[answer_frame("hello", None, "Noted.")]);
    c.post("Keep the notes.").await;
    c
}

async fn line(c: &TurnCtx, grade: &str, text: &str) -> i64 {
    c.scalar(
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text) VALUES ('*', 'depot', '2026-11-20', $1, $2) RETURNING line_id",
        &[&grade, &text],
    )
    .await
}

/// A line and the one that replaces it.
async fn replaced(c: &TurnCtx, old_text: &str, new_text: &str) -> (i64, i64) {
    let (old, new) = (
        line(c, "agent", old_text).await,
        line(c, "agent", new_text).await,
    );
    c.owner
        .execute(
            "UPDATE memory.lines SET state = 'replaced', replaced_by = $2 WHERE line_id = $1",
            &[&old, &new],
        )
        .await
        .unwrap();
    (old, new)
}

#[tokio::test]
async fn a_long_current_value_leaves_room_for_the_replaced_line_and_can_be_read_on() {
    let c = budget_ctx("open_budget_now").await;
    let (old_text, new_text) = (long("나", "old"), long("🧵", "new"));
    let (old, new) = replaced(&c, &old_text, &new_text).await;

    let (first, whole) = read_whole(&c, "old", &format!("line:{old}"), 0).await;
    assert_eq!(whole, old_text);
    assert_eq!(first["current"], format!("line:{new}"));
    let shown = first["now"].as_str().unwrap();
    let from = first["now_next"]
        .as_i64()
        .expect("a cut value says where it goes on");
    let (_, rest) = read_whole(&c, "new", &format!("line:{new}"), from).await;
    assert_eq!(format!("{shown}{rest}"), new_text);
}

#[tokio::test]
async fn no_fixed_field_of_any_kind_stops_the_text() {
    let c = budget_ctx("open_budget_fields").await;
    let page = long("가", "page");
    let (sourced, noticed) = (long("다", "sourced"), long("라", "noticed"));
    let many = line(&c, "agent", &sourced).await;
    let notice = line(&c, "external", &noticed).await;
    c.owner
        .execute(
            "WITH said AS (
                INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts)
                SELECT 'alpha:many-' || n, 'agent', 'alpha', 'user', 'agent', 'a note', 'x', now()
                FROM generate_series(1, 2000) AS n RETURNING message_id
             )
             INSERT INTO memory.line_sources (line_id, message_id, agent_id)
             SELECT line_id, message_id, '*' FROM said, unnest($1::bigint[]) AS line_id",
            &[&vec![many, notice]],
        )
        .await
        .unwrap();
    let told = long("마", "told");
    c.owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, role, scope, author, grade, content, content_sha256, ts)
             VALUES ('alpha:told', 'agent', 'alpha', 'user', 'agent', $1, 'external', $2, 'x', now())",
            &[&"✍".repeat(9_000), &told],
        )
        .await
        .unwrap();
    let handed = long("📎", "handed");
    let sha256 = artifacts::sha256(handed.as_bytes());
    let run: Uuid = c
        .scalar(
            "WITH talked AS (
                INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                VALUES (gen_random_uuid(), 'alpha', 'goal', 'Goal') RETURNING conversation_id
             ), goal AS (
                INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
                SELECT gen_random_uuid(), 'alpha', conversation_id, 'Depot', 'Check' FROM talked RETURNING goal_id
             ), task AS (
                INSERT INTO goals.tasks (task_id, goal_id, n, title, purpose, done_when, kind, brief, state)
                SELECT gen_random_uuid(), goal_id, 1, 'Write', 'Write', 'Written', 'other', 'write', 'done' FROM goal
                RETURNING task_id
             )
             INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, verified_by)
             SELECT gen_random_uuid(), task_id, 1, 'write', 'plan', 'proven', 'core' FROM task RETURNING run_id",
            &[],
        )
        .await;
    c.owner
        .execute(
            "INSERT INTO goals.artifacts (run_id, name, sha256, bytes) VALUES ($1, 'notes.md', $2, $3)",
            &[
                &run,
                &sha256.as_slice(),
                &i64::try_from(handed.len()).unwrap(),
            ],
        )
        .await
        .unwrap();
    let staged = artifacts::blob(&c.core.home, RunId(run), &sha256);
    fs::create_dir_all(staged.parent().unwrap()).unwrap();
    fs::write(staged, &handed).unwrap();

    for (name, reference, text, omitted) in [
        ("sourced", format!("line:{many}"), &sourced, true),
        ("noticed", format!("line:{notice}"), &noticed, true),
        ("told", "msg:alpha:told".to_owned(), &told, false),
        ("handed", format!("file:{run}/notes.md"), &handed, false),
    ] {
        let (first, whole) = read_whole(&c, name, &reference, 0).await;
        assert!(
            whole == *text,
            "{name} lost text: {} of {} bytes",
            whole.len(),
            text.len()
        );
        assert_eq!(first["sources_omitted"].is_number(), omitted, "{name}");
        if omitted {
            let listed = first["sources"].as_array().unwrap().len() as u64;
            assert_eq!(
                listed + first["sources_omitted"].as_u64().unwrap(),
                2_000,
                "{name}"
            );
        }
    }
    let (first, whole) = read_whole(&c, "page", "page:depot", 0).await;
    assert!(whole.starts_with(&page), "the page lost text of its own");
    assert!(first["title"].as_str().unwrap().ends_with("..."));
}

#[tokio::test]
async fn no_cut_splits_a_secret() {
    let c = budget_ctx("open_budget_secret").await;
    let body = "Zq7Xw9Lm";
    let key = format!(" sk-proj-{}", body.repeat(6));
    let block = [
        "\n-----BEGIN ",
        "PRIVATE KEY-----\n",
        &format!("{0}+{0}/{1}\n", body.repeat(3), &body.repeat(2)[2..]).repeat(50),
        "-----END ",
        "PRIVATE KEY-----",
    ]
    .concat();
    let (key_mask, block_mask) = (" «redacted:sk-…»", "\n[REDACTED PRIVATE KEY]".repeat(52));
    let block_mask = block_mask.as_str();

    // The first of each pair crosses the cut of `now`, the second the end of a page.
    for (before, secret, mask) in [
        (1_985, &key, key_mask),
        (7_985, &key, key_mask),
        (1_992, &key, key_mask),
        (7_992, &key, key_mask),
        (1_500, &block, block_mask),
        (7_000, &block, block_mask),
        (4_800, &block, block_mask),
    ] {
        let start = "a".repeat(before);
        let (old, new) = replaced(&c, "short", &format!("{start}{secret}\nend")).await;
        let masked = format!("{start}{mask}\nend");
        let (_, whole) = read_whole(&c, &format!("whole-{new}"), &format!("line:{new}"), 0).await;
        assert!(
            whole == masked,
            "{before} letters, pages: {}",
            &whole[before..]
        );

        let (first, _) = read_whole(&c, &format!("old-{new}"), &format!("line:{old}"), 0).await;
        let shown = first["now"].as_str().unwrap();
        let from = first["now_next"].as_i64().unwrap();
        let (_, rest) = read_whole(&c, &format!("rest-{new}"), &format!("line:{new}"), from).await;
        let whole = format!("{shown}{rest}");
        assert!(
            whole == masked,
            "{before} letters, now: {}",
            &whole[before..]
        );
    }

    // Quoted text has a mark in front of each line, so a page may not start at the name of a form field.
    let form = format!(
        "{}\na=1&accessToken={body}{body}&b=2\nend",
        "a".repeat(7_975)
    );
    let notice = line(&c, "external", &form).await;
    let (_, whole) = read_whole(&c, "form", &format!("line:{notice}"), 0).await;
    assert!(whole.contains("a=1&accessToken="), "{}", &whole[7_900..]);
    assert!(!whole.contains(body), "{}", &whole[7_900..]);

    let title = format!("{}{key}", "a".repeat(995));
    c.owner
        .execute(
            "UPDATE memory.pages SET title = $1 WHERE slug = 'depot'",
            &[&title],
        )
        .await
        .unwrap();
    let (page, whole) = read_whole(&c, "titled", "page:depot", 0).await;
    assert_eq!(page["title"], format!("{} «red...", "a".repeat(995)));
    assert!(
        !whole.contains(body),
        "a page of the brain page shows a key"
    );
}

/// The page that starts at such a line puts the line's reference in front of it, and a forget still finds the next line.
#[tokio::test]
async fn a_named_secret_at_the_start_of_a_page_stays_masked() {
    let c = budget_ctx("open_budget_named").await;
    let body = "Zq7Xw9Lm";
    let text = format!("{}\nAPI_KEY={}\nend", "a".repeat(7_930), body.repeat(10));
    c.owner
        .execute(
            "WITH page AS (
                INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth) VALUES ('shed', '*', 'concept', 'Shed', '') RETURNING slug
             )
             INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             SELECT '*', slug, '2026-11-20', 'agent', $1 FROM page",
            &[&text],
        )
        .await
        .unwrap();
    let (first, whole) = read_whole(&c, "shed", "page:shed", 0).await;
    assert!(first["next"].is_number(), "one page holds it all: {first}");
    assert!(whole.contains("API_KEY="), "{whole}");
    assert!(!whole.contains(body), "{}", &whole[7_900..]);

    let kept: i64 = c
        .scalar(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             VALUES ('*', 'shed', '2026-11-21', 'agent', 'The spare handle is under the blue pot.') RETURNING line_id",
            &[],
        )
        .await;
    let (_, whole) = read_whole(&c, "pot", "page:shed", 0).await;
    assert!(whole.contains("blue pot"), "{}", &whole[7_900..]);
    // The stand-in engine stores no results, so the pages are kept here as the engine would.
    let opened =
        "SELECT call_id FROM talk.tool_calls WHERE call_id LIKE 'pot-%' OR call_id LIKE 'shed-%'";
    for row in c.owner.query(opened, &[]).await.unwrap() {
        let id: &str = row.get(0);
        c.owner
            .execute(
                "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, tool_call_id, tool_name, grade, content, content_sha256, ts)
                 SELECT $1, 'agent', agent_id, conversation_id::text, conversation_id::text, turn_id, 'tool', $1, 'open', 'agent', $2, encode(sha256(convert_to($2, 'UTF8')), 'hex'), now()
                 FROM talk.tool_calls WHERE call_id = $1",
                &[&id, &parsed(&c.stand_in, id).to_string()],
            )
            .await
            .unwrap();
    }
    let forgotten = format!("line:{kept}");
    let calls = [("forget-pot", "forget", json!({"refs": [forgotten]}))];
    let got = turn(
        &c.core,
        &c.stand_in,
        "alpha",
        &format!("Forget {forgotten}."),
        &calls,
    )
    .await;
    assert_eq!(got[0]["forgotten"], json!([forgotten]), "{}", got[0]);
    let left: Vec<String> = c
        .owner
        .query(
            "SELECT content FROM talk.messages WHERE role = 'tool' AND tool_name = 'open' ORDER BY message_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert!(
        left.iter()
            .any(|text| text.contains("This item was forgotten.")),
        "{left:?}"
    );
    assert!(
        left.iter().any(|text| text.contains("API_KEY=")),
        "{left:?}"
    );
    assert!(
        !left.iter().any(|text| text.contains("blue pot")),
        "{left:?}"
    );
}

#[tokio::test]
async fn a_finding_with_many_sources_reads_to_its_end() {
    let c = budget_ctx("open_budget_finding").await;
    let (_, one, two) =
        super::learned_findings::seed_finding_with(&c, "seed", "Seed", "Seed summary.").await;
    let summary = long("🧵", "summary");
    let store = crate::Store::connect(&c.database.app_dsn(), 1)
        .await
        .unwrap();
    let finding: Uuid = store
        .scoped(&crate::AgentId::new("alpha"), async |tx| {
            let spans: Vec<i64> = tx
                .query_one(
                    "SELECT array_agg(memory.add_span(s.source_id, a, b))
                     FROM memory.spans AS s, generate_series(0, 19) AS a, generate_series(a + 1, 20) AS b
                     WHERE s.span_id = ANY ($1)",
                    &[&vec![one, two]],
                )
                .await?
                .get(0);
            let passages = json!([{"id": "summary", "field": "summary", "text": summary, "by": "review", "span_ids": spans}]);
            Ok(tx
                .query_one(
                    "SELECT finding_id FROM memory.save_finding('many', NULL, 'Many', $1, NULL)",
                    &[&passages],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();

    let (first, whole) = read_whole(&c, "finding", &format!("finding:{finding}@v1"), 0).await;
    assert_eq!(whole, format!("Title: Many\nSummary: {summary}"));
    let listed = first["sources"].as_array().unwrap().len() as u64;
    // The 420 passages, then the two messages they are from.
    assert_eq!(listed + first["sources_omitted"].as_u64().unwrap(), 422);
}

#[tokio::test]
async fn many_goals_with_one_title_are_listed_in_part_and_counted() {
    let c = budget_ctx("open_budget_goals").await;
    c.owner
        .execute(
            "WITH talked AS (
                INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                SELECT gen_random_uuid(), 'alpha', 'goal', 'Goal' FROM generate_series(1, 1500) RETURNING conversation_id
             )
             INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
             SELECT gen_random_uuid(), 'alpha', conversation_id, 'Same', 'Check' FROM talked",
            &[],
        )
        .await
        .unwrap();
    let call = [("goals", "open", json!({"ref": "goal:Same"}))];
    let answer = turn(&c.core, &c.stand_in, "alpha", "Read it.", &call)
        .await
        .remove(0);
    let listed = answer["goals"].as_array().unwrap().len() as u64;
    assert!(listed > 0);
    assert_eq!(listed + answer["goals_omitted"].as_u64().unwrap(), 1_500);
}

#[tokio::test]
async fn an_item_whose_ref_alone_fills_the_limit_is_refused() {
    let c = budget_ctx("open_budget_refusal").await;
    let uid = format!("alpha:{}", "x".repeat(30_000));
    c.owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', 'user', 'agent', 'short note', 'x', now())",
            &[&uid],
        )
        .await
        .unwrap();
    let call = [("refused", "open", json!({"ref": format!("msg:{uid}")}))];
    let answer = turn(&c.core, &c.stand_in, "alpha", "Read it.", &call)
        .await
        .remove(0);
    assert!(answer["error"].is_string(), "{answer}");
    assert!(answer.get("next").is_none(), "{answer}");
}
