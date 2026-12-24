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

pub(crate) const FEELING_LIVE: &str = r#"SELECT world.set_enabled(true, now());
    INSERT INTO public.settings (rev, by, base, settings, changes) VALUES (1, '{"kind": "test"}', 0,
        '{"model_uses": {"judge": {"model": "test-judge", "reasoning_effort": "low"}}}', '[]');"#;

/// The decision point a judge request asks about, with its facts.
pub(crate) fn judged(request: &Request) -> Option<(String, Value)> {
    let asked: Value =
        serde_json::from_str(&text_of(request.body["messages"].as_array()?.last()?)).ok()?;
    Some((asked["point"].as_str()?.to_owned(), asked["facts"].clone()))
}

fn ruling(answer: &str) -> Reply {
    says(&json!({"answer": answer, "reason": "scripted"}).to_string())
}

/// Whether a turn of the agent sent `request`, not a judge or a refiner.
fn of_a_turn(request: &Request) -> bool {
    judged(request).is_none()
        && request.body["model"] == "test-model"
        && sys(request).contains("How LINA works")
}

/// The agent's answers in order, and what the judge answers at each point it is asked about.
fn judged_by(replies: Vec<Reply>, mut judge: impl FnMut(&str) -> Reply + Send + 'static) -> Magpie {
    let mut replies = replies.into_iter();
    Magpie::answering(move |request| match judged(request) {
        Some((point, _)) => judge(&point),
        None if of_a_turn(request) => replies.next().expect("no turn beyond the scripted ones"),
        None => says("{}"),
    })
}

/// The agent's answers in order, and a judge that says a reply owes more each time it is asked.
fn promising(replies: Vec<Reply>) -> Magpie {
    judged_by(replies, |point| {
        ruling(if point == "more_owed" { "owes" } else { "ok" })
    })
}

/// What the model was last told in each request of the agent's turns.
fn told_in_turns(m: &Magpie) -> Vec<String> {
    m.requests()
        .iter()
        .filter(|r| of_a_turn(r))
        .map(|r| text_of(arr(&r.body["messages"]).last().unwrap()))
        .collect()
}

/// What the agent said to the person, in order.
async fn spoken(db: &Database) -> Vec<String> {
    let said = "SELECT content FROM talk.messages WHERE role = 'assistant' AND content <> '' ORDER BY message_id";
    db_col(db, said).await
}

fn asked_for_more(m: &Magpie) -> Vec<Value> {
    m.requests()
        .iter()
        .filter_map(judged)
        .filter(|(point, _)| point == "more_owed")
        .map(|(_, facts)| facts)
        .collect()
}

#[tokio::test]
async fn a_reply_that_promises_more_is_followed_by_the_rest_once() {
    const REST: &str = "I am so sorry. She taught you to swim, and you told me how she laughed.";
    let db = alpha_db("talk_awaiting_rest");
    db_batch(&db, FEELING_LIVE).await;
    let m = promising(rs! {
        says("Give me a moment."),
        says(REST),
        says("One more thing, in a moment."),
        says("Call your brother tonight."),
    });
    let core = Core::start(&db, &m);
    done(&say(&core, "My grandmother died this morning.").await);
    until("the rest of the reply", || async {
        (turns(&db).await == ["complete", "complete"]).then_some(())
    })
    .await;
    assert_eq!(spoken(&db).await, ["Give me a moment.", REST]);
    let rest = m
        .requests()
        .iter()
        .filter(|r| judged(r).is_none())
        .map(|r| text_of(arr(&r.body["messages"]).last().unwrap()))
        .find(|told| told.contains("No new message"))
        .expect("the extra turn says why it runs");
    has! { &rest; "you would say more" };
    // The judge would say the extra turn owes more too, but it is not asked: the next message finds one extra turn, not two.
    done(&say(&core, "Thank you.").await);
    until("the second pair of turns", || async {
        (turns(&db).await == ["complete"; 4]).then_some(())
    })
    .await;
    assert_eq!(
        asked_for_more(&m),
        [
            json!({"message": "My grandmother died this morning.", "reply": "Give me a moment."}),
            json!({"message": "Thank you.", "reply": "One more thing, in a moment."}),
        ]
    );
}

