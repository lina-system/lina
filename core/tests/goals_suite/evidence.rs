use std::fs;

use lina_core::goals::{
    self as cg, Answer, Answered, EndedBy, External, ExternalState, NewTodo, OpenedBy, Source,
    TodoId,
};
use lina_core::store::{AgentId, Store};
use reqwest::Method;
use serde_json::{Value, json};
use tokio_postgres::error::SqlState;

use crate::magpie::Magpie;
use crate::server::{Core, OWNER_ADDRESS};
use crate::support::Database;
use crate::{
    api_json, db_init, events_after, new_todo, open_todo, owner, start_gated, store, tmp_dir,
};

const APPROVED: &str = "Expense report 2026-11 is approved.";
const SENT: &str = "Attached is the signed lease.";
const SAW: &str = "The approvals desk approved the November expense report.";
const ATTACH: &str = "INSERT INTO goals.todo_evidence (todo_id, kind, source, line, agent) VALUES ($1, $2, $3, $4, 'alpha')";

/// Stores two synthetic mails, each in its own room: the approval of an expense report, and the person's sent mail.
fn mails(db: &Database, name: &str) {
    let line = |room: &str, sender: &str, text: &str| {
        serde_json::json!({
            "channel": "mail", "account": "rin@example.test", "room": room, "id": room, "sender": sender,
            "ts": "2026-11-20T09:00:00+09:00", "text": text,
        })
        .to_string()
    };
    let export = tmp_dir(name).join("mails.jsonl");
    let lines = [
        line("approved", "approvals@example.test", APPROVED),
        line("sent", "rin@example.test", SENT),
    ];
    fs::write(&export, lines.join("\n")).unwrap();
    db.lina_core(&["keep", "channels", export.to_str().unwrap()]);
}

fn leave_out(db: &Database, room: &str) {
    db.lina_core(&[
        "keep",
        "channels",
        "leave-out",
        "mail",
        "rin@example.test",
        room,
    ]);
}

async fn mail(db: &Database, key: &str) -> i64 {
    let sql = "SELECT message_id FROM channels.messages WHERE key = $1";
    owner(db)
        .await
        .query_one(sql, &[&key])
        .await
        .unwrap()
        .get(0)
}

/// Writes evidence as the store's owner: no agent writes it.
async fn attach(db: &Database, todo: TodoId, kind: &str, source: i64) -> Result<u64, SqlState> {
    owner(db)
        .await
        .execute(ATTACH, &[&todo.0, &kind, &source, &SAW])
        .await
        .map_err(|e| e.code().expect("a database error").clone())
}

/// The to-do's state, who ended it and with what answer, and the kind and source of its evidence.
type Row = (
    String,
    Option<String>,
    Option<String>,
    Option<(String, i64)>,
);

async fn row(s: &Store, todo: TodoId) -> Row {
    sh! { s, |tx| {
        let sql = "SELECT w.state, w.ended_by, w.answer, e.kind, e.source
            FROM goals.todos w LEFT JOIN goals.todo_evidence e USING (todo_id) WHERE w.todo_id = $1";
        let r = tx.query_one(sql, &[&todo.0]).await?;
        let evidence = r.get::<_, Option<String>>(3).map(|kind| (kind, r.get(4)));
        Ok((r.get(0), r.get(1), r.get(2), evidence))
    } }
}

fn open(evidence: Option<(&str, i64)>) -> Row {
    let evidence = evidence.map(|(kind, source)| (kind.to_owned(), source));
    ("open".to_owned(), None, None, evidence)
}

fn by_agent(what: &str) -> NewTodo<'_> {
    NewTodo {
        opened_by: OpenedBy::Agent,
        ..new_todo(None, None, what)
    }
}

async fn person_todo(s: &Store, what: &str) -> TodoId {
    open_todo(s, "alpha", new_todo(None, None, what))
        .await
        .unwrap()
}

async fn ends(s: &Store, todo: TodoId, by: EndedBy) -> bool {
    let closed = s
        .shared(async |tx| cg::todo_close(tx, todo, None, by, Some("It is settled.")).await)
        .await;
    matches!(closed, Ok(true))
}

