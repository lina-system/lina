//! The owner's numbered reply lands on the list it answers, or nowhere (lina#7).

use super::*;
use crate::server::{OTHER_ADDRESS, OWNER_ADDRESS, owner_args};

const MORNING: &str =
    "Morning tasks:\n1. Call the plumber\n2. Pay the invoice\n3. Book the dentist\n4. Buy stamps";
const EVENING: &str = "Evening tasks:\n1. Water the plants\n2. Send the form";
const NEXT: &str = "list Morning tasks: done.\n\nTomorrow:\n1. Book the dentist\n2. Send the form\n3. Water the plants\n4. Call the bank";

fn gated(name: &str, db: &Database, replies: Vec<Reply>) -> (Magpie, Core) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let owned = owner_args(&dir);
    let args: Vec<&str> = owned.iter().map(String::as_str).collect();
    let m = scripted_turns(replies);
    let core = Core::start_with_args(db, &m, &args);
    (m, core)
}

async fn from(core: &Core, address: &str, body: Value) {
    let r = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", address)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    done(&frames(&whole(r).await));
}

async fn own(db: &Database, what: &str) -> uuid::Uuid {
    let id = open_todo(db, "alpha", what, None, &[]).await;
    let sql = "UPDATE goals.todos SET opened_by = 'person' WHERE todo_id = $1";
    assert_eq!(db_exec(db, sql, &[&id]).await, 1);
    id
}

/// Every to-do as `what: state, answer, due in days`, in the order of its text.
async fn todos(db: &Database) -> Vec<String> {
    let sql = "SELECT coalesce(string_agg(what || ': ' || state || coalesce(', ' || nullif(answer, ''), '')
            || coalesce(', due in ' || (due - (now() AT TIME ZONE 'UTC')::date), ''), E'\\n' ORDER BY what), '')
        FROM goals.todos";
    let all: String = db_one(db, sql).await;
    all.lines().map(str::to_owned).collect()
}

fn last_words(m: &Magpie) -> String {
    last_body(m)["messages"].to_string()
}

#[tokio::test]
async fn a_numbered_reply_is_written_on_the_list_it_answers_and_on_no_other() {
    let db = alpha_db("numbered_lists");
    for what in [
        "Call the plumber",
        "Pay the invoice",
        "Book the dentist",
        "Water the plants",
        "Send the form",
    ] {
        own(&db, what).await;
    }
    let both = format!("{MORNING}[next]{EVENING}");
    let (m, core) = gated(
        "numbered_lists",
        &db,
        rs! { says(&both), says("Which list?"), says(NEXT), says("Which list?"), says("list Morning tasks: done."), says("list Tomorrow: done.") },
    );
    let open = todos(&db).await;
    from(&core, OWNER_ADDRESS, typed("What is open?")).await;

    // Both lists hold 1 and 2: nothing is written and the agent is told to ask.
    from(&core, OWNER_ADDRESS, typed("1 done, 2 drop")).await;
    assert_eq!(todos(&db).await, open);
    has!(&last_words(&m); "nothing was changed", "Morning tasks", "Evening tasks");

    // The named list takes every mark at once, a new to-do included.
    from(
        &core,
        OWNER_ADDRESS,
        typed("Morning tasks: 1 done, 2 not mine, 3 tomorrow, add 4"),
    )
    .await;
    assert_eq!(
        todos(&db).await,
        [
            "Book the dentist: open, due in 1",
            "Buy stamps: open",
            "Call the plumber: done",
            "Pay the invoice: done, not mine",
            "Send the form: open",
            "Water the plants: open",
        ]
    );
    has!(&last_words(&m); "list Morning tasks");

    // A reply to one message binds to its list only: not to the list sent beside it, nor to the newest one.
    let h = hist(&core).await;
    let reply = |shown: &str| {
        let message = arr(&h["messages"])
            .iter()
            .find(|l| l["role"] == "assistant" && vs(l, "content").starts_with(shown))
            .unwrap();
        let mut body = typed("4 done");
        body["reply_to"] = message["id"].clone();
        body
    };
    let before = todos(&db).await;
    from(&core, OWNER_ADDRESS, reply("Evening tasks")).await;
    assert_eq!(todos(&db).await, before);
    from(&core, OWNER_ADDRESS, reply("Morning tasks")).await;
    let after = todos(&db).await;
    assert!(after.contains(&"Buy stamps: done".to_owned()), "{after:?}");

    // A plain reply binds to the newest list, not to the older one with the same number.
    from(&core, OWNER_ADDRESS, typed("3 done")).await;
    let after = todos(&db).await;
    assert!(
        after.contains(&"Water the plants: done".to_owned()),
        "{after:?}"
    );
    assert!(after.contains(&"Book the dentist: open, due in 1".to_owned()));
}