/// The turn after an unanswered message may stay silent; the one that owes the rest may not.
#[tokio::test]
async fn an_empty_answer_is_not_taken_for_the_rest() {
    let db = alpha_db("talk_awaiting_rest_empty");
    db_batch(&db, FEELING_LIVE).await;
    let m = promising(rs! {
        says("Give me a moment."),
        Reply::Stream(vec![], Some(usage(500, 3))),
        says("I am so sorry."),
    });
    let core = Core::start(&db, &m);
    done(&say(&core, "My grandmother died this morning.").await);
    until("the rest of the reply", || async {
        (turns(&db).await == ["complete", "complete"]).then_some(())
    })
    .await;
    assert_eq!(spoken(&db).await, ["Give me a moment.", "I am so sorry."]);
}

#[tokio::test]
async fn no_reply_is_checked_or_asked_for_more_without_world_or_without_a_judge() {
    for (name, setup) in [
        (
            "talk_awaiting_rest_off",
            format!("{FEELING_LIVE} SELECT world.set_enabled(false, now());"),
        ),
        (
            "talk_awaiting_rest_no_judge",
            "SELECT world.set_enabled(true, now());".to_owned(),
        ),
    ] {
        let db = alpha_db(name);
        db_batch(&db, &setup).await;
        let m = promising(rs! { says("Give me a moment."), says("Give me a moment.") });
        let core = Core::start(&db, &m);
        done(&say(&core, "My grandmother died this morning.").await);
        done(&say(&core, "Thank you.").await);
        assert_eq!(turns(&db).await, ["complete", "complete"], "{name}");
        assert_eq!(
            spoken(&db).await,
            ["Give me a moment.", "Give me a moment."],
            "{name}"
        );
        let judged = m.requests().iter().filter_map(judged).count();
        assert_eq!(judged, 0, "{name}: a judge was asked");
    }
}

/// The turn for an unanswered message may promise more, as an ordinary one may. The turn for that rest may not.
#[tokio::test]
async fn a_promise_in_the_turn_for_an_unanswered_message_is_followed_once() {
    let db = alpha_db("talk_awaiting_rest_of_extra");
    db_batch(&db, NO_TEXT).await;
    db_batch(&db, FEELING_LIVE).await;
    let m = promising(rs! {
        look(),
        says("Nothing to add."),
        says("Give me a moment."),
        says("It was in the drawer. One more thing, in a moment."),
        says("In a moment."),
        says("It is yours."),
    });
    let core = Core::start(&db, &m);
    done(&say(&core, "Where is the key?").await);
    until("the rest of the reply", || async {
        (turns(&db).await == ["complete"; 3]).then_some(())
    })
    .await;
    done(&say(&core, "Whose is it?").await);
    until("the second pair of turns", || async {
        (turns(&db).await == ["complete"; 5]).then_some(())
    })
    .await;
    assert_eq!(
        asked_for_more(&m),
        [
            json!({"message": "Where is the key?", "reply": "Give me a moment."}),
            json!({"message": "Whose is it?", "reply": "In a moment."}),
        ]
    );
}

fn part(id: &str, args: Value) -> Reply {
    Reply::Asked(vec![call(id, "request_parts", args)], usage(500, 3))
}

/// What the first turn answers so that the extra turn carries an open part, or the message itself.
fn leaves_a_part() -> Vec<Reply> {
    rs! {
        part("c_add", json!({"action": "add", "key": "b", "label": "Check B", "scope": "beta part"})),
        says("Here is A."),
    }
}
fn leaves_the_message() -> Vec<Reply> {
    rs! { look(), says("Nothing to add.") }
}
const PART: &str = "req:b@r1";
const MESSAGE: &str = "> Do A and B.";

