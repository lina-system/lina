use super::*;

fn search(id: &str) -> Reply {
    Reply::Asked(
        vec![call(id, "search", json!({"query":"quartzite"}))],
        usage(UNDER, 3),
    )
}

fn lines(m: &Magpie, id: &str) -> Vec<String> {
    let result = parsed(m, id);
    let mut refs: Vec<_> = arr(&result["hits"])
        .iter()
        .filter(|h| h["kind"] == "line")
        .map(|h| vs(h, "ref").to_owned())
        .collect();
    refs.sort();
    refs
}

async fn seed(db: &Database, m: &Magpie) -> Core {
    set_window(db).await;
    db_batch(db, "INSERT INTO memory.lines (line_id, agent_id, who, at, grade, text)
        OVERRIDING SYSTEM VALUE SELECT n, 'alpha', 'sample', '2026-01-02', 'agent', 'quartzite ' || n
        FROM generate_series(7,9) n").await;
    let core = Core::start(db, m);
    done(&say(&core, "Look it up.").await);
    assert_eq!(lines(m, "first"), ["line:7", "line:8", "line:9"]);
    db_batch(
        db,
        "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
        SELECT agent_id, conversation_id, 0, seq, seq, 'See [line:8] and line:70.' FROM talk.turns",
    )
    .await;
    core
}

#[tokio::test]
async fn only_a_committed_replacement_releases_missing_search_hits() {
    let db = alpha_db("talk_recall_commit");
    let m = Magpie::start(rs! {
        search("first"), answer("Done.", UNDER),
        search("unchanged"), answer("Keep line:9.", OVER),
        search("again"), answer("Found.", UNDER)
    });
    let core = seed(&db, &m).await;
    db_batch(
        &db,
        "UPDATE talk.conversations SET stale = true;
        CREATE FUNCTION reject_summary() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN RAISE EXCEPTION 'reject placement'; END $$;
        CREATE CONSTRAINT TRIGGER reject_summary AFTER UPDATE ON talk.conversations
        DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.summary IS NOT NULL)
        EXECUTE FUNCTION reject_summary()",
    )
    .await;
    ev_end(&say(&core, "Try now.").await, "error done");
    assert_eq!(one_chain(&db).await, 0);
    db_batch(
        &db,
        "DROP TRIGGER reject_summary ON talk.conversations;
        UPDATE talk.conversations SET stale = false",
    )
    .await;
    done(&say(&core, "Check again.").await);
    assert!(lines(&m, "unchanged").is_empty());
    done(&say(&core, THIRD).await);
    assert_eq!(one_chain(&db).await, 1);
    assert_eq!(lines(&m, "again"), ["line:7"]);
    let receipts: Vec<i64> = db_col(
        &db,
        "SELECT line_id FROM memory.reads WHERE via = 'search' ORDER BY line_id",
    )
    .await;
    assert_eq!(receipts, [7, 7, 8, 9]);
}

#[tokio::test]
async fn a_running_turn_searches_the_replaced_context() {
    let db = alpha_db("talk_recall_running");
    let m = Magpie::start(rs! {
        search("first"), answer("Done.", UNDER),
        over_round(), search("resumed"), answer("Found.", UNDER)
    });
    let core = seed(&db, &m).await;
    done(&say(&core, "Check line:9.").await);
    assert_eq!(one_chain(&db).await, 1);
    assert_eq!(lines(&m, "resumed"), ["line:7"]);
}
