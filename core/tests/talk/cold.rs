//! Old long tool results stay whole while the model's cache is alive and are shortened all at once once it is cold
//! (lina#632). The clock is the record: a test moves the stored requests back instead of waiting.

use super::*;

const LIFE: [&str; 2] = ["--cache-life", "test-model=3600"];
const MIDDLE: &str = "중간에만 있는 줄";

/// A file whose read (its first 300 lines) is over 3,000 characters and well under the result bound, with one line
/// only the middle of that read holds.
fn file(name: &str) -> String {
    (0..600)
        .map(|n| {
            if n == 150 {
                format!("{MIDDLE} {name}\n")
            } else {
                format!("가나다라 {name} {n}\n")
            }
        })
        .collect()
}

async fn conversation(name: &str, args: &[&str], replies: Vec<Reply>) -> (Database, Magpie, Core) {
    conversation_with(name, args, scripted_turns(replies)).await
}

async fn conversation_with(name: &str, args: &[&str], m: Magpie) -> (Database, Magpie, Core) {
    let db = alpha_db(name);
    let wd = workdir(&db, name);
    fs::write(wd.join("long.txt"), file("long")).unwrap();
    fs::write(wd.join("other.txt"), file("other")).unwrap();
    let core = Core::start_with_args(&db, &m, args);
    (db, m, core)
}

/// The `total_tokens` of a subagent's request in [`with_subagents`], which no request of the lead has.
const SUBAGENT_TOKENS: &str = "8";

/// A gateway whose lead answers `plan` in order and whose subagents answer at once.
fn with_subagents(plan: Vec<Reply>) -> Magpie {
    let mut plan = plan.into_iter();
    Magpie::answering_with_background(source_facts, move |req| {
        if subagent(req) {
            Reply::Stream(vec!["Looked.".into()], Some(usage(7, 1)))
        } else {
            plan.next().expect("a planned reply for the lead")
        }
    })
}

/// The lead starts one subagent through `task`.
fn look() -> Reply {
    call1(
        "call_task",
        "task",
        json!({"context": "Check the build.", "tasks": [{"task": "Look.", "solutionSpace": "one look", "name": "Looker"}]}),
    )
}

/// The read as the lead first got it, and as the lead's last request carried it.
fn lead_reads(m: &Magpie) -> (String, String) {
    let lead: Vec<Request> = m.requests().into_iter().filter(|r| !subagent(r)).collect();
    let read = |r: &Request| {
        results(&r.body)
            .into_iter()
            .find(|(c, _)| c == "call_read")
            .map(|(_, t)| t)
    };
    let whole = lead.iter().find_map(read).expect("the lead got the read");
    let now = read(lead.last().unwrap()).expect("the last request carries the read");
    (whole, now)
}

fn carried(msgs: &[Value]) -> Vec<String> {
    results(&json!({"messages": msgs}))
        .into_iter()
        .map(|(_, c)| c)
        .collect()
}

async fn uid_of(db: &Database, call: &str) -> String {
    q1(
        db,
        "SELECT uid FROM talk.messages WHERE role = 'tool' AND tool_call_id = $1",
        &[&call],
    )
    .await
}

/// The shortened form `docs/core/engine.md` names: the first 1,500 and last 1,000 characters around the ref.
fn short(whole: &str, uid: &str) -> String {
    let chars: Vec<char> = whole.chars().collect();
    assert!(chars.len() > 3_000);
    format!(
        "{}\n[{} characters of this result are left out here. `open` with ref msg:{uid} reads all of it.]\n{}",
        chars[..1_500].iter().collect::<String>(),
        chars.len() - 2_500,
        chars[chars.len() - 1_000..].iter().collect::<String>()
    )
}

/// Moves every recorded request of the session and every turn's end `by` back.
async fn age(db: &Database, by: &str) {
    db_batch(
        db,
        &format!(
            "UPDATE public.model_calls SET started_at = started_at - interval '{by}';
         UPDATE talk.turns SET ended_at = ended_at - interval '{by}'"
        ),
    )
    .await;
}

#[tokio::test]
async fn old_results_stay_whole_while_warm_and_shorten_together_once_cold() {
    let (db, m, core) = conversation(
        "talk_cold_whole_then_short",
        &LIFE,
        rs! {
            rcall!("call_read", read {"path": "long.txt"}), says("Read it."),
            rcall!("call_other", read {"path": "other.txt"}), says("Read the other."),
            says("Third."), says("Fourth."), says("Fifth.")
        },
    )
    .await;
    say(&core, "Read long.txt.").await;
    say(&core, "Now other.txt.").await;
    say(&core, "And then?").await;
    age(&db, "61 minutes").await;
    say(&core, "Back.").await;
    say(&core, "Still there?").await;
    let sent = requests(&m);
    assert!(sent.len() == 7);
    let (first, second) = (&carried(&sent[1])[0], &carried(&sent[3])[1]);
    has! { first; MIDDLE };
    lacks! { &short(first, "u"); MIDDLE };
    // Within the life: both results whole, and the request starts with the bytes of the one before.
    assert!(carried(&sent[4]) == [first.clone(), second.clone()]);
    assert!(sent[4][..sent[3].len()] == sent[3][..]);
    // Past it: every long result shortened in the one request, each naming the row that keeps it whole.
    let (u1, u2) = (
        uid_of(&db, "call_read").await,
        uid_of(&db, "call_other").await,
    );
    assert!(carried(&sent[5]) == [short(first, &u1), short(second, &u2)]);
    // Then warm again: the shortened start stays as it went.
    assert!(sent[6][..sent[5].len()] == sent[5][..]);
    let (_, msgs) = stored(&db).await;
    let tools: Vec<&str> = msgs
        .iter()
        .filter(|(r, ..)| r == "tool")
        .map(|(_, c, ..)| c.as_str())
        .collect();
    assert!(tools == [first.as_str(), second.as_str()]);
}