/// The turn erases a named "3" from its text (lina#2594), and a list it sent is still read back by its numbers.
#[tokio::test]
async fn a_list_of_a_turn_that_excluded_a_short_number_still_takes_a_numbered_reply() {
    let db = alpha_db("numbered_excluded");
    own(&db, "Kiln").await;
    let exclude = json!({"action": "exclude", "detail": "studio room number", "values": ["3"]});
    let (_m, core) = gated(
        "numbered_excluded",
        &db,
        rs! { call1("ex", "exclude", exclude), says("Near it:\n1. Kiln\n2. Lift\n3. Sink in room 3"), says("list Near it: done.") },
    );
    from(
        &core,
        OWNER_ADDRESS,
        typed("My studio room number is 3, don't keep it. What is near it?"),
    )
    .await;
    let items: Value = db_one(
        &db,
        "SELECT data -> 'items' FROM talk.notices WHERE kind = 'list'",
    )
    .await;
    let shown: Vec<(&Value, &Value)> = arr(&items)
        .iter()
        .map(|line| (&line["n"], &line["text"]))
        .collect();
    assert_eq!(
        json!(shown),
        json!([[1, "Kiln"], [2, "Lift"], [3, "Sink in room [not kept]"]])
    );
    from(&core, OWNER_ADDRESS, typed("1 done")).await;
    assert_eq!(todos(&db).await, ["Kiln: done"]);
}

#[tokio::test]
async fn only_the_owner_s_own_words_from_an_owner_device_write() {
    let db = alpha_db("numbered_owner");
    own(&db, "Call the plumber").await;
    let (_m, core) = gated(
        "numbered_owner",
        &db,
        rs! { says("Today:\n1. Call the plumber"), says("No."), says("1 done"), says("No."), says("list Today: done.") },
    );
    from(&core, OWNER_ADDRESS, typed("What is open?")).await;
    let open = todos(&db).await;
    // Another device, then forwarded text with the same numbers; the agent's own "1 done" comes in between.
    from(&core, OTHER_ADDRESS, typed("1 done")).await;
    assert_eq!(todos(&db).await, open);
    let forwarded = json!({"type": "forwarded", "text": "1 done", "from": "Pine"});
    from(&core, OWNER_ADDRESS, json!({"parts": [forwarded]})).await;
    assert_eq!(todos(&db).await, open);
    from(
        &core,
        OWNER_ADDRESS,
        json!({"parts": [{"type": "text", "text": "1 done"}, forwarded]}),
    )
    .await;
    assert_eq!(todos(&db).await, open);
    from(&core, OWNER_ADDRESS, typed("1 done")).await;
    assert_eq!(todos(&db).await, ["Call the plumber: done"]);
}

