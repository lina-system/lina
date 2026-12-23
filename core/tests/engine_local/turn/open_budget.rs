//! Every page of `open` stays under its byte limit and moves on, whatever surrounds the text (lina#2359).

use super::line_chain::turn;
use super::*;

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
            // The block opens with its tag, its note and the item's label; the texts here are one line.
            Some(block) => whole += block.lines().nth(3).unwrap().strip_prefix("> ").unwrap(),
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

#[tokio::test]
async fn a_long_current_value_leaves_room_for_the_replaced_line_and_can_be_read_on() {
    let c = budget_ctx("open_budget_now").await;
    let (old_text, new_text) = (long("나", "old"), long("🧵", "new"));
    let (old, new) = (
        line(&c, "agent", &old_text).await,
        line(&c, "agent", &new_text).await,
    );
    c.owner
        .execute(
            "UPDATE memory.lines SET state = 'replaced', replaced_by = $2 WHERE line_id = $1",
            &[&old, &new],
        )
        .await
        .unwrap();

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
            "INSERT INTO goals.artifacts (run_id, name, sha256, bytes) VALUES ($1, 'notes.md', '\\x00', $2)",
            &[&run, &i64::try_from(handed.len()).unwrap()],
        )
        .await
        .unwrap();
    let staged = c.core.home.join("artifacts").join(run.to_string());
    fs::create_dir_all(&staged).unwrap();
    fs::write(staged.join("00"), &handed).unwrap();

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
