use std::fs;

use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::{EXPORT, cli_err, db_init, lina_cli, owner, support, tmp_dir};

const PAIRS: &str = "SELECT p.n, a.channel || ':' || a.key, b.channel || ':' || b.key, p.evidence FROM memory.link_proposals p JOIN memory.channel_accounts a ON a.account_id = p.account_a JOIN memory.channel_accounts b ON b.account_id = p.account_b ORDER BY p.n";
type Pair = (i32, String, String, Value);

async fn setup(name: &str) -> (support::Database, Client) {
    let db = db_init(name, &["alpha"]);
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let o = owner(&db).await;
    (db, o)
}
fn keep(db: &support::Database, export: &str) -> String {
    db.lina_core(&["keep", "channels", export])
}
fn ans(db: &support::Database, p: &str, a: &str) -> String {
    db.lina_core(&["roster", "answer", p, a]).trim().into()
}
async fn pairs(c: &Client) -> Vec<Pair> {
    rows! { c, PAIRS => |r| (r.get(0), r.get(1), r.get(2), r.get(3)) }
}
async fn todos(c: &Client) -> Vec<(String, String)> {
    rows! { c, "SELECT state, material FROM goals.todos WHERE once_key = 'linking' ORDER BY created_at" => |r| (r.get(0), r.get(1)) }
}
fn mira(n: i32) -> Pair {
    (
        n,
        "talk:t-mira".into(),
        "sms:+15550111".into(),
        json!({"phone": "+15550111"}),
    )
}
fn tavi(n: i32) -> Pair {
    (
        n,
        "talk:t-tavi".into(),
        "sms:+15550122".into(),
        json!({"name": "Tavi Orrin"}),
    )
}

#[tokio::test]
async fn an_intake_links_nothing_and_proposes_only_the_pairs_it_has_evidence_for() {
    let (db, c) = setup("linking_proposed").await;
    let lines = fs::read_to_string(EXPORT).unwrap().lines().count();
    eq! { keep(&db, EXPORT).trim(), format!("lina-core: read {lines} messages, wrote {lines} rows") };
    let links: i64 = cnt! { c, "memory.person_links" };
    eq! { (links, pairs(&c).await), (0, vec![mira(1), tavi(2)]) };
    let ts = todos(&c).await;
    eq! { (ts.len(), ts[0].0.as_str()), (1, "open") };
    ok! { ts[0].1.contains("1. Mira Solen (talk) / Mira S. (sms): phone +15550111"), "{}", ts[0].1 };
}

#[tokio::test]
async fn the_same_person_links_the_pair_and_a_split_leaves_no_trace_of_the_merge() {
    let (db, c) = setup("linking_same_split").await;
    keep(&db, EXPORT);
    eq! { ans(&db, "1", "same"), "lina-core: pair 1: the same person" };
    let linked: Vec<(String, i64)> = rows! { c, "SELECT a.channel || ':' || a.key, l.person_id FROM memory.person_links l JOIN memory.channel_accounts a USING (account_id) ORDER BY 1" => |r| (r.get(0), r.get(1)) };
    let p = linked[0].1;
    eq! { linked, vec![("sms:+15550111".into(), p), ("talk:t-mira".into(), p)] };
    eq! { db.lina_core(&["roster", "split", "talk", "t-mira"]).trim(), "lina-core: split the account from its person" };
    let r = c.query_one("SELECT (SELECT count(*) FROM memory.person_links), (SELECT array_agg(owner) FROM memory.people)", &[]).await.unwrap();
    eq! { (r.get::<_, i64>(0), r.get::<_, Vec<bool>>(1)), (0, vec![true]) };
    eq! { pairs(&c).await, vec![tavi(2)] };
    ans(&db, "2", "later");
    keep(&db, EXPORT);
    eq! { pairs(&c).await, vec![tavi(1)] };
}