async fn checks(s: &Store, todo: TodoId) -> Answered {
    sh! { s, |tx| cg::todo_answer(tx, todo, Answer::Text("")).await }
}

#[tokio::test]
async fn a_source_that_closes_its_item_leaves_a_to_do_with_evidence_to_the_person() {
    let db = db_init("evidence_import", &["alpha"]);
    mails(&db, "evidence_import");
    let s = store(&db, 1).await;
    let alpha = AgentId::new("alpha");
    let import = async |revision: i64, state: ExternalState| -> (TodoId, bool) {
        let external = External {
            once_key: Some("yard:1"),
            revision: Some(revision),
            state: Some(state),
            ..Default::default()
        };
        sh! { &s, |tx| cg::todo_import(tx, &alpha, new_todo(None, None, "File the expense report"), external).await }
    };
    let (todo, _) = import(1, ExternalState::Open).await;
    let approved = mail(&db, "approved").await;
    attach(&db, todo, "approval_mail", approved).await.unwrap();
    eq! { import(2, ExternalState::Closed).await, (todo, false) };
    eq! { row(&s, todo).await, open(Some(("approval_mail", approved))) };
}

#[tokio::test]
async fn evidence_is_one_of_three_kinds_from_a_stored_message_and_no_agent_writes_it() {
    let db = db_init("evidence_written", &["alpha"]);
    mails(&db, "evidence_written");
    let s = store(&db, 1).await;
    let todo = person_todo(&s, "File the expense report").await;
    let approved = mail(&db, "approved").await;
    let before: i64 = q1! { &s, "SELECT coalesce(max(seq), 0) FROM public.events" };

    let by_agent = sc! { &s, "alpha", |tx| Ok(tx.execute(ATTACH, &[&todo.0, &"approval_mail", &approved, &SAW]).await) };
    let refused = by_agent.expect_err("an agent wrote evidence");
    eq! { refused.code(), Some(&SqlState::INSUFFICIENT_PRIVILEGE) };
    eq! { attach(&db, todo, "approval_mail", i64::MAX).await, Err(SqlState::FOREIGN_KEY_VIOLATION) };
    for other in ["payment_receipt", "APPROVAL_MAIL", ""] {
        eq! { attach(&db, todo, other, approved).await, Err(SqlState::CHECK_VIOLATION), "{other}" };
    }
    eq! { row(&s, todo).await, open(None) };
    eq! { events_after(&s, before).await, vec![] };

    for kind in ["approval_mail", "sent_mail", "approval_notice"] {
        let other = person_todo(&s, kind).await;
        eq! { attach(&db, other, kind, approved).await, Ok(1) };
        eq! { row(&s, other).await, open(Some((kind, approved))) };
    }
}

#[tokio::test]
async fn a_to_do_with_evidence_stays_open_until_the_person_checks_it() {
    let db = db_init("evidence_person_ends", &["alpha"]);
    mails(&db, "evidence_person_ends");
    let s = store(&db, 1).await;
    let approved = mail(&db, "approved").await;
    let todo = open_todo(
        &s,
        "alpha",
        NewTodo {
            recommend: "File it",
            ..by_agent("File the expense report")
        },
    )
    .await
    .unwrap();
    eq! { attach(&db, todo, "approval_mail", approved).await, Ok(1) };
    let attached = open(Some(("approval_mail", approved)));

    for by in [
        EndedBy::Agent(Source::Evidence),
        EndedBy::Agent(Source::Earlier),
        EndedBy::Agent(Source::ThisTurn(0)),
        EndedBy::Core,
    ] {
        ok! { !ends(&s, todo, by).await, "{by:?} ended a to-do with evidence" };
        eq! { row(&s, todo).await, attached, "{by:?}" };
    }
    let defaulted = s
        .shared(async |tx| cg::todo_default(tx, todo, cg::Ending::Heard).await)
        .await;
    ok! { matches!(defaulted, Ok(None)), "the recommendation ended a to-do with evidence: {defaulted:?}" };
    let now = std::time::SystemTime::now();
    let due = sh! { &s, |tx| {
        cg::todo_wait(tx, todo, now).await?;
        cg::todos_default_due(tx, chrono::DateTime::from(now)).await
    } };
    ok! { !due.contains(&todo), "a to-do with evidence is due to go ahead" };
    eq! { row(&s, todo).await, attached };

    eq! { checks(&s, todo).await, Answered::Ended(vec![todo]) };
    let done = (
        "done".to_owned(),
        Some("person".to_owned()),
        Some(String::new()),
        attached.3,
    );
    eq! { row(&s, todo).await, done };
}

