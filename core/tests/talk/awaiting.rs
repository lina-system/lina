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

/// The agent's answers in order, and a judge that says a reply owes more each time it is asked.
fn promising(replies: Vec<Reply>) -> Magpie {
    let mut replies = replies.into_iter();
    Magpie::answering(move |request| {
        if let Some((point, _)) = judged(request) {
            let answer = if point == "more_owed" { "owes" } else { "ok" };
            return says(&json!({"answer": answer, "reason": "scripted"}).to_string());
        }
        if request.body["model"] != "test-model" || !sys(request).contains("How LINA works") {
            return says("{}");
        }
        replies.next().expect("no turn beyond the scripted ones")
    })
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
async fn no_reply_is_asked_for_more_while_world_is_off() {
    let db = alpha_db("talk_awaiting_rest_off");
    db_batch(&db, FEELING_LIVE).await;
    db_batch(&db, "SELECT world.set_enabled(false, now())").await;
    let m = promising(rs! { says("Give me a moment."), says("Give me a moment.") });
    let core = Core::start(&db, &m);
    done(&say(&core, "My grandmother died this morning.").await);
    done(&say(&core, "Thank you.").await);
    assert_eq!(turns(&db).await, ["complete", "complete"]);
    assert!(asked_for_more(&m).is_empty());
}
