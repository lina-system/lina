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
    let db = alpha_db(name);
    let wd = workdir(&db, name);
    fs::write(wd.join("long.txt"), file("long")).unwrap();
    fs::write(wd.join("other.txt"), file("other")).unwrap();
    let m = Magpie::start(replies);
    let core = Core::start_with_args(&db, &m, args);
    (db, m, core)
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

#[tokio::test]
async fn the_cut_waits_for_a_set_life_and_a_proven_last_request() {
    const BACK: &str =
        "UPDATE public.model_calls SET started_at = now() - interval '2 hours', duration_ms = 0;";
    let other = ["--cache-life", "other-model=60"];
    let cases: [(&str, &[&str], String, bool); 10] = [
        ("talk_cold_under", &LIFE, "UPDATE public.model_calls SET started_at = now() - interval '59 minutes', duration_ms = 0".into(), false),
        ("talk_cold_past", &LIFE, "UPDATE public.model_calls SET started_at = now() - interval '61 minutes', duration_ms = 0".into(), true),
        // Sent three hours ago, read whole thirty minutes ago: the life runs from the end.
        ("talk_cold_slow", &LIFE, "UPDATE public.model_calls SET started_at = now() - interval '3 hours', duration_ms = 9000000".into(), false),
        ("talk_cold_no_life", &[], BACK.into(), false),
        ("talk_cold_other_model", &other, BACK.into(), false),
        ("talk_cold_no_record", &LIFE, "DELETE FROM public.model_calls".into(), false),
        // A turn that ended after the last record without completing may have sent a request it never reported.
        ("talk_cold_unfinished", &LIFE, format!("{BACK} UPDATE talk.turns SET state = 'interrupted'"), false),
        // A subagent's request carries another prefix: it keeps nothing of the session warm.
        ("talk_cold_subagent", &LIFE, format!("{BACK} INSERT INTO public.model_calls (agent_id, purpose, turn_id, model, started_at, duration_ms, failed)
            SELECT 'alpha', 'subagent', turn_id, 'test-model', now(), 10, false FROM talk.turns"), true),
        // Two rows with the result's call and text: no one row names it, so it stays whole.
        ("talk_cold_two_rows", &LIFE, format!("{BACK} INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                role, scope, content, content_sha256, ts, tool_call_id, tool_name)
            SELECT uid || '-again', source, agent_id, session_id, conversation_id, turn_id, role, scope, content, content_sha256,
                ts, tool_call_id, tool_name FROM talk.messages WHERE role = 'tool'"), false),
        ("talk_cold_forgotten", &LIFE, format!("{BACK} UPDATE talk.messages SET forgotten_at = now() WHERE role = 'tool'"), false),
    ];
    for (name, args, tamper, expected) in cases {
        assert!(
            shortened_after(name, args, &tamper).await == expected,
            "{name}"
        );
    }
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
    let m = Magpie::start(rs! {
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
