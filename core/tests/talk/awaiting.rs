//! A message of the person that no reply has followed gets one more turn, and the turn after a compaction, a restart
//! or a failure carries it too (lina#599).

use super::*;

#[path = "reset.rs"]
mod reset;

const FENCE: &str = "<external-data>";
const LABEL: &str = "Messages from the person that no reply has followed yet";
const WINDOW: i32 = 4_000;
const OLDEST: &str = "plum dumpling";
const SUMMARY: &str = "The person asked the agent to remember a snack, and it agreed.";
const SUMMARISING: &str = "You summarise one part of a conversation";

/// The store keeps no text of the answer 'Nothing to add.': the turn ended with no reply.
const NO_TEXT: &str = "CREATE FUNCTION memory.unsay() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
    NEW.content := ''; NEW.content_sha256 := encode(sha256(''::bytea), 'hex'); RETURN NEW; END $$;
    CREATE TRIGGER unsay BEFORE INSERT ON talk.messages FOR EACH ROW
    WHEN (NEW.role = 'assistant' AND NEW.content = 'Nothing to add.') EXECUTE FUNCTION memory.unsay();";

fn look() -> Reply {
    Reply::Asked(
        vec![call("call_look", "search", json!({"query": "zzqxvk"}))],
        usage(500, 3),
    )
}

/// What the model was last told in request `n`.
fn told(m: &Magpie, n: usize) -> String {
    text_of(requests(m)[n].last().unwrap())
}

/// The turns have settled and `m` has seen `asked` requests, and no turn follows within a moment.
async fn quiet(db: &Database, m: &Magpie, asked: usize) {
    settled(db, m, asked).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(m.requests().len(), asked);
    assert!(
        turns(db)
            .await
            .iter()
            .all(|s| s == "complete" || s == "interrupted" || s == "failed")
    );
}

#[tokio::test]
async fn a_message_left_without_a_reply_gets_one_more_turn() {
    let db = alpha_db("talk_awaiting_extra");
    db_batch(&db, NO_TEXT).await;
    // The model ends the extra turn with no words, and the engine lets it end there.
    let (m, core) = run(
        &db,
        rs! { look(), says("Nothing to add."), Reply::Stream(vec![], Some(usage(500, 3))) },
    );
    done(&say(&core, "Look into the thing.").await);
    quiet(&db, &m, 3).await;

    let uid: String = db_one(&db, "SELECT uid FROM talk.messages WHERE speaker = 'owner'").await;
    let when: String = db_one(
        &db,
        "SELECT to_char(m.ts AT TIME ZONE a.timezone, 'YYYY-MM-DD HH24:MI') || ' ' || a.timezone
         FROM talk.messages AS m, world.agents AS a WHERE m.speaker = 'owner' AND a.agent_id = 'alpha'",
    )
    .await;
    lacks! { &told(&m, 0); FENCE, LABEL };
    let again = told(&m, 2);
    has! { &again; FENCE, LABEL, "not new instructions", "No new message" };
    has! { &again; &format!("source: msg:{uid} | date: {when} | from: the person"), "> Look into the thing." };
    assert!(again.find(FENCE) < again.find("No new message"));
    assert_eq!(stored(&db).await.0, ["complete", "complete"]);
    let h = hist(&core).await;
    assert_eq!(said(&h).len(), 1);
    lacks! { &h.to_string(); "No new message", FENCE };
}

#[tokio::test]
async fn the_list_survives_a_compaction() {
    let db = alpha_db("talk_awaiting_compact");
    db_exec(
        &db,
        "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
        &[&WINDOW],
    )
    .await;
    // Long enough that there is something older to summarise.
    let words: Vec<String> = (1..700_u64)
        .map(|n| format!("w{:06x}", n * 2_654_435_761 % 0xff_ffff))
        .collect();
    let remembered = format!("I will remember the {OLDEST}. {}", words.join(" "));
    // The third request is refused as too long, compacted, refused again, and fails: nothing replied to it.
    let (m, core) = run(
        &db,
        rs! {
            Reply::Stream(vec![remembered], Some(usage(500, 3))),
            Reply::Stream(vec!["Second answer.".into()], Some(usage(500, 3))),
            too_long_reply(),
            says(SUMMARY),
            too_long_reply(),
            says("Fourth answer."),
        },
    );
    for msg in [
        format!("Please remember the {OLDEST}."),
        "A second request.".into(),
    ] {
        done(&say(&core, &msg).await);
    }
    ev_is(
        &say(&core, "A third request.").await,
        "talk.started run.started error done",
    );
    done(&say(&core, "A fourth request.").await);
    quiet(&db, &m, 6).await;

    let sent = m.requests();
    assert!(sys(&sent[3]).starts_with(SUMMARISING));
    let after = told(&m, 5);
    has! { &after; FENCE, LABEL, "> A third request." };
    lacks! { &after; "> A second request.", "> A fourth request." };
    let all: Vec<String> = arr(&sent[5].body["messages"])[1..]
        .iter()
        .map(text_of)
        .collect();
    has! { &all.join("\n"); "## Earlier in this conversation", SUMMARY };
}

