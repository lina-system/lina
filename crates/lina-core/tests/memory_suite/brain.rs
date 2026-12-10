use std::fs;
use std::path::PathBuf;

use lina_core::brain;
use lina_core::forge::Git;
use lina_core::store::{Store, StoreError, Transaction};
use tokio_postgres::Client;
use tokio_postgres::types::FromSql;

use crate::{db_init, git_cfg, owner, store, support, tmp_dir};

#[derive(Debug, PartialEq)]
struct Seen(i32, Vec<String>, Vec<String>, Vec<i64>, Vec<i64>);

async fn sorted<T: for<'a> FromSql<'a> + Ord>(
    tx: &Transaction<'_>,
    sql: &str,
) -> Result<Vec<T>, StoreError> {
    let mut v: Vec<T> = trows! { tx, sql };
    v.sort();
    Ok(v)
}

async fn seen(s: &Store, a: &str) -> Seen {
    sc! { s, a, |tx| Ok(Seen(
        tx.query_one("SELECT pg_backend_pid()", &[]).await?.get(0),
        sorted(tx, "SELECT ref FROM memory.search(ARRAY['복숭아', 'owner'], NULL, NULL, 50)").await?,
        sorted(tx, "SELECT slug FROM brain.pages").await?,
        sorted(tx, "SELECT line_id FROM brain.lines").await?,
        sorted(tx, "SELECT line_id FROM brain.line_sources").await?,
    )) }
}

async fn insert_peach(c: &Client, text: &str) {
    ex! { c, "INSERT INTO memory.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES ('a:peach', 'agent', 'a', 'user', 'owner', 'agent', $1, 'x', now())", text };
}

#[tokio::test]
async fn on_one_connection_an_agent_reads_the_shared_page_and_line_and_nothing_of_another_agents_private_ones()
 {
    let db = db_init("brain_private", &["a", "b"]);
    insert_peach(&owner(&db).await, "복숭아를 좋아해").await;
    let s = store(&db, 1).await;
    let (backend, sh, pr) = sc! { &s, "a", |tx| {
        let mut ls = Vec::new();
        for (p, t) in [(false, "복숭아를 좋아한다"), (true, "우리는 복숭아 농장에 갔다")] {
            ls.push(tx.query_one("SELECT brain.add_line(brain.person_page('owner', $1), NULL, current_date, $2, ARRAY(SELECT message_id FROM memory.messages WHERE uid = 'a:peach'))", &[&p, &t]).await?.get(0));
        }
        Ok((tx.query_one("SELECT pg_backend_pid()", &[]).await?.get(0), ls[0], ls[1]))
    } };
    eq! { seen(&s, "b").await, Seen(backend, vec![format!("line:{sh}"), "page:person:owner".into()], vec!["person:owner".into()], vec![sh], vec![sh]) };
    eq! { seen(&s, "a").await, Seen(backend, vec![format!("line:{sh}"), format!("line:{pr}"), "msg:a:peach".into(), "page:person:owner".into(), "page:person:owner@a".into()], vec!["person:owner".into(), "person:owner@a".into()], vec![sh, pr], vec![sh, pr]) };
}

const ROLLBACK: &str = "DROP FUNCTION brain.person_page(text, boolean), brain.add_line(text, text, date, text, bigint[], bigint[], text), brain.index(text, jsonb);
    DROP TABLE brain.line_sources, brain.lines; DROP FUNCTION brain.line_sources_drop_line(); DROP INDEX brain.pages_grams;
    DELETE FROM brain.pages WHERE root_id IS NULL;
    ALTER TABLE brain.pages NO FORCE ROW LEVEL SECURITY, DISABLE ROW LEVEL SECURITY, DROP COLUMN agent_id CASCADE, DROP COLUMN person, DROP COLUMN compiled_at, ALTER COLUMN page_id DROP DEFAULT, ALTER COLUMN root_id SET NOT NULL, ALTER COLUMN path SET NOT NULL, ALTER COLUMN content_sha256 SET NOT NULL;
    DROP SEQUENCE brain.page_ids; DELETE FROM memory.refine_marks WHERE refiner = 'index';";