#[tokio::test]
async fn an_agent_never_ends_the_person_s_own_to_do_whatever_source_it_names() {
    let db = db_init("evidence_agent_close", &["alpha"]);
    mails(&db, "evidence_agent_close");
    let s = store(&db, 1).await;
    let sent = mail(&db, "sent").await;
    let its_word = [
        EndedBy::Agent(Source::Evidence),
        EndedBy::Agent(Source::Earlier),
        EndedBy::Agent(Source::ThisTurn(0)),
    ];

    let never_attached = person_todo(&s, "Renew the passport").await;
    for by in its_word {
        ok! { !ends(&s, never_attached, by).await, "{by:?}, with no evidence" };
    }
    eq! { row(&s, never_attached).await, open(None) };

    let todo = person_todo(&s, "Send the signed lease").await;
    eq! { attach(&db, todo, "sent_mail", sent).await, Ok(1) };
    let mut deleting = owner(&db).await;
    let deletion = deleting.transaction().await.unwrap();
    let gone = deletion
        .execute(
            "DELETE FROM channels.messages WHERE message_id = $1",
            &[&sent],
        )
        .await
        .unwrap();
    eq! { gone, 1 };
    for by in its_word {
        ok! { !ends(&s, todo, by).await, "{by:?}, while its source is being deleted" };
    }
    eq! { row(&s, todo).await, open(Some(("sent_mail", sent))) };
    deletion.commit().await.unwrap();
    eq! { row(&s, todo).await, open(None) };
    for by in its_word {
        ok! { !ends(&s, todo, by).await, "{by:?}, after its source is deleted" };
    }
    eq! { row(&s, todo).await, open(None) };

    let own_question = open_todo(&s, "alpha", by_agent("Which moving day?"))
        .await
        .unwrap();
    ok! { ends(&s, own_question, EndedBy::Agent(Source::Evidence)).await, "an agent's own question" };
    let (state, ended_by, ..) = row(&s, own_question).await;
    eq! { (state.as_str(), ended_by.as_deref()), ("done", Some("agent")) };
}