/// A check that gives no valid answer in time withholds the reply. The person heard nothing, so what the turn carried
/// comes again with the next message, and only then.
#[tokio::test]
async fn what_a_withheld_turn_carried_comes_with_the_next_message() {
    let late: fn() -> Reply = || Reply::Hold(vec![]);
    for (name, first, owed) in [
        ("part", leaves_a_part(), PART),
        ("message", leaves_the_message(), MESSAGE),
    ] {
        let db = alpha_db(&format!("talk_awaiting_withheld_{name}"));
        db_batch(&db, NO_TEXT).await;
        db_batch(&db, FEELING_LIVE).await;
        let mut replies = rs! { Reply::Hold(vec!["Half of it".into()]) };
        replies.extend(first);
        replies.extend(rs! { says("Here is B."), says("Still here."), says("All of it.") });
        // The first of these turns used a tool, so its reply is work and is not checked.
        let mut checks = rs! { late(), late(), ruling("ok") }.into_iter();
        let m = judged_by(replies, move |point| match point {
            "bond_reply" => checks.next().expect("no check beyond the scripted ones"),
            _ => ruling("settled"),
        });
        let core = Core::start(&db, &m);

        // The person's own stop still counts as heard, whatever is withheld later.
        let stopped = send(&core, "alpha", "Leave this one.").await;
        until("the turn to ask the model", || async {
            (told_in_turns(&m).len() == 1).then_some(())
        })
        .await;
        assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
        whole(stopped).await;

        done(&say(&core, "Do A and B.").await);
        let mut states = vec!["interrupted", "complete", "interrupted"];
        until("the extra turn to be withheld", || async {
            (stored(&db).await.0 == states).then_some(())
        })
        .await;
        // This stream ends only when no turn follows or the next one is queued, so a loop would show here.
        say(&core, "And now?").await;
        states.push("interrupted");
        assert_eq!(stored(&db).await.0, states, "{name}");
        done(&say(&core, "Well?").await);
        states.push("complete");
        assert_eq!(stored(&db).await.0, states, "{name}");

        let told = told_in_turns(&m);
        let [.., withheld, answered] = told.as_slice() else {
            panic!("{name}: {told:?}");
        };
        for again in [withheld, answered] {
            assert!(
                again.contains(owed),
                "{name}: {owed} is not owed in {again}"
            );
            lacks! { again; "Leave this one." };
        }
        has! { answered; "> And now?" };
        assert_eq!(spoken(&db).await.last().unwrap(), "All of it.");
    }
}

/// A withheld turn took over the message a model limit left unanswered. The reset wakes nothing after that, so history shows
/// no wait, and the message is still owed once.
#[tokio::test]
async fn a_withheld_turn_ends_the_limit_wait_and_still_owes_the_message() {
    let db = alpha_db("talk_awaiting_withheld_limit");
    db_batch(&db, FEELING_LIVE).await;
    let mut checks = rs! { says("Hard to say."), ruling("ok") }.into_iter();
    let m = judged_by(
        rs! { Reply::Limited(3600), says("The express."), says("All of it.") },
        move |point| match point {
            "bond_reply" => checks.next().expect("no check beyond the scripted ones"),
            _ => ruling("settled"),
        },
    );
    let core = Core::start(&db, &m);
    let limited = say(&core, "Which train?").await;
    assert_eq!(
        hist(&core).await["awaiting_reset"],
        vs(&limited[0].data, "message_id")
    );
    say(&core, "And now?").await;
    assert_eq!(stored(&db).await.0, ["failed", "interrupted"]);

    assert!(hist(&core).await.get("awaiting_reset").is_none());
    // History looks at the newest message alone, so the mark on the older one is read from the store.
    let ended = "SELECT native ? 'reset_passed' AND NOT native ?| array['await_reset','carried'] FROM talk.messages
        WHERE speaker = 'owner' ORDER BY message_id LIMIT 1";
    assert!(db_row(&db, ended).await.get::<_, bool>(0));
    let first = db_row(&db, "SELECT resets_at FROM talk.turns ORDER BY seq LIMIT 1").await;
    let reset: std::time::SystemTime = first.get(0);
    let woken = lina_core::scheduler::tick::tick(&store(&db).await, reset.into()).await;
    assert!(woken.turns.is_empty());

    done(&say(&core, "Well?").await);
    let told = told_in_turns(&m);
    let last = told.last().unwrap();
    assert_eq!(last.matches("> Which train?").count(), 1, "{last}");
    has! { last; "> And now?" };
}