const SUMMARIES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0068_memory_summaries.sql"
));
const LINES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0077_brain_lines.sql"
));

#[tokio::test]
async fn the_reshape_moves_the_timeline_into_lines_and_gives_a_line_citing_a_stored_message_its_source()
 {
    let db = support::database("brain_reshape");
    let o = owner(&db).await;
    batch! { o, "DROP FUNCTION memory.search(text[], vector, text, integer), brain.similar_line(text, text, text, bigint); DROP TABLE brain.line_events, brain.line_channel_sources; DROP TRIGGER pages_roster_person ON brain.pages" };
    batch! { o, &SUMMARIES[SUMMARIES.find("CREATE OR REPLACE FUNCTION memory.search").unwrap()..] };
    batch! { o, ROLLBACK };
    insert_peach(&o, "복숭아를 좋아해").await;
    batch! { o, "WITH root AS (INSERT INTO brain.roots (path, mapping) VALUES ('wiki', '{}') RETURNING root_id),
         page AS (INSERT INTO brain.pages (slug, page_id, root_id, path, type, title, compiled_truth, content_sha256)
                  SELECT 'peach', 7, root_id, 'peach.md', 'concept', 'Peach', 'A fruit.', 'x' FROM root RETURNING root_id)
         INSERT INTO brain.timeline (page_slug, root_id, path, line, entry_date, grade, source_ref, text)
         SELECT 'peach', root_id, 'peach.md', e.line, e.at::date, e.grade, e.ref, e.text FROM page,
         (VALUES (8, '2026-01-02', 'owner', 'msg:a:peach', 'likes peaches'), (9, '2026-01-03', 'agent', 'page:plum', 'saw a plum'), (10, NULL, 'external', NULL, 'heard of a farm')) AS e (line, at, grade, ref, text);" };
    batch! { o, LINES };
    let today: String = q1! { o, "SELECT current_date::text" };
    let lines: Vec<(String, String, String, bool)> = rows! { o, "SELECT text, grade, at::text, in_file FROM brain.lines WHERE page_slug = 'peach' ORDER BY at" => |r| (r.get(0), r.get(1), r.get(2), r.get(3)) };
    let row = |t: &str, g: &str, a: &str| (t.to_owned(), g.to_owned(), a.to_owned(), true);
    eq! { lines, [row("likes peaches", "owner", "2026-01-02"), row("saw a plum", "agent", "2026-01-03"), row("heard of a farm", "external", &today)] };
    let srcs: Vec<(String, String)> = rows! { o, "SELECT l.text, m.uid FROM brain.line_sources JOIN brain.lines AS l USING (line_id) JOIN memory.messages AS m USING (message_id)" => |r| (r.get(0), r.get(1)) };
    eq! { srcs, [("likes peaches".into(), "a:peach".into())] };
}

const FARMER: &str = "---\ntype: person\ntitle: 복숭아 농부\n---\nA farmer who grows peaches.\n\n---\n\n## Timeline\n\n- 2026-01-02 | agent | msg:a:peach | 복숭아를 키운다\n- 2026-01-03 | external | | 농장은 남쪽에 있다\n- 2026-01-04 무릎을 다쳤다\n- 2026-01-05 | agent | msg:a:plum | 자두도 판다\n";
const EDITED: &str = "---\ntype: person\ntitle: 복숭아 농부\n---\nA farmer who grows peaches.\n\n---\n\n## Timeline\n\n- 2026-01-02 복숭아와 자두를 키운다\n- 2026-01-03 | external | | 농장은 남쪽에 있다\n- 2026-01-06 자두도 판다\n";

struct Repo(PathBuf, Git, Store);
impl Repo {
    async fn new(db: &support::Database, name: &str) -> Self {
        let root = tmp_dir(name);
        let work = root.join("work");
        fs::create_dir_all(&work).unwrap();
        git_cfg(
            &root,
            &[],
            &[
                "init",
                "--quiet",
                "--bare",
                "--initial-branch=main",
                "brain.git",
            ],
        );
        git_cfg(&work, &[], &["init", "--quiet", "--initial-branch=main"]);
        Self(
            work,
            Git::new(&format!("file://{}/{{repo}}.git", root.display()), &root),
            store(db, 1).await,
        )
    }
    fn commit(&self, pages: &[(&str, &str)]) {
        for (path, page) in pages {
            let p = self.0.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, page).unwrap();
        }
        for a in [
            &["add", "-A"][..],
            &["commit", "--quiet", "-m", "edit"],
            &["push", "--quiet", "../brain.git", "main"],
        ] {
            git_cfg(&self.0, &[], a);
        }
    }
    async fn sync(&self) {
        brain::sync(&self.2, &self.1).await.unwrap();
    }
    async fn indexed(
        &self,
    ) -> (
        Vec<(String, String, String, String, String)>,
        Vec<(i64, String, String, String)>,
    ) {
        self.sync().await;
        sc! { &self.2, "a", |tx| Ok((trows! { tx, "SELECT slug, path, type, title, compiled_truth FROM brain.pages WHERE path IS NOT NULL" => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)) }, trows! { tx, "SELECT line_id, at::text, grade, text FROM brain.lines WHERE page_slug = '복숭아-농부' ORDER BY line_id" => |r| (r.get(0), r.get(1), r.get(2), r.get(3)) })) }
    }
    async fn synced(&self, o: &Client) -> Vec<(String, String, String)> {
        self.sync().await;
        rows! { o, "SELECT path, title, compiled_at::text FROM brain.pages ORDER BY slug" => |r| (r.get(0), r.get(1), r.get(2)) }
    }
    async fn sources(&self) -> Vec<(i64, String, String)> {
        self.sync().await;
        sc! { &self.2, "a", |tx| Ok(trows! { tx, "SELECT line_id, l.text, m.uid FROM brain.line_sources JOIN brain.lines AS l USING (line_id) JOIN memory.messages AS m USING (message_id)" => |r| (r.get(0), r.get(1), r.get(2)) }) }
    }
    async fn marks(&self) -> Vec<(String, String)> {
        self.sync().await;
        sc! { &self.2, "a", |tx| Ok(trows! { tx, "SELECT path, coalesce(marked_person, '') FROM brain.pages WHERE path IS NOT NULL ORDER BY path" => |r| (r.get(0), r.get(1)) }) }
    }
}