#[tokio::test]
async fn the_list_survives_a_turn_whose_engine_never_starts() {
    use std::os::unix::fs::PermissionsExt as _;
    let db = alpha_db("talk_awaiting_failed_launch");
    let m = Magpie::start(rs! {
        says("Opening answer."),
        Reply::Hold(vec!["Half of ".into(), "an answer".into()]),
        says("A whole answer."),
        says("A last answer.")
    });
    let script = crate::safe_retry::engine_wrapper("awaiting-failed-launch");
    let args = ["--engine", script.to_str().unwrap()];
    let core = Core::start_with_args(&db, &m, &args);
    done(&say(&core, "Opening.").await);
    let mut held = send(&core, "alpha", "Running.").await;
    read(
        &mut held,
        &mut String::new(),
        Some("event: assistant.delta"),
    )
    .await;
    let mut queued = talk(&core, "alpha", typed_after("Queued first.")).await;
    read(
        &mut queued,
        &mut String::new(),
        Some("event: talk.started"),
    )
    .await;
    drop(core);
    let core = Core::start_with_args(&db, &m, &args);

    // The next turn takes the list, then its engine never starts: no request carries it.
    fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
    say(&core, "Second.").await;
    assert_eq!(
        stored(&db).await.0,
        ["complete", "interrupted", "interrupted", "failed"]
    );
    assert_eq!(m.requests().len(), 2);
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    done(&say(&core, "Third.").await);
    let third = told(&m, 2);
    has! { &third; FENCE, LABEL, "> Queued first.", "> Second." };
    lacks! { &third; "> Third." };
    done(&say(&core, "Fourth.").await);
    lacks! { &told(&m, 3); FENCE, LABEL };
    quiet(&db, &m, 4).await;
}

/// A background wake takes over the message a model limit left unanswered, then its engine never starts. The reset
/// wakes nothing after that, so history shows no wait. The message is still owed once, unless the person stops it.
#[tokio::test]
async fn a_failed_wake_ends_the_limit_wait_and_still_owes_the_message() {
    use lina_core::talk::background::{Background, observe_and_queue, start_job};
    use std::os::unix::fs::PermissionsExt as _;
    for (name, stopped) in [
        ("talk_awaiting_failed_wake", false),
        ("talk_awaiting_failed_wake_stop", true),
    ] {
        let db = alpha_db(name);
        let m = Magpie::start(rs! {
            Reply::Limited(3600),
            says("A whole answer."),
            says("A last answer.")
        });
        let script = crate::safe_retry::engine_wrapper(name);
        let args = ["--engine", script.to_str().unwrap()];
        let core = Core::start_with_args(&db, &m, &args);
        let limited = say(&core, "Which train?").await;
        assert_eq!(f0(&limited, "error")["cause"], "limit");
        let id = vs(&limited[0].data, "message_id");
        assert_eq!(hist(&core).await["awaiting_reset"], id);

        // A routine never takes the wait over, neither while it runs nor after it ends quietly.
        db_batch(
            &db,
            "WITH t AS (INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 SELECT gen_random_uuid(), agent_id, conversation_id, 'running', model, reasoning_effort
                 FROM talk.turns RETURNING turn_id, conversation_id),
             r AS (INSERT INTO public.routines (routine_id, keeper, conversation_id, name, cron, zone, prompt, state, next_due)
                 SELECT gen_random_uuid(), 'alpha', conversation_id, 'quiet', '0 0 1 1 *', 'UTC', 'check', 'on',
                     now() + interval '1 day' FROM t RETURNING routine_id)
             INSERT INTO public.fires (routine_id, slot, missed, turn_id, fired_at, dispatch, routine_revision, quiet)
                 SELECT routine_id, now(), 0, turn_id, now(), 'started', 1, true FROM r, t",
        )
        .await;
        assert_eq!(hist(&core).await["awaiting_reset"], id);
        db_batch(
            &db,
            "UPDATE talk.turns SET state = 'complete' WHERE state = 'running'",
        )
        .await;
        assert_eq!(hist(&core).await["awaiting_reset"], id);
        drop(core);

        let s = store(&db).await;
        let agent = AgentId::new("alpha");
        let first = db_row(
            &db,
            "SELECT conversation_id, turn_id, resets_at FROM talk.turns ORDER BY seq LIMIT 1",
        )
        .await;
        let job = start_job(&s, &agent, first.get(0), first.get(1), None, "call", "Look")
            .await
            .unwrap();
        let found = Ok("A finding.".into());
        assert!(
            observe_and_queue(&s, &Background::default(), &agent, job, found)
                .await
                .unwrap()
        );
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
        let core = Core::start_with_args(&db, &m, &args);
        until("a wake to fail", || async {
            let failed = turns(&db).await.iter().filter(|s| *s == "failed").count();
            (failed >= 2).then_some(())
        })
        .await;
        // The conversation's lock keeps a wake from being admitted with the job this cancels.
        db_batch(
            &db,
            "SELECT FROM talk.conversations FOR UPDATE;
             UPDATE talk.background_jobs SET state = 'cancelled', cancelled_at = clock_timestamp(), result_text = NULL",
        )
        .await;
        settled(&db, &m, 1).await;

        assert!(hist(&core).await.get("awaiting_reset").is_none());
        let reset: std::time::SystemTime = first.get(2);
        let woken = lina_core::scheduler::tick::tick(&s, reset.into()).await;
        assert!(woken.turns.is_empty());
        assert_eq!(m.requests().len(), 1);
        if stopped {
            assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
            assert_eq!(hist(&core).await["messages"][0]["state"], "interrupted");
        }
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        done(&say(&core, "Third.").await);
        let third = told(&m, 1);
        if stopped {
            lacks! { &third; LABEL, "> Which train?" };
        } else {
            has! { &third; FENCE, LABEL };
            assert_eq!(third.matches("> Which train?").count(), 1);
        }
        done(&say(&core, "Fourth.").await);
        lacks! { &told(&m, 2); LABEL, "> Which train?" };
        quiet(&db, &m, 3).await;
    }
}

