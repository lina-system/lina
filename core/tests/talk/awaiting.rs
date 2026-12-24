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
    let invalid: fn() -> Reply = || says("Hard to say.");
    let completes = part(
        "c_done",
        json!({"action": "complete", "key": "b", "expected_revision": 1}),
    );
    for (name, first, completed, unchecked, owed) in [
        ("part", leaves_a_part(), None, late, PART),
        ("message", leaves_the_message(), None, late, MESSAGE),
        ("answered", leaves_a_part(), Some(completes), invalid, PART),
    ] {
        let db = alpha_db(&format!("talk_awaiting_withheld_{name}"));
        db_batch(&db, NO_TEXT).await;
        db_batch(&db, FEELING_LIVE).await;
        let mut replies = rs! { Reply::Hold(vec!["Half of it".into()]) };
        replies.extend(first);
        replies.extend(completed);
        replies.extend(rs! { says("Here is B."), says("Still here."), says("All of it.") });
        let mut checks = rs! { ruling("ok"), unchecked(), unchecked(), ruling("ok") }.into_iter();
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

/// The part was carried before, by a turn that ended well. A withheld turn that completes it still leaves it to the next.
#[tokio::test]
async fn a_part_carried_before_comes_again_when_the_turn_that_completed_it_is_withheld() {
    let db = alpha_db("talk_awaiting_withheld_later");
    db_batch(&db, NO_TEXT).await;
    db_batch(&db, FEELING_LIVE).await;
    let mut replies = leaves_a_part();
    replies.extend(rs! {
        says("B takes longer."),
        part("c_done", json!({"action": "complete", "key": "b", "expected_revision": 1})),
        says("Here is B."),
        says("All of it."),
    });
    let mut checks =
        rs! { ruling("ok"), ruling("ok"), says("Hard to say."), ruling("ok") }.into_iter();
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
    say(&core, "And B?").await;
    let mut states = vec!["complete", "complete", "interrupted"];
    assert_eq!(stored(&db).await.0, states);
    done(&say(&core, "Well?").await);
    states.push("complete");
    assert_eq!(stored(&db).await.0, states);
    let told = told_in_turns(&m);
    let last = told.last().unwrap();
    assert!(
        last.contains(PART),
        "carried before: {PART} is not owed in {last}"
    );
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