/// The turn that completes a part has used a tool, so its reply is work: it is delivered without the check, and the part
/// is not owed again (lina#1955).
#[tokio::test]
async fn a_part_that_a_turn_completes_is_answered_unchecked_and_does_not_come_again() {
    let db = alpha_db("talk_awaiting_completed_later");
    db_batch(&db, NO_TEXT).await;
    db_batch(&db, FEELING_LIVE).await;
    let mut replies = leaves_a_part();
    replies.extend(rs! {
        says("B takes longer."),
        part("c_done", json!({"action": "complete", "key": "b", "expected_revision": 1})),
        says("Here is B."),
        says("All of it."),
    });
    // For "B takes longer." and "All of it.": the other two turns used a tool.
    let mut checks = rs! { ruling("ok"), ruling("ok") }.into_iter();
    let m = judged_by(replies, move |point| match point {
        "bond_reply" => checks.next().expect("no check beyond the scripted ones"),
        _ => ruling("settled"),
    });
    let core = Core::start(&db, &m);
    done(&say(&core, "Do A and B.").await);
    until("the extra turn to end", || async {
        (turns(&db).await == ["complete"; 2]).then_some(())
    })
    .await;
    let answered = say(&core, "And B?").await;
    done(&answered);
    assert_eq!(reply_text(&answered), "Here is B.");
    done(&say(&core, "Well?").await);
    assert_eq!(stored(&db).await.0, ["complete"; 4]);
    let told = told_in_turns(&m);
    let last = told.last().unwrap();
    assert!(!last.contains("req:b@"), "the part is owed again in {last}");
    // Each reply reached the person once, and the part stays answered.
    let said = ["Here is A.", "B takes longer.", "Here is B.", "All of it."];
    assert_eq!(spoken(&db).await, said);
    let part = "SELECT state FROM talk.request_parts WHERE key = 'b'";
    assert_eq!(db_one::<String>(&db, part).await, "complete");
}

#[tokio::test]
async fn what_a_turn_the_person_stopped_carried_does_not_come_again() {
    for (name, first, carried) in [
        ("part", leaves_a_part(), PART),
        ("message", leaves_the_message(), MESSAGE),
    ] {
        let db = alpha_db(&format!("talk_awaiting_stopped_{name}"));
        db_batch(&db, NO_TEXT).await;
        db_batch(&db, FEELING_LIVE).await;
        let asked = first.len() + 1;
        let mut replies = first;
        replies.extend(rs! { Reply::Hold(vec!["Half of B".into()]), says("Fine.") });
        let m = judged_by(replies, |point| {
            ruling(if point == "more_owed" {
                "settled"
            } else {
                "ok"
            })
        });
        let core = Core::start(&db, &m);
        done(&say(&core, "Do A and B.").await);
        until("the extra turn to ask the model", || async {
            (told_in_turns(&m).len() == asked).then_some(())
        })
        .await;
        has! { &told_in_turns(&m)[asked - 1]; carried };
        assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
        until("the extra turn to stop", || async {
            (stored(&db).await.0 == ["complete", "interrupted"]).then_some(())
        })
        .await;
        done(&say(&core, "Something else.").await);
        lacks! { told_in_turns(&m).last().unwrap(); carried };
        assert_eq!(
            stored(&db).await.0,
            ["complete", "interrupted", "complete"],
            "{name}"
        );
    }
}