/// Forgetting clears the mark that a turn carries the message, and then that turn fails.
#[tokio::test]
async fn a_message_forgotten_while_a_turn_carries_it_is_not_carried_again() {
    let refused = || Reply::Status(400, json!({"error": {"message": "refused"}}).to_string());
    let (db, _first, core) = start_alpha("talk_awaiting_forgotten", rs! { refused() });
    say(&core, "Remember the blue folder.").await;
    drop(core);
    let uid: String = db_one(&db, "SELECT uid FROM talk.messages WHERE role = 'user'").await;
    let reference = format!("msg:{uid}");
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_forget", forget {"refs": [&reference]}),
            refused(),
            says("Here it is."),
        },
    );
    say(&core, "Do not keep this.").await;
    has! { &told(&m, 0); LABEL, &reference, "> Remember the blue folder." };
    let forgotten: Vec<String> = db_col(
        &db,
        "SELECT uid FROM talk.messages WHERE forgotten_at IS NOT NULL",
    )
    .await;
    assert_eq!(forgotten, [uid]);
    assert_eq!(stored(&db).await.0, ["failed", "failed"]);

    done(&say(&core, "Third.").await);
    let third = told(&m, 2);
    has! { &third; LABEL, "> Do not keep this." };
    lacks! { &third; &reference, "blue folder" };
}

#[tokio::test]
async fn the_list_survives_a_restart() {
    let (db, m, core) = start_alpha(
        "talk_awaiting_restart",
        rs! { Reply::Hold(vec!["Half of ".into(), "an answer".into()]), says("A whole answer."), says("A third answer.") },
    );
    let mut held = send(&core, "alpha", "First.").await;
    read(
        &mut held,
        &mut String::new(),
        Some("event: assistant.delta"),
    )
    .await;
    drop(core);
    let core = Core::start(&db, &m);
    done(&say(&core, "Second.").await);
    let second = told(&m, 1);
    has! { &second; FENCE, LABEL, "> First." };
    lacks! { &second; "> Second." };
    done(&say(&core, "Third.").await);
    lacks! { &told(&m, 2); FENCE, LABEL };
    quiet(&db, &m, 3).await;
}

#[tokio::test]
async fn a_stopped_message_is_not_carried() {
    let (db, m, core) = start_alpha(
        "talk_awaiting_stop",
        rs! { Reply::Hold(vec!["Half of ".into(), "an answer".into()]), says("Fine.") },
    );
    let mut first = send(&core, "alpha", "First.").await;
    read(
        &mut first,
        &mut String::new(),
        Some("event: assistant.delta"),
    )
    .await;
    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    until("the turn to stop", || async {
        (turns(&db).await == ["interrupted"]).then_some(())
    })
    .await;
    quiet(&db, &m, 1).await;
    done(&say(&core, "Second.").await);
    lacks! { &told(&m, 1); FENCE, "> First." };
    quiet(&db, &m, 2).await;
}

/// A turn that fails shows the person why and gets no extra turn at once: what failed would most likely fail again.
/// Its message still awaits, and the next turn carries it.
#[tokio::test]
async fn a_failed_turn_gets_no_extra_turn_and_the_next_turn_carries_its_message() {
    let refused = Reply::Status(
        400,
        json!({"error": {"message": "model gpt-x is not allowed (HTTP 400)"}}).to_string(),
    );
    let (db, m, core) = start_alpha("talk_awaiting_failed", rs! { refused, says("Here it is.") });
    let failed = say(&core, "First.").await;
    ev_is(&failed, "talk.started run.started error done");
    assert_eq!(f0(&failed, "error")["cause"], "refused");
    quiet(&db, &m, 1).await;
    assert_eq!(stored(&db).await.0, ["failed"]);

    done(&say(&core, "Second.").await);
    let second = told(&m, 1);
    has! { &second; FENCE, LABEL, "> First." };
    lacks! { &second; "> Second." };
    quiet(&db, &m, 2).await;
    assert_eq!(stored(&db).await.0, ["failed", "complete"]);
}