#[tokio::test]
async fn a_deleted_source_takes_its_own_evidence_and_leaves_the_person_s_check_and_other_to_dos() {
    let db = db_init("evidence_source_deleted", &["alpha"]);
    mails(&db, "evidence_source_deleted");
    let s = store(&db, 1).await;
    let (approved, sent) = (mail(&db, "approved").await, mail(&db, "sent").await);
    let checked = person_todo(&s, "Send the signed lease").await;
    let waiting = person_todo(&s, "Tell the landlord it is sent").await;
    let other = person_todo(&s, "File the expense report").await;
    eq! { attach(&db, checked, "sent_mail", sent).await, Ok(1) };
    eq! { attach(&db, waiting, "sent_mail", sent).await, Ok(1) };
    eq! { attach(&db, other, "approval_mail", approved).await, Ok(1) };
    eq! { checks(&s, checked).await, Answered::Ended(vec![checked]) };
    let copies: i64 = q1! { &s, "SELECT count(*) FROM goals.todos w LEFT JOIN goals.todo_evidence e USING (todo_id)
    WHERE (to_jsonb(w)::text || coalesce(to_jsonb(e)::text, '')) LIKE ANY (ARRAY['%' || $1::text || '%', '%' || $2::text || '%'])", SENT, APPROVED };
    eq! { copies, 0, "a row copies its message" };

    leave_out(&db, "sent");

    let done = (
        "done".to_owned(),
        Some("person".to_owned()),
        Some(String::new()),
        None,
    );
    eq! { row(&s, checked).await, done };
    eq! { row(&s, waiting).await, open(None) };
    eq! { row(&s, other).await, open(Some(("approval_mail", approved))) };
    eq! { attach(&db, waiting, "sent_mail", sent).await, Err(SqlState::FOREIGN_KEY_VIOLATION) };
}

async fn check(core: &Core, todos: &[TodoId]) -> (u16, Value) {
    let ids: Vec<String> = todos.iter().map(|t| t.0.to_string()).collect();
    let body = json!({"items": ids});
    api_json(
        core,
        Method::POST,
        "/goals/items/check",
        Some(OWNER_ADDRESS),
        Some(&body),
    )
    .await
}

async fn shown(core: &Core, todo: TodoId) -> Value {
    let path = format!("/goals/items/{}", todo.0);
    let (status, item) = api_json(core, Method::GET, &path, Some(OWNER_ADDRESS), None).await;
    eq! { status, 200, "{item}" };
    item["todo"].clone()
}

/// The evidence the board reads for `todo`, on its own item and in the list of open items.
async fn read(core: &Core, todo: TodoId) -> (Option<Value>, Option<Value>) {
    let get = async |path: &str| {
        api_json(core, Method::GET, path, Some(OWNER_ADDRESS), None)
            .await
            .1
    };
    let one = get(&format!("/goals/items/{}", todo.0)).await;
    let list = get("/goals/items").await;
    let listed = list["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|i| i["id"] == json!(todo.0.to_string()));
    (
        one["todo"].get("evidence").cloned(),
        listed.and_then(|i| i["todo"].get("evidence").cloned()),
    )
}

fn hold(db: &Database, held: bool) {
    let refused = [
        "keep",
        "channels",
        "failed",
        "mail",
        "mac-a",
        "2026-12-12T10:00:00+09:00",
        "grant_refused",
    ];
    let lifted = ["keep", "channels", "lift", "mail", "mac-a"];
    db.lina_core(if held { &refused } else { &lifted });
}

fn done(evidence: Option<(&str, i64)>) -> Row {
    let evidence = evidence.map(|(kind, source)| (kind.to_owned(), source));
    (
        "done".to_owned(),
        Some("person".to_owned()),
        Some(String::new()),
        evidence,
    )
}

#[tokio::test]
async fn the_person_checks_several_to_dos_with_evidence_at_once_and_each_is_theirs() {
    let db = db_init("evidence_checked_at_once", &["alpha"]);
    mails(&db, "evidence_checked_at_once");
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let (approved, sent) = (mail(&db, "approved").await, mail(&db, "sent").await);
    let filed = person_todo(&s, "File the expense report").await;
    let lease = open_todo(&s, "alpha", by_agent("Send the signed lease"))
        .await
        .unwrap();
    let bare = person_todo(&s, "Renew the passport").await;
    eq! { attach(&db, filed, "approval_mail", approved).await, Ok(1) };
    eq! { attach(&db, lease, "sent_mail", sent).await, Ok(1) };
    let (core, _) = start_gated(&db, &magpie, "evidence-checked-at-once");

    eq! { shown(&core, filed).await["evidence"], json!({"kind": "approval_mail", "line": SAW}) };
    eq! { shown(&core, bare).await.get("evidence"), None };

    let (status, refused) = check(&core, &[filed, bare, lease]).await;
    eq! { (status, &refused["error"]["code"]), (409, &json!("no_evidence")), "{refused}" };
    let (status, refused) = check(&core, &[]).await;
    eq! { (status, &refused["error"]["code"]), (400, &json!("invalid_check")), "{refused}" };
    eq! { row(&s, filed).await, open(Some(("approval_mail", approved))) };
    eq! { row(&s, lease).await, open(Some(("sent_mail", sent))) };

    let (status, ended) = check(&core, &[filed, lease, filed]).await;
    let ids: Vec<Value> = ended["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|i| i["id"].clone())
        .collect();
    let both = vec![json!(filed.0.to_string()), json!(lease.0.to_string())];
    eq! { (status, ids), (200, both), "{ended}" };
    let over = json!({"options": [], "reason": "not_open"});
    eq! { ended["items"][0]["todo"]["accepts"], over, "{ended}" };
    eq! { row(&s, filed).await, done(Some(("approval_mail", approved))) };
    eq! { row(&s, lease).await, done(Some(("sent_mail", sent))) };
    eq! { row(&s, bare).await, open(None) };
}

#[tokio::test]
async fn the_check_ends_only_what_was_picked_and_only_while_its_source_stands() {
    let db = db_init("evidence_check_narrow", &["alpha"]);
    mails(&db, "evidence_check_narrow");
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let (approved, sent) = (mail(&db, "approved").await, mail(&db, "sent").await);
    let picked = person_todo(&s, "File the expense report").await;
    let same_unpicked = person_todo(&s, "File the report of November").await;
    let not_picked = person_todo(&s, "Send the signed lease").await;
    let approval = open_todo(&s, "alpha", by_agent("Pay the deposit"))
        .await
        .unwrap();
    let held = NewTodo {
        held: true,
        ..by_agent("Book the movers")
    };
    let held = open_todo(&s, "alpha", held).await.unwrap();
    for todo in [picked, approval, held] {
        eq! { attach(&db, todo, "approval_mail", approved).await, Ok(1) };
    }
    eq! { attach(&db, not_picked, "sent_mail", sent).await, Ok(1) };
    let asks = owner(&db).await;
    asks.execute(
        "UPDATE goals.todos SET same_as = $2 WHERE todo_id = $1",
        &[&same_unpicked.0, &picked.0],
    )
    .await
    .unwrap();
    asks.execute(
        "UPDATE goals.todos SET approval = '{}' WHERE todo_id = $1",
        &[&approval.0],
    )
    .await
    .unwrap();
    let (core, _) = start_gated(&db, &magpie, "evidence-check-narrow");
    let with = open(Some(("approval_mail", approved)));

    for other in [approval, held] {
        let (status, refused) = check(&core, &[picked, other]).await;
        eq! { (status, &refused["error"]["code"]), (409, &json!("no_evidence")), "{refused}" };
        eq! { (row(&s, picked).await, row(&s, other).await), (with.clone(), with.clone()) };
    }

    eq! { read(&core, held).await, (None, None), "a to-do not shown to the person yet" };
    let seen = Some(json!({"kind": "approval_mail", "line": SAW}));
    eq! { read(&core, picked).await, (seen.clone(), seen.clone()) };

    hold(&db, true);
    eq! { read(&core, picked).await, (None, None), "its channel is held" };
    let (status, refused) = check(&core, &[picked]).await;
    eq! { (status, &refused["error"]["code"]), (409, &json!("no_evidence")), "{refused}" };
    eq! { row(&s, picked).await, with, "a hold removes nothing" };
    ok! { !ends(&s, picked, EndedBy::Agent(Source::Evidence)).await, "a hold opens no ending by an agent" };
    hold(&db, false);
    eq! { shown(&core, picked).await["evidence"], json!({"kind": "approval_mail", "line": SAW}) };

    let (status, ended) = check(&core, &[picked]).await;
    eq! { (status, ended["items"].as_array().map(Vec::len)), (200, Some(1)), "{ended}" };
    eq! { row(&s, picked).await, done(Some(("approval_mail", approved))) };
    eq! { row(&s, same_unpicked).await, open(None), "it asks the same and was not picked" };
    eq! { row(&s, not_picked).await, open(Some(("sent_mail", sent))) };
    eq! { (row(&s, approval).await, row(&s, held).await), (with.clone(), with) };

    ok! { sh! { &s, |tx| cg::todo_release(tx, held).await } };
    eq! { read(&core, held).await, (seen.clone(), seen), "shown to the person now" };
}