#[tokio::test]
async fn different_people_is_kept_and_the_pair_is_not_proposed_again() {
    let (db, c) = setup("linking_different").await;
    keep(&db, EXPORT);
    eq! { ans(&db, "1", "different"), "lina-core: pair 1: different people" };
    let got: Vec<(String, String, String)> = rows! { c, "SELECT a.channel || ':' || a.key, b.channel || ':' || b.key, r.answer FROM memory.link_answers r JOIN memory.channel_accounts a ON a.account_id = r.account_a JOIN memory.channel_accounts b ON b.account_id = r.account_b" => |r| (r.get(0), r.get(1), r.get(2)) };
    eq! { got, vec![("talk:t-mira".into(), "sms:+15550111".into(), "different".into())] };
    eq! { ans(&db, "2", "later"), "lina-core: pair 2: not now" };
    eq! { todos(&c).await[0].0, "done" };
    keep(&db, EXPORT);
    let ts = todos(&c).await;
    eq! { (ts.len(), ts[1].0.as_str()), (2, "open") };
    ok! { !ts[1].1.contains("Mira"), "{}", ts[1].1 };
    eq! { pairs(&c).await, vec![tavi(1)] };
}

fn phone(f: i32) -> String {
    format!("+155503{f:02}")
}

#[tokio::test]
async fn one_linking_todo_holds_at_most_twenty_pairs_the_most_frequent_first() {
    let (db, c) = setup("linking_twenty").await;
    let export = tmp_dir("linking_twenty").join("linking_twenty.jsonl");
    let mut lines = Vec::new();
    for f in 1..=25 {
        let room = format!("r-friend-{f:02}");
        for m in 0..f {
            lines.push(json!({"channel": "talk", "account": "t-me", "room": room, "id": format!("f{m}"), "sender": format!("t-friend-{f:02}"), "sender_name": format!("Friend {f:02}"), "sender_phone": phone(f), "ts": format!("2026-10-{f:02}T09:{m:02}:00Z"), "text": "Are we still on for Friday?"}));
        }
        lines.push(json!({"channel": "talk", "account": "t-me", "room": room, "id": "reply", "sender": "t-me", "ts": format!("2026-10-{f:02}T10:00:00Z"), "text": "Yes, see you then."}));
        lines.push(json!({"channel": "sms", "account": "+15550300", "room": phone(f), "id": "s1", "sender": phone(f), "sender_phone": phone(f), "ts": format!("2026-10-{f:02}T11:00:00Z"), "text": "Running late."}));
    }
    fs::write(
        &export,
        lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let export = export.to_str().unwrap();
    let twenty: Vec<Pair> = (1..=20)
        .map(|n| {
            let f = 26 - n;
            (
                n,
                format!("talk:t-friend-{f:02}"),
                format!("sms:{}", phone(f)),
                json!({"phone": phone(f)}),
            )
        })
        .collect();
    keep(&db, export);
    eq! { (pairs(&c).await, todos(&c).await.len()), (twenty.clone(), 1) };
    keep(&db, export);
    let ts = todos(&c).await;
    eq! { (pairs(&c).await, ts.len(), ts[0].0.as_str()), (twenty, 1, "open") };
}

fn accounts(rows: &[[&str; 6]]) -> String {
    fn nonempty(v: &str) -> Option<&str> {
        (!v.is_empty()).then_some(v)
    }
    let mut lines = Vec::new();
    for [ch, own, key, ph, mail, name] in rows {
        lines.push(json!({"channel": ch, "account": own, "room": key, "id": "1", "sender": key, "sender_phone": nonempty(ph), "sender_mail": nonempty(mail), "sender_name": nonempty(name), "ts": "2026-10-05T09:00:00Z", "text": "See you at noon."}));
        lines.push(json!({"channel": ch, "account": own, "room": key, "id": "2", "sender": own, "ts": "2026-10-05T09:05:00Z", "text": "I'll be there."}));
    }
    lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn the_answers_to_three_pairs_of_one_person_never_contradict_the_roster() {
    let export = tmp_dir("linking_three").join("linking_three.jsonl");
    #[rustfmt::skip]
    let rows = [["talk", "t-me", "t-ana", "+15550401", "", ""], ["sms", "+15550400", "+15550401", "+15550401", "", ""], ["mail", "me@example.test", "ana@example.test", "+15550401", "", ""]];
    fs::write(&export, accounts(&rows)).unwrap();
    let export = export.to_str().unwrap();
    let people = async |c: &Client| {
        rows! { c, "SELECT count(*) FROM memory.person_links GROUP BY person_id ORDER BY 1" => |r| r.get::<_, i64>(0) }
    };

    let (db, c) = setup("linking_three_same").await;
    keep(&db, export);
    eq! { pairs(&c).await.len(), 3 };
    ans(&db, "1", "same");
    ans(&db, "2", "same");
    eq! { (people(&c).await, pairs(&c).await, todos(&c).await[0].0.as_str()), (vec![3], vec![], "done") };

    let (db, c) = setup("linking_three_apart").await;
    keep(&db, export);
    ans(&db, "1", "different");
    ans(&db, "2", "same");
    let refused = lina_cli(
        &[
            ("LINA_STORE_OWNER_DSN", &db.owner_dsn()),
            ("LINA_STORE_DSN", &db.app_dsn()),
        ],
        &["roster", "answer", "3", "same"],
    );
    eq! { cli_err(&refused).trim(), "lina-core: the pair 3 would put two accounts answered as different people under one person; answer it different or later" };
    eq! { (people(&c).await, pairs(&c).await.len(), todos(&c).await[0].0.as_str()), (vec![2], 1, "open") };
}

#[tokio::test]
async fn a_page_of_a_person_joined_into_another_names_the_kept_person() {
    let export = tmp_dir("linking_joined").join("linking_joined.jsonl");
    #[rustfmt::skip]
    let four = accounts(&[
        ["talk", "t-me", "t-ana", "+15550401", "", "Ana Voss"], ["sms", "+15550400", "+15550401", "+15550401", "", ""],
        ["mail", "me@example.test", "ana@example.test", "", "ana@example.test", "Ana Voss"], ["chat", "c-me", "c-ana", "", "ana@example.test", ""],
    ]);
    fs::write(&export, four).unwrap();
    let (db, c) = setup("linking_joined").await;
    keep(&db, export.to_str().unwrap());
    ans(&db, "1", "same");
    ans(&db, "3", "same");
    let people: Vec<i64> =
        rows! { c, "SELECT person_id FROM memory.people WHERE NOT owner ORDER BY 1" };
    let [kept, joined] = people[..] else {
        panic!("two people before the join, got {people:?}")
    };
    let page = json!([{"slug": "ana-voss", "path": "people/Ana Voss.md", "type": "person", "title": "Ana Voss", "compiled": "A friend from the climbing gym.\n", "sha256": "a1", "person": format!("roster:{joined}"), "lines": []}]);
    let index = async || -> Option<i64> {
        ex! { c, "SELECT memory.index('head', $1)", page };
        q1! { c, "SELECT roster_person FROM memory.pages WHERE slug = 'ana-voss'" }
    };
    eq! { index().await, Some(joined) };
    ans(&db, "2", "same");
    let distinct: Vec<i64> = rows! { c, "SELECT DISTINCT person_id FROM memory.person_links" };
    let after_join: Option<i64> =
        q1! { c, "SELECT roster_person FROM memory.pages WHERE slug = 'ana-voss'" };
    eq! { (distinct, after_join), (vec![kept], Some(kept)) };
    ex! { c, "UPDATE memory.pages SET marked_person = NULL WHERE slug = 'ana-voss'" };
    eq! { index().await, Some(kept) };
}
