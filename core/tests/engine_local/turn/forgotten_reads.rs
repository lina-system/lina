//! What a tool read is stored after the tool's message, in a transaction of its own. A forget of that message between
//! the two, or during the second, leaves nothing of the read.

use super::*;

const NOTES: &str = "/srv/work/notes.md";
const PAGE: &str = "https://shop.example.com/hours";
/// The advisory lock the insert of the page's source waits for.
const HOLD: i64 = 7301;

/// `kept` reads the notes. `gone` reads a page, a file, a file too large to keep whole, the notes again, and a page that
/// fails, once the file `go` exists.
fn reads(go: &Path) -> Value {
    let read = |call: &str, kind: &str, source: &str, body: Value| {
        let mut frame =
            json!({"type": "read", "tool": "read", "call": call, "kind": kind, "source": source});
        frame
            .as_object_mut()
            .unwrap()
            .extend(body.as_object().unwrap().clone());
        frame
    };
    let calls = ["kept", "gone"]
        .map(|id| json!({"type": "toolCall", "id": id, "name": "read", "arguments": {}}));
    json!([
        line_frame(json!({"type": "message", "id": "t1", "message": {"role": "assistant", "timestamp": 1, "content": calls}})),
        read("kept", "file", NOTES, json!({"text": "Bring a bag."})),
        {"type": "line", "line": result_line("r1", "kept", "read", false)},
        {"type": "wait", "file": go},
        read("gone", "web_page", PAGE, json!({"text": "Open daily until 18:00."})),
        read("gone", "file", "/srv/work/shop.md", json!({"text": "The shop is on Mill Lane."})),
        read("gone", "file", "/srv/work/shop.bin", json!({"sha256": "ab".repeat(32), "bytes": 9_000_000})),
        read("gone", "file", NOTES, json!({"text": "Bring a bag."})),
        {"type": "read_failed", "tool": "read", "call": "gone", "source": "https://shop.example.com/news", "code": "not_found", "status": 404},
        {"type": "line", "line": result_line("r2", "gone", "read", false)},
        answer_frame("t2", Some(2), "At 18:00."),
    ])
}

fn go(c: &TurnCtx) -> std::path::PathBuf {
    c.stand_in.home.with_file_name("go")
}

/// Forgets the message of the call `gone`, as the person's order in the running turn does.
async fn forget(by: &Client) -> String {
    by.batch_execute("SET lina.agent_id = 'alpha'")
        .await
        .unwrap();
    let sql = "SELECT f.outcome FROM talk.messages gone, talk.messages asked,
            talk.forget_message(gone.uid, asked.message_id, 'owner') f
        WHERE gone.role = 'tool' AND gone.tool_call_id = 'gone'
            AND asked.turn_id = gone.turn_id AND asked.role = 'user'";
    scalar(by, sql, &[]).await
}

/// Waits until another session waits for a lock that `holder` has.
pub(super) async fn blocks(c: &TurnCtx, holder: i32) {
    wait_until("nothing waits for the held lock", async || {
        let sql = "SELECT EXISTS (SELECT FROM pg_stat_activity
            WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid)))";
        c.scalar::<bool>(sql, &[&holder]).await.then_some(())
    })
    .await;
}

pub(super) async fn pid(client: &Client) -> i32 {
    scalar(client, "SELECT pg_backend_pid()", &[]).await
}

/// Only the notes are left, as the first call read them, and the forgotten message points to no source. The turn did
/// read outside text, so it stays marked.
async fn assert_nothing_left(c: &TurnCtx) {
    assert_eq!(c.settled(1).await[0].1, "complete");
    let left: Vec<Value> = c
        .col(
            "SELECT jsonb_build_array(m.tool_call_id, s.origin, s.body)
                FROM memory.sources s JOIN talk.messages m USING (message_id) ORDER BY s.source_id",
            &[],
        )
        .await;
    assert_eq!(left, [json!(["kept", NOTES, "Bring a bag."])]);
    let answered: Vec<Value> = c
        .col(
            "SELECT jsonb_build_array(address, outcome) FROM memory.source_reads ORDER BY read_id",
            &[],
        )
        .await;
    assert_eq!(answered, Vec::<Value>::new());
    let gone: Value = c
        .scalar(
            "SELECT jsonb_build_array(m.forgotten_at IS NOT NULL, m.content, m.native, t.outside_call)
                FROM talk.messages m JOIN talk.turns t USING (turn_id)
                WHERE m.role = 'tool' AND m.tool_call_id = 'gone'",
            &[],
        )
        .await;
    assert_eq!(gone, json!([true, "", {}, "gone"]));
}

#[tokio::test]
async fn a_read_whose_message_is_forgotten_before_it_is_stored_leaves_nothing() {
    let c = TurnCtx::new("forgotten_read_before").await;
    let holder = owner_client(&c.database).await;
    let person = async {
        wait_until("the first read is not kept", async || {
            let sql = "SELECT EXISTS (SELECT FROM memory.sources)";
            c.scalar::<bool>(sql, &[]).await.then_some(())
        })
        .await;
        // The page marks the turn before its message is looked up, so its transaction waits here.
        holder
            .batch_execute("BEGIN; SELECT FROM talk.turns FOR NO KEY UPDATE")
            .await
            .unwrap();
        fs::write(go(&c), "").unwrap();
        blocks(&c, pid(&holder).await).await;
        assert_eq!(forget(&holder).await, "forgotten");
        holder.batch_execute("COMMIT").await.unwrap();
    };
    let turn = awaiting(&reads(&go(&c)));
    tokio::join!(c.post(&turn), person);
    assert_nothing_left(&c).await;
}

#[tokio::test]
async fn a_read_whose_message_is_forgotten_while_it_is_stored_leaves_nothing() {
    let c = TurnCtx::new("forgotten_read_during").await;
    let (holder, person) = (
        owner_client(&c.database).await,
        owner_client(&c.database).await,
    );
    holder
        .batch_execute(&format!(
            "CREATE FUNCTION memory.hold_source() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN PERFORM pg_advisory_xact_lock({HOLD}); RETURN NEW; END $$;
            CREATE TRIGGER hold_source BEFORE INSERT ON memory.sources
                FOR EACH ROW WHEN (NEW.origin = '{PAGE}') EXECUTE FUNCTION memory.hold_source();
            SELECT pg_advisory_lock({HOLD})"
        ))
        .await
        .unwrap();
    fs::write(go(&c), "").unwrap();
    let person = async {
        blocks(&c, pid(&holder).await).await;
        let forgetting = pid(&person).await;
        let mut forget = std::pin::pin!(forget(&person));
        // The forget waits for the source, or has ended before it.
        let ended = tokio::select! {
            outcome = &mut forget => Some(outcome),
            () = wait_until("the forget neither waits nor ends", async || {
                let sql = "SELECT cardinality(pg_blocking_pids($1)) > 0";
                c.scalar::<bool>(sql, &[&forgetting]).await.then_some(())
            }) => None,
        };
        let sql = format!("SELECT pg_advisory_unlock({HOLD})");
        holder.batch_execute(&sql).await.unwrap();
        let outcome = match ended {
            Some(outcome) => outcome,
            None => forget.await,
        };
        assert_eq!(outcome, "forgotten");
    };
    let turn = awaiting(&reads(&go(&c)));
    tokio::join!(c.post(&turn), person);
    assert_nothing_left(&c).await;
}