/// One read, the record changed by `tamper`, one more turn: whether that turn's request carries the read shortened.
async fn shortened_after(name: &str, args: &[&str], tamper: &str) -> bool {
    let (db, m, core) = conversation(
        name,
        args,
        rs! { rcall!("call_read", read {"path": "long.txt"}), says("Read it."), says("Again.") },
    )
    .await;
    say(&core, "Read long.txt.").await;
    db_batch(&db, tamper).await;
    say(&core, "Back.").await;
    let sent = requests(&m);
    assert!(sent.len() == 3, "{name}");
    let (whole, now) = (&carried(&sent[1])[0], &carried(&sent[2])[0]);
    if now == whole {
        return false;
    }
    assert!(
        *now == short(whole, &uid_of(&db, "call_read").await),
        "{name}"
    );
    true
}

/// Every recorded request sent and answered `ago`, and every turn ended then.
fn back(ago: &str) -> String {
    format!(
        "UPDATE public.model_calls SET started_at = now() - interval '{ago}', duration_ms = 0;
         UPDATE talk.turns SET ended_at = now() - interval '{ago}';"
    )
}

#[tokio::test]
async fn the_cut_waits_for_a_set_life_and_a_proven_last_request() {
    let back2 = back("2 hours");
    let other = ["--cache-life", "other-model=60"];
    let cases: [(&str, &[&str], String, bool); 9] = [
        ("talk_cold_under", &LIFE, back("59 minutes"), false),
        ("talk_cold_past", &LIFE, back("61 minutes"), true),
        // Sent three hours ago and read whole thirty minutes ago, by a turn that ended two hours ago: the life runs from
        // the end of the request.
        ("talk_cold_slow", &LIFE, format!("{back2} UPDATE public.model_calls SET started_at = now() - interval '3 hours', duration_ms = 9000000"), false),
        ("talk_cold_no_life", &[], back2.clone(), false),
        ("talk_cold_other_model", &other, back2.clone(), false),
        // No row proves a request, however long ago the turn ended.
        ("talk_cold_no_record", &LIFE, format!("{back2} DELETE FROM public.model_calls"), false),
        // A turn that ended after the last record without completing may have sent a request it never reported, even
        // when that end is past the life.
        ("talk_cold_unfinished", &LIFE, format!("{back2} UPDATE talk.turns SET state = 'interrupted', ended_at = now() - interval '90 minutes'"), false),
        // Two rows with the result's call and text: no one row names it, so it stays whole.
        ("talk_cold_two_rows", &LIFE, format!("{back2} INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                role, scope, content, content_sha256, ts, tool_call_id, tool_name)
            SELECT uid || '-again', source, agent_id, session_id, conversation_id, turn_id, role, scope, content, content_sha256,
                ts, tool_call_id, tool_name FROM talk.messages WHERE role = 'tool'"), false),
        ("talk_cold_forgotten", &LIFE, format!("{back2} UPDATE talk.messages SET forgotten_at = now() WHERE role = 'tool'"), false),
    ];
    for (name, args, tamper, expected) in cases {
        assert!(
            shortened_after(name, args, &tamper).await == expected,
            "{name}"
        );
    }
}

/// A turn whose last request's row failed to write, its earlier row two hours old: the cut waits for the life to pass
/// since the turn ended, which is after that last request. The case past the life also proves the first turn had two
/// rows: with none left the read would stay whole.
#[tokio::test]
async fn a_missing_final_request_of_a_completed_turn_waits_for_its_end() {
    let tamper = |ended: &str| {
        format!(
            "DELETE FROM public.model_calls WHERE call_id = (SELECT max(call_id) FROM public.model_calls WHERE purpose = 'turn');
             {} UPDATE talk.turns SET ended_at = now() - interval '{ended}';",
            back("2 hours")
        )
    };
    for (name, ended, expected) in [
        ("talk_cold_lost_last_warm", "30 minutes", false),
        ("talk_cold_lost_last_cold", "61 minutes", true),
    ] {
        assert!(
            shortened_after(name, &LIFE, &tamper(ended)).await == expected,
            "{name}"
        );
    }
}

/// A subagent's request carries a prefix of its own, so a recent one keeps nothing of the session warm: with the lead's
/// requests past the life, the next turn shortens the read.
#[tokio::test]
async fn a_subagents_recent_request_does_not_keep_the_session_warm() {
    let plan = rs! {
        rcall!("call_read", read {"path": "long.txt"}), look(), says("Read and looked."), says("Again.")
    };
    let (db, m, core) =
        conversation_with("talk_cold_subagent_recent", &LIFE, with_subagents(plan)).await;
    done(&say(&core, "Read long.txt and have a helper look.").await);
    db_exec(
        &db,
        "UPDATE public.model_calls SET started_at = now() - interval '2 hours', duration_ms = 0
         WHERE usage ->> 'total_tokens' IS DISTINCT FROM $1",
        &[&SUBAGENT_TOKENS],
    )
    .await;
    db_batch(
        &db,
        "UPDATE talk.turns SET ended_at = now() - interval '2 hours'",
    )
    .await;
    done(&say(&core, "Back.").await);
    let (whole, now) = lead_reads(&m);
    assert!(now == short(&whole, &uid_of(&db, "call_read").await));
    let purposes: Vec<String> = db_col(
        &db,
        "SELECT purpose FROM public.model_calls WHERE turn_id = (SELECT turn_id FROM talk.turns ORDER BY seq LIMIT 1)
         ORDER BY purpose",
    )
    .await;
    assert!(
        purposes == ["subagent", "turn", "turn", "turn"],
        "{purposes:?}"
    );
}

/// A turn whose own request rows are missing and whose subagent's row is there proves no request of the session, so
/// the cut waits.
#[tokio::test]
async fn a_turn_with_only_its_subagents_rows_holds_the_cut_back() {
    let plan = rs! {
        rcall!("call_read", read {"path": "long.txt"}), says("Read it."), look(), says("Looked too."), says("Again.")
    };
    let (db, m, core) =
        conversation_with("talk_cold_subagent_only", &LIFE, with_subagents(plan)).await;
    done(&say(&core, "Read long.txt.").await);
    done(&say(&core, "Have a helper look.").await);
    let looked: uuid::Uuid = db_one(
        &db,
        "SELECT turn_id FROM talk.turns ORDER BY seq DESC LIMIT 1",
    )
    .await;
    // The turn ended after the last row and past the life: only the missing rows hold the cut back.
    db_batch(
        &db,
        &format!(
            "{} UPDATE talk.turns SET ended_at = now() - interval '90 minutes' WHERE turn_id = '{looked}'",
            back("2 hours")
        ),
    )
    .await;
    // As if the lead's rows of that turn had failed to write: only its subagent's row is left.
    db_exec(
        &db,
        "DELETE FROM public.model_calls WHERE turn_id = $1 AND usage ->> 'total_tokens' IS DISTINCT FROM $2",
        &[&looked, &SUBAGENT_TOKENS],
    )
    .await;
    let left: Vec<String> = qrows(
        &db,
        "SELECT purpose FROM public.model_calls WHERE turn_id = $1",
        &[&looked],
    )
    .await
    .iter()
    .map(|r| r.get(0))
    .collect();
    done(&say(&core, "Back.").await);
    let (whole, now) = lead_reads(&m);
    assert!(now == whole);
    assert!(left == ["subagent"], "{left:?}");
}

#[tokio::test]
async fn a_shortened_result_opens_whole_for_its_own_agent_and_no_other() {
    let (db, m, core) = conversation(
        "talk_cold_opens",
        &LIFE,
        rs! { rcall!("call_read", read {"path": "long.txt"}), says("Read it."), says("Again.") },
    )
    .await;
    db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    say(&core, "Read long.txt.").await;
    age(&db, "2 hours").await;
    say(&core, "Back.").await;
    let uid = uid_of(&db, "call_read").await;
    let whole = &carried(&requests(&m)[1])[0];
    assert!(carried(&requests(&m)[2]) == [short(whole, &uid)]);
    drop(core);
    let opened = |id: &str| call1(id, "open", json!({"ref": format!("msg:{uid}")}));
    let m = scripted_turns(rs! {
        opened("call_open"), says("Opened."),
        opened("call_peek"), says("No."),
        opened("call_after"), says("Gone."),
    });
    let core = Core::start_with_args(&db, &m, &LIFE);
    say(&core, "Open the whole of it.").await;
    let own = str_in(&m.requests(), "call_open");
    has! { &own; &format!("{MIDDLE} long") };
    post(&core, "beta", "Open it.").await;
    let other = str_in(&m.requests(), "call_peek");
    has! { &other; "is not readable" };
    lacks! { &other; MIDDLE, "가나다라" };
    db_exec(
        &db,
        "UPDATE talk.messages SET forgotten_at = now() WHERE uid = $1",
        &[&uid],
    )
    .await;
    say(&core, "And again?").await;
    let forgotten = str_in(&m.requests(), "call_after");
    has! { &forgotten; "is not readable" };
    lacks! { &forgotten; MIDDLE };
}