#[tokio::test]
async fn the_index_follows_the_page_file_and_a_line_keeps_its_row_while_its_text_stays() {
    let db = db_init("brain_index", &["a"]);
    let r = Repo::new(&db, "brain-index").await;
    r.commit(&[("사람/복숭아 농부.md", FARMER)]);
    let (pages, lines) = r.indexed().await;
    eq! { pages, [("복숭아-농부".into(), "사람/복숭아 농부.md".into(), "person".into(), "복숭아 농부".into(), "A farmer who grows peaches.\n\n".into())] };
    let ln = |a: &str, g: &str, t: &str| (a.to_owned(), g.to_owned(), t.to_owned());
    let un = |ls: &[(i64, String, String, String)]| {
        ls.iter()
            .map(|(_, a, g, t)| (a.clone(), g.clone(), t.clone()))
            .collect::<Vec<_>>()
    };
    eq! { un(&lines), [ln("2026-01-02", "agent", "복숭아를 키운다"), ln("2026-01-03", "external", "농장은 남쪽에 있다"), ln("2026-01-04", "owner", "무릎을 다쳤다"), ln("2026-01-05", "agent", "자두도 판다")] };
    let (kept, retagged) = (lines[1].0, lines[3].0);
    r.commit(&[("사람/복숭아 농부.md", EDITED)]);
    let (_, edited) = r.indexed().await;
    eq! { un(&edited), [ln("2026-01-03", "external", "농장은 남쪽에 있다"), ln("2026-01-06", "owner", "자두도 판다"), ln("2026-01-02", "owner", "복숭아와 자두를 키운다")] };
    eq! { (edited[0].0, edited[1].0), (kept, retagged) };
}