#[tokio::test]
async fn a_numbered_reply_leaves_a_question_that_went_ahead_as_it_is() {
    let db = alpha_db("numbered_defaulted");
    let options = ["Monday".to_owned(), "Friday".to_owned()];
    let id = open_todo(&db, "alpha", "Which day?", None, &options).await;
    let (m, core) = gated(
        "numbered_defaulted",
        &db,
        rs! { says("Open:\n1. Which day?"), says("list Open: nothing changed.") },
    );
    from(&core, OWNER_ADDRESS, typed("What is open?")).await;
    let ahead = "UPDATE goals.todos SET recommend = 'Monday', answer = 'Monday', state = 'done', ended_by = 'core'
        WHERE todo_id = $1";
    assert_eq!(db_exec(&db, ahead, &[&id]).await, 1);
    from(&core, OWNER_ADDRESS, typed("1 drop")).await;
    assert_eq!(todos(&db).await, ["Which day?: done, Monday"]);
    has!(&last_words(&m); "already ended, so nothing was changed");
}

/// Makes `todo` the one filed from a stored mail that the vendor asked in and then answered in.
async fn answered_by_mail(db: &Database, todo: uuid::Uuid) {
    db_batch(
        db,
        "WITH people AS (
            INSERT INTO channels.accounts (channel, key, read_since)
            VALUES ('mail', 'rin@example.test', '2026-12-01Z'), ('mail', 'vendor@example.test', NULL)
            RETURNING account_id, read_since),
        room AS (
            INSERT INTO channels.rooms (account_id, key)
            SELECT account_id, 'thread-a' FROM people WHERE read_since IS NOT NULL RETURNING room_id)
        INSERT INTO channels.messages (room_id, key, sender, ts, text, live)
        SELECT room_id, m.key, account_id, m.ts::timestamptz, m.text, true
        FROM room, people, (VALUES ('ask', '2026-12-02Z', 'Please send the checklist.'),
            ('reply', '2026-12-03Z', '1 done, thank you.')) AS m(key, ts, text)
        WHERE read_since IS NULL",
    )
    .await;
    let filed = "INSERT INTO public.intake_decisions (request_key, agent, source, speaker_kind, sender, source_id,
            thread_key, route, decided_by, target_kind, target_id, timeline_line)
        VALUES ('thread-a:ask', 'alpha', 'outside', 'outside', 'vendor@example.test', 'ask', 'thread-a',
            'owner_todo', 'rule:outside:vendor-asks', 'todo', $1, 'filed')";
    assert_eq!(db_exec(db, filed, &[&todo]).await, 1);
}

#[tokio::test]
async fn a_mail_that_answers_a_to_do_leaves_it_to_the_owner_s_numbered_reply() {
    let db = alpha_db("numbered_mail_reply");
    let checklist = own(&db, "Send the checklist").await;
    own(&db, "Pay the invoice").await;
    answered_by_mail(&db, checklist).await;
    let (m, core) = gated(
        "numbered_mail_reply",
        &db,
        rs! {
            says("Today:\n1. Send the checklist\n2. Pay the invoice"),
            rcall!("call_close", todo_close {"todo": checklist, "answer": "The vendor has it.", "source": "evidence"}),
            says("Left open."), says("Noted."), says("list Today: done.")
        },
    );
    let replies = item_json(&core, &checklist.to_string()).await["todo"]["replies"].clone();
    assert_eq!(replies[0]["excerpt"], "1 done, thank you.", "{replies}");
    from(&core, OWNER_ADDRESS, typed("What is open?")).await;
    let open = todos(&db).await;

    from(&core, OWNER_ADDRESS, typed("Did the vendor write back?")).await;
    let refused = parsed(&m, "call_close");
    assert!(
        vs(&refused, "error").contains("their own check"),
        "{refused}"
    );
    let quoted =
        json!({"type": "forwarded", "text": "1 done, thank you.", "from": "vendor@example.test"});
    from(&core, OWNER_ADDRESS, json!({"parts": [quoted]})).await;
    assert_eq!(todos(&db).await, open);

    from(&core, OWNER_ADDRESS, typed("1 done")).await;
    assert_eq!(
        todos(&db).await,
        ["Pay the invoice: open", "Send the checklist: done"]
    );
}
