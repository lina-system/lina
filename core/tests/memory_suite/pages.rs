use std::fs;
use std::path::PathBuf;

use lina_core::forge::Git;
use lina_core::memory::pages;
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
        sorted(tx, "SELECT slug FROM memory.pages").await?,
        sorted(tx, "SELECT line_id FROM memory.lines").await?,
        sorted(tx, "SELECT line_id FROM memory.line_sources").await?,
    )) }
}

async fn insert_peach(c: &Client, text: &str) {
    ex! { c, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES ('a:peach', 'agent', 'a', 'user', 'owner', 'agent', $1, 'x', now())", text };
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
            ls.push(tx.query_one("SELECT memory.add_line(memory.page_of('person:owner', $1), NULL, current_date, $2, ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:peach'))", &[&p, &t]).await?.get(0));
        }
        Ok((tx.query_one("SELECT pg_backend_pid()", &[]).await?.get(0), ls[0], ls[1]))
    } };
    eq! { seen(&s, "b").await, Seen(backend, vec![format!("line:{sh}"), "page:person:owner".into()], vec!["person:owner".into()], vec![sh], vec![sh]) };
    eq! { seen(&s, "a").await, Seen(backend, vec![format!("line:{sh}"), format!("line:{pr}"), "msg:a:peach".into(), "page:person:owner".into(), "page:person:owner@a".into()], vec!["person:owner".into(), "person:owner@a".into()], vec![sh, pr], vec![sh, pr]) };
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
        pages::sync(&self.2, &self.1).await.unwrap();
    }
    async fn indexed(
        &self,
    ) -> (
        Vec<(String, String, String, String, String)>,
        Vec<(i64, String, String, String)>,
    ) {
        self.sync().await;
        sc! { &self.2, "a", |tx| Ok((trows! { tx, "SELECT slug, path, type, title, compiled_truth FROM memory.pages WHERE path IS NOT NULL" => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)) }, trows! { tx, "SELECT line_id, at::text, grade, text FROM memory.lines WHERE page_slug = '복숭아-농부' ORDER BY line_id" => |r| (r.get(0), r.get(1), r.get(2), r.get(3)) })) }
    }
    async fn synced(&self, o: &Client) -> Vec<(String, String, String)> {
        self.sync().await;
        rows! { o, "SELECT path, title, compiled_at::text FROM memory.pages ORDER BY slug" => |r| (r.get(0), r.get(1), r.get(2)) }
    }
    async fn sources(&self) -> Vec<(i64, String, String)> {
        self.sync().await;
        sc! { &self.2, "a", |tx| Ok(trows! { tx, "SELECT line_id, l.text, m.uid FROM memory.line_sources JOIN memory.lines AS l USING (line_id) JOIN talk.messages AS m USING (message_id)" => |r| (r.get(0), r.get(1), r.get(2)) }) }
    }
    async fn marks(&self) -> Vec<(String, String)> {
        self.sync().await;
        sc! { &self.2, "a", |tx| Ok(trows! { tx, "SELECT path, coalesce(marked_person, '') FROM memory.pages WHERE path IS NOT NULL ORDER BY path" => |r| (r.get(0), r.get(1)) }) }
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

#[tokio::test]
async fn append_area_line_creates_indexes_deduplicates_and_refuses_mismatched_owner_files() {
    use lina_core::forge::Forge as _;
    use sha2::{Digest as _, Sha256};

    let db = db_init("area_page_store", &["a"]);
    insert_peach(&owner(&db).await, "The only output format is PDF.").await;
    let root = tmp_dir("area-page-store");
    let forge = Git::new(&format!("file://{}/{{repo}}.git", root.display()), &root);
    let s = store(&db, 1).await;
    let expected_path = format!(
        "areas/area-{}.md",
        base16ct::lower::encode_string(&Sha256::digest(b"Print"))
    );

    let first = pages::append_area_line(
        &s,
        &forge,
        "Print",
        "2026-12-21",
        "a:peach",
        "The only output format is PDF.",
    )
    .await
    .unwrap();
    assert!(!first.already_recorded);
    eq! { first.path, expected_path };

    let indexed: Vec<(String, String, String, String, String, String)> = sc! { &s, "a", |tx| {
        Ok(trows! { tx, "SELECT p.path, p.type, p.title, l.grade, l.text, m.uid
            FROM memory.pages p
            JOIN memory.lines l ON l.page_slug = p.slug AND l.in_file
            JOIN memory.line_sources ls ON ls.line_id = l.line_id
            JOIN talk.messages m ON m.message_id = ls.message_id"
            => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5)) })
    } };
    eq! {
        indexed,
        [(
            expected_path.clone(),
            "concept".into(),
            "Print".into(),
            "owner".into(),
            "The only output format is PDF.".into(),
            "a:peach".into(),
        )]
    };

    let head_before = forge.head("brain").await.unwrap();
    let again = pages::append_area_line(
        &s,
        &forge,
        "Print",
        "2026-12-21",
        "a:peach",
        "The only output format is PDF.",
    )
    .await
    .unwrap();
    assert!(again.already_recorded);
    eq! { forge.head("brain").await.unwrap(), head_before };

    let other_path = format!(
        "areas/area-{}.md",
        base16ct::lower::encode_string(&Sha256::digest(b"Other"))
    );
    let owned = b"---\ntype: project\ntitle: Other\n---\nOwner text.\n".to_vec();
    forge
        .commit(
            "brain",
            lina_core::forge::Change::Write(&[(other_path.clone(), owned.clone())]),
            &lina_core::forge::Author {
                name: "Owner".into(),
                email: "owner@example.invalid".into(),
            },
            "Owner page",
        )
        .await
        .unwrap();
    let err = pages::append_area_line(
        &s,
        &forge,
        "Other",
        "2026-12-21",
        "a:peach",
        "The only output format is PDF.",
    )
    .await;
    assert!(matches!(err, Err(pages::AreaPageError::Mismatch(_))));
    eq! { forge.read("brain", None, &other_path).await.unwrap(), owned };
}