#[tokio::test]
async fn a_page_whose_file_is_removed_leaves_the_index_with_its_lines() {
    let db = db_init("brain_index_gone", &["a"]);
    let r = Repo::new(&db, "brain-index-gone").await;
    r.commit(&[
        ("사람/복숭아 농부.md", FARMER),
        ("note.md", "---\ntype: concept\ntitle: Note\n---\nA note.\n"),
    ]);
    let (pages, lines) = r.indexed().await;
    eq! { (pages.len(), lines.len()), (2, 4) };
    fs::remove_file(r.0.join("사람/복숭아 농부.md")).unwrap();
    r.commit(&[]);
    let (pages, lines) = r.indexed().await;
    eq! { (pages.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), lines.len()), (vec!["note"], 0) };
}

#[tokio::test]
async fn a_page_file_that_moves_or_changes_the_case_of_its_name_updates_path_and_title_and_keeps_compiled_at()
 {
    let db = support::database("brain_moved");
    let (o, r) = (owner(&db).await, Repo::new(&db, "brain-moved").await);
    let pg = |p: &str, t: &str, c: &str| (p.to_owned(), t.to_owned(), c.to_owned());
    r.commit(&[
        ("fruit/Peach.md", "A fruit.\n"),
        ("plum.md", "Another fruit.\n"),
    ]);
    let first = r.synced(&o).await;
    let (peach, plum) = (&first[0].2, pg("plum.md", "plum", &first[1].2));
    eq! { first, [pg("fruit/Peach.md", "Peach", peach), plum.clone()] };
    for (from, to, p, t) in [
        ("fruit", "farm", "farm/Peach.md", "Peach"),
        ("farm/Peach.md", "farm/peach.md", "farm/peach.md", "peach"),
    ] {
        git_cfg(&r.0, &[], &["mv", from, to]);
        r.commit(&[]);
        eq! { r.synced(&o).await, [pg(p, t, peach), plum.clone()] };
    }
    r.commit(&[("farm/peach.md", "A sweet fruit.\n")]);
    let last = r.synced(&o).await;
    ok! { last[0].2 > *peach && last[1] == plum, "{last:?}" };
}

#[tokio::test]
async fn a_line_whose_tag_names_a_stored_message_has_it_as_its_source() {
    let db = db_init("brain_sources", &["a"]);
    insert_peach(&owner(&db).await, "복숭아를 키워").await;
    let r = Repo::new(&db, "brain-sources").await;
    r.commit(&[("사람/복숭아 농부.md", FARMER)]);
    let first = r.sources().await;
    let cited: Vec<_> = first
        .iter()
        .map(|(_, t, u)| (t.as_str(), u.as_str()))
        .collect();
    eq! { cited, [("복숭아를 키운다", "a:peach")] };
    r.commit(&[(
        "사람/복숭아 농부.md",
        &FARMER.replace("무릎을 다쳤다", "손목을 다쳤다"),
    )]);
    eq! { r.sources().await, first };
}

#[tokio::test]
async fn a_page_file_marked_for_a_person_is_found_by_that_person_and_a_cleared_or_removed_file_is_not()
 {
    let db = db_init("brain_marked", &["a"]);
    let r = Repo::new(&db, "brain-marked").await;
    let row = |p: &str, per: &str| (p.to_owned(), per.to_owned());
    let marked = "---\ntype: person\ntitle: Owner\nperson: owner\n---\nThe owner.\n";
    let cleared = "---\ntype: person\ntitle: Owner\n---\nThe owner.\n";
    let unmarked = "---\ntype: concept\ntitle: Note\n---\nA note.\n";
    r.commit(&[
        ("also.md", marked),
        ("owner.md", marked),
        ("note.md", unmarked),
    ]);
    eq! { r.marks().await, [row("also.md", "owner"), row("note.md", ""), row("owner.md", "owner")] };
    r.commit(&[("owner.md", cleared)]);
    eq! { r.marks().await, [row("also.md", "owner"), row("note.md", ""), row("owner.md", "")] };
    fs::remove_file(r.0.join("also.md")).unwrap();
    r.commit(&[]);
    eq! { r.marks().await, [row("note.md", ""), row("owner.md", "")] };
}
