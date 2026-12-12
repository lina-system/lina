use std::fs;

use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::{EXPORT, owner, support, tmp_dir};

const MESSAGES: &str = "SELECT m.message_id, own.channel, r.key, m.key, s.key, m.ts::text, m.text, m.attachments
     FROM memory.channel_messages m JOIN memory.channel_rooms r USING (room_id)
     JOIN memory.channel_accounts own ON own.account_id = r.account_id JOIN memory.channel_accounts s ON s.account_id = m.sender ORDER BY m.message_id";
type Message = (i64, String, String, String, String, String, String, Value);

async fn messages(c: &Client) -> Vec<Message> {
    rows! { c, MESSAGES => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5), r.get(6), r.get(7)) }
}
async fn rows(c: &Client, tbl: &str) -> Vec<String> {
    rows! { c, &format!("SELECT to_jsonb(t)::text FROM {tbl} AS t ORDER BY 1") }
}

fn pages(person: Option<&str>) -> Value {
    Value::Array(person.map(|p| json!({
        "slug": "mira-solen", "path": "people/Mira Solen.md", "type": "person", "title": "Mira Solen",
        "compiled": "A friend from the hiking group.\n", "sha256": "a1", "person": p,
        "lines": [{"at": "2026-11-14", "grade": "agent", "text": "Mira leads the weekend hikes.", "ref": null}],
    })).into_iter().collect())
}

async fn carried(c: &Client, slug: &str) -> Option<(Option<i64>, Option<Vec<i64>>)> {
    let sql = "SELECT p.roster_person, (SELECT array_agg(DISTINCT q.roster_person) FROM memory.lines AS l JOIN memory.pages AS q ON q.slug = l.page_slug WHERE l.page_slug = p.slug) FROM memory.pages AS p WHERE p.slug = $1";
    c.query_opt(sql, &[&slug])
        .await
        .unwrap()
        .map(|r| (r.get(0), r.get(1)))
}

#[tokio::test]
async fn an_export_taken_in_twice_stores_each_message_once_and_a_change_updates_its_row() {
    let db = support::database("channel_intake");
    let export = fs::read_to_string(EXPORT).unwrap();
    let lines = export.lines().count();
    let keep = |p: &str| db.lina_core(&["keep", "channels", p]).trim().to_owned();
    eq! { keep(EXPORT), format!("lina-core: read {lines} messages, wrote {lines} rows") };
    let c = owner(&db).await;
    let first = messages(&c).await;
    eq! { first.len(), lines };
    let n: i64 = q1! { c, "SELECT count(DISTINCT a.channel) FROM memory.channel_messages JOIN memory.channel_rooms USING (room_id) JOIN memory.channel_accounts a USING (account_id)" };
    eq! { n, 2 };
    let r = c.query_one("SELECT own.channel, own.key, r.key, s.key, s.name, m.ts = '2026-11-12T19:04:00+09:00', m.text FROM memory.channel_messages m JOIN memory.channel_rooms r USING (room_id) JOIN memory.channel_accounts own ON own.account_id = r.account_id JOIN memory.channel_accounts s ON s.account_id = m.sender WHERE r.key = 'r-mira' AND m.key = 'm1'", &[]).await.unwrap();
    let cols: Vec<&str> = (0..5).map(|i| r.get(i)).collect();
    eq! { cols, ["talk", "t-rin", "r-mira", "t-mira", "Mira Solen"] };
    assert!(r.get::<_, bool>(5));
    eq! { r.get::<_, &str>(6), "이번 주말에 시간 괜찮아?" };
    eq! { keep(EXPORT), format!("lina-core: read {lines} messages, wrote 0 rows") };
    eq! { messages(&c).await, first };

    let changed = tmp_dir("channel_intake_changed").join("changed.jsonl");
    fs::write(
        &changed,
        export.replace("이번 주말에 시간 괜찮아?", "이번 주 일요일은 어때?"),
    )
    .unwrap();
    eq! { keep(changed.to_str().unwrap()), format!("lina-core: read {lines} messages, wrote 1 rows") };
    let after = messages(&c).await;
    let (b, n) = (
        first.iter().find(|m| m.3 == "m1").unwrap(),
        after.iter().find(|m| m.3 == "m1").unwrap(),
    );
    eq! { (after.len(), n.0, n.6.as_str()), (lines, b.0, "이번 주 일요일은 어때?") };
    let att: Vec<_> = after.iter().filter(|m| m.7 != json!([])).collect();
    eq! { (att.len(), &att[0].7), (1, &json!([{"name": "trail-map.pdf", "kind": "file"}])) };
    let r = c.query_one("SELECT (SELECT count(*) FROM memory.person_links), (SELECT array_agg(owner) FROM memory.people)", &[]).await.unwrap();
    eq! { (r.get::<_, i64>(0), r.get::<_, Vec<bool>>(1)), (0, vec![true]) };
}

#[tokio::test]
async fn a_page_and_its_line_carry_the_roster_id_and_a_gone_page_leaves_the_roster_as_it_was() {
    let db = support::database("channel_roster_page");
    db.lina_core(&["keep", "channels", EXPORT]);
    let c = owner(&db).await;
    let mira: i64 =
        q1! { c, "INSERT INTO memory.people (name) VALUES ('Mira Solen') RETURNING person_id" };
    ex! { c, "INSERT INTO memory.person_links (account_id, person_id) SELECT account_id, $1 FROM memory.channel_accounts WHERE channel = 'talk' AND key = 't-mira'", mira };
    let before = (
        rows(&c, "memory.people").await,
        rows(&c, "memory.person_links").await,
    );
    ex! { c, "SELECT memory.index('head', $1)", pages(Some(&format!("roster:{mira}"))) };
    ex! { c, "SELECT memory.page_of('person:owner', false)" };
    eq! { carried(&c, "mira-solen").await, Some((Some(mira), Some(vec![mira]))) };
    let own: i64 = q1! { c, "SELECT person_id FROM memory.people WHERE owner" };
    eq! { carried(&c, "person:owner").await, Some((Some(own), None)) };
    ex! { c, "SELECT memory.index('head', $1)", pages(None) };
    eq! { carried(&c, "mira-solen").await, None };
    eq! { cnt! { c, "memory.lines WHERE page_slug = 'mira-solen'" }, 0i64 };
    eq! { (rows(&c, "memory.people").await, rows(&c, "memory.person_links").await), before };
}

#[tokio::test]
async fn a_left_out_room_forgets_its_messages_and_their_lines_and_stores_nothing_at_the_next_intake()
 {
    let db = support::database("channel_left_out");
    let lines = fs::read_to_string(EXPORT).unwrap().lines().count();
    db.lina_core(&["keep", "channels", EXPORT]);
    let c = owner(&db).await;
    let in_notice = |m: &&Message| m.1 == "talk" && m.2 == "r-notice";
    let before = messages(&c).await;
    let notice = before.iter().find(in_notice).unwrap().0;
    let line: Option<i64> = q1! { c, "SELECT memory.add_channel_line(NULL, 'Front Desk', '2026-11-18', 'The water is off on Tuesday morning.', $1)", notice };
    assert!(line.is_some());
    db.lina_core(&["keep", "channels", "leave-out", "talk", "t-rin", "r-notice"]);
    let after = messages(&c).await;
    assert!(!after.iter().any(|m| in_notice(&m)));
    let kept: Vec<Message> = before.iter().filter(|m| !in_notice(m)).cloned().collect();
    eq! { (after, cnt! { c, "memory.lines" }), (kept.clone(), 0i64) };
    let accounts = rows(&c, "memory.channel_accounts").await;
    eq! { db.lina_core(&["keep", "channels", EXPORT]).trim(), format!("lina-core: read {lines} messages, wrote 0 rows") };
    eq! { (messages(&c).await, rows(&c, "memory.channel_accounts").await), (kept, accounts) };
}
