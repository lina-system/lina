//! The brain's lines and its private and shared pages (lina#1032), at the store: an agent reads the shared pages and
//! lines and its own private ones, never another agent's, and the reshape moves the timeline rows into lines. The index
//! follows the page files of the brain repository: a line keeps its row while its text stays in the file.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use lina_core::brain;
use lina_core::forge::Git;
use lina_core::store::{AgentId, Store, StoreError, Transaction};
use support::Database;
use tokio_postgres::types::FromSql;
use tokio_postgres::{Client, NoTls};

/// A connection as the store's owner, which row-level security does not limit.
async fn owner(database: &Database) -> Client {
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
}

/// What one agent reads of the brain: its search for the person and the peach, and what `open` reads, the rows of
/// the three tables. Sorted, so the order of the rows does not matter.
#[derive(Debug, PartialEq)]
struct Seen {
    backend: i32,
    found: Vec<String>,
    pages: Vec<String>,
    lines: Vec<i64>,
    sources: Vec<i64>,
}

/// The first column of what `sql` returns, sorted.
async fn sorted<T: for<'a> FromSql<'a> + Ord>(
    transaction: &Transaction<'_>,
    sql: &str,
) -> Result<Vec<T>, StoreError> {
    let mut values: Vec<T> = transaction
        .query(sql, &[])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    values.sort();
    Ok(values)
}

async fn seen(store: &Store, agent: &AgentId) -> Seen {
    store
        .scoped(agent, async |transaction| {
            Ok(Seen {
                backend: transaction
                    .query_one("SELECT pg_backend_pid()", &[])
                    .await?
                    .get(0),
                found: sorted(
                    transaction,
                    "SELECT ref FROM memory.search(ARRAY['복숭아', 'owner'], NULL, NULL, 50)",
                )
                .await?,
                pages: sorted(transaction, "SELECT slug FROM brain.pages").await?,
                lines: sorted(transaction, "SELECT line_id FROM brain.lines").await?,
                sources: sorted(transaction, "SELECT line_id FROM brain.line_sources").await?,
            })
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn on_one_connection_an_agent_reads_the_shared_page_and_line_and_nothing_of_another_agents_private_ones()
 {
    let database = support::database("brain_private");
    for agent in ["a", "b"] {
        database.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    owner(&database)
        .await
        .execute(
            "INSERT INTO memory.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts)
             VALUES ('a:peach', 'agent', 'a', 'user', 'owner', 'agent', '복숭아를 좋아해', 'x', now())",
            &[],
        )
        .await
        .unwrap();
    // One connection, so every scope below runs on the same backend process.
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let (a, b) = (AgentId::new("a"), AgentId::new("b"));

    let (backend, shared, private) = store
        .scoped(&a, async |transaction| {
            let mut lines = Vec::new();
            for (private, text) in [(false, "복숭아를 좋아한다"), (true, "우리는 복숭아 농장에 갔다")] {
                let line: i64 = transaction
                    .query_one(
                        "SELECT brain.add_line(brain.person_page('owner', $1), NULL, current_date, $2,
                                               ARRAY(SELECT message_id FROM memory.messages WHERE uid = 'a:peach'))",
                        &[&private, &text],
                    )
                    .await?
                    .get(0);
                lines.push(line);
            }
            let backend: i32 = transaction
                .query_one("SELECT pg_backend_pid()", &[])
                .await?
                .get(0);
            Ok((backend, lines[0], lines[1]))
        })
        .await
        .unwrap();

    assert_eq!(
        seen(&store, &b).await,
        Seen {
            backend,
            found: vec![format!("line:{shared}"), "page:person:owner".to_owned()],
            pages: vec!["person:owner".to_owned()],
            lines: vec![shared],
            sources: vec![shared],
        }
    );
    assert_eq!(
        seen(&store, &a).await,
        Seen {
            backend,
            found: vec![
                format!("line:{shared}"),
                format!("line:{private}"),
                "msg:a:peach".to_owned(),
                "page:person:owner".to_owned(),
                "page:person:owner@a".to_owned(),
            ],
            pages: vec!["person:owner".to_owned(), "person:owner@a".to_owned()],
            lines: vec![shared, private],
            sources: vec![shared, private],
        }
    );
}

/// The Rollback of 0077_brain_lines.sql, after memory.search is as in 0068 again.
const ROLLBACK: &str = "DROP FUNCTION brain.person_page(text, boolean), brain.add_line(text, text, date, text, bigint[], bigint[], text),
        brain.index(text, jsonb);
    DROP TABLE brain.line_sources, brain.lines;
    DROP FUNCTION brain.line_sources_drop_line();
    DROP INDEX brain.pages_grams;
    DELETE FROM brain.pages WHERE root_id IS NULL;
    ALTER TABLE brain.pages NO FORCE ROW LEVEL SECURITY, DISABLE ROW LEVEL SECURITY, DROP COLUMN agent_id CASCADE,
        DROP COLUMN person, DROP COLUMN compiled_at, ALTER COLUMN page_id DROP DEFAULT,
        ALTER COLUMN root_id SET NOT NULL, ALTER COLUMN path SET NOT NULL, ALTER COLUMN content_sha256 SET NOT NULL;
    DROP SEQUENCE brain.page_ids;
    DELETE FROM memory.refine_marks WHERE refiner = 'index';";

/// The migration whose memory.search the Rollback recreates first.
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
    let database = support::database("brain_reshape");
    let owner = owner(&database).await;
    // The newest memory.search and brain.similar_line read brain.lines, the channel sources (0172) and the line events
    // (0181) point at it and the roster trigger (0172) reads brain.pages.person, so they go before the table and the
    // column do.
    owner
        .batch_execute(
            "DROP FUNCTION memory.search(text[], vector, text, integer), brain.similar_line(text, text, text, bigint);
             DROP TABLE brain.line_events, brain.line_channel_sources;
             DROP TRIGGER pages_roster_person ON brain.pages",
        )
        .await
        .unwrap();
    let search = &SUMMARIES[SUMMARIES
        .find("CREATE OR REPLACE FUNCTION memory.search")
        .unwrap()..];
    owner.batch_execute(search).await.unwrap();
    owner.batch_execute(ROLLBACK).await.unwrap();
    owner
        .batch_execute(
            "INSERT INTO memory.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts)
                VALUES ('a:peach', 'agent', 'a', 'user', 'owner', 'agent', '복숭아를 좋아해', 'x', now());
            WITH root AS (INSERT INTO brain.roots (path, mapping) VALUES ('wiki', '{}') RETURNING root_id),
            page AS (
                INSERT INTO brain.pages (slug, page_id, root_id, path, type, title, compiled_truth, content_sha256)
                SELECT 'peach', 7, root_id, 'peach.md', 'concept', 'Peach', 'A fruit.', 'x' FROM root
                RETURNING root_id)
            INSERT INTO brain.timeline (page_slug, root_id, path, line, entry_date, grade, source_ref, text)
            SELECT 'peach', root_id, 'peach.md', entry.line, entry.at::date, entry.grade, entry.ref, entry.text
            FROM page, (VALUES (8, '2026-01-02', 'owner', 'msg:a:peach', 'likes peaches'),
                               (9, '2026-01-03', 'agent', 'page:plum', 'saw a plum'),
                               (10, NULL, 'external', NULL, 'heard of a farm'))
                AS entry (line, at, grade, ref, text);",
        )
        .await
        .unwrap();

    // Not through `lina-core migrate`, which refuses a file below the highest applied one.
    owner.batch_execute(LINES).await.unwrap();

    let today: String = owner
        .query_one("SELECT current_date::text", &[])
        .await
        .unwrap()
        .get(0);
    let lines: Vec<(String, String, String, bool)> = owner
        .query(
            "SELECT text, grade, at::text, in_file FROM brain.lines WHERE page_slug = 'peach' ORDER BY at",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .collect();
    let line = |text: &str, grade: &str, at: &str| {
        (text.to_owned(), grade.to_owned(), at.to_owned(), true)
    };
    assert_eq!(
        lines,
        [
            line("likes peaches", "owner", "2026-01-02"),
            line("saw a plum", "agent", "2026-01-03"),
            line("heard of a farm", "external", &today),
        ]
    );
    let sourced: Vec<(String, String)> = owner
        .query(
            "SELECT l.text, m.uid FROM brain.line_sources AS s
             JOIN brain.lines AS l USING (line_id) JOIN memory.messages AS m USING (message_id)",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(
        sourced,
        [("likes peaches".to_owned(), "a:peach".to_owned())]
    );
}

/// Git's identity and an empty config, so the machine's git config plays no part.
const GIT: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "Owner"),
    ("GIT_AUTHOR_EMAIL", "owner@example.invalid"),
    ("GIT_COMMITTER_NAME", "Owner"),
    ("GIT_COMMITTER_EMAIL", "owner@example.invalid"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
];

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .envs(GIT)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

/// The page file as the person keeps it: a frontmatter, compiled text and a timeline of two lines the brain tagged
/// `agent`, one tagged `external` and one the person wrote by hand.
const FARMER: &str = "---
type: person
title: 복숭아 농부
---
A farmer who grows peaches.

---

## Timeline

- 2026-01-02 | agent | msg:a:peach | 복숭아를 키운다
- 2026-01-03 | external | | 농장은 남쪽에 있다
- 2026-01-04 무릎을 다쳤다
- 2026-01-05 | agent | msg:a:plum | 자두도 판다
";

/// The same page after the person edited the first `agent` line by hand, removed their own line, and took the tag
/// off the other `agent` line and corrected its date.
const EDITED: &str = "---
type: person
title: 복숭아 농부
---
A farmer who grows peaches.

---

## Timeline

- 2026-01-02 복숭아와 자두를 키운다
- 2026-01-03 | external | | 농장은 남쪽에 있다
- 2026-01-06 자두도 판다
";

/// An empty brain repository: the work tree its page files are written in, and the forge that serves it.
fn repository(name: &str) -> (PathBuf, Git) {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&root);
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    git(
        &root,
        &[
            "init",
            "--quiet",
            "--bare",
            "--initial-branch=main",
            "brain.git",
        ],
    );
    git(&work, &["init", "--quiet", "--initial-branch=main"]);
    let forge = Git::new(&format!("file://{}/{{repo}}.git", root.display()), &root);
    (work, forge)
}

/// Writes the page files, each a path and its text, in `work` and pushes the work tree to the brain repository in one
/// commit.
fn commit(work: &Path, pages: &[(&str, &str)]) {
    for (path, page) in pages {
        let path = work.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, page).unwrap();
    }
    git(work, &["add", "-A"]);
    git(work, &["commit", "--quiet", "-m", "edit"]);
    git(work, &["push", "--quiet", "../brain.git", "main"]);
}

/// The file page and its lines (id, date, grade, text) in the order they were made, read by an agent through the app.
async fn indexed(
    store: &Store,
    agent: &AgentId,
) -> (
    Vec<(String, String, String, String, String)>,
    Vec<(i64, String, String, String)>,
) {
    store
        .scoped(agent, async |transaction| {
            let pages = transaction
                .query(
                    "SELECT slug, path, type, title, compiled_truth FROM brain.pages WHERE path IS NOT NULL",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4)))
                .collect();
            let lines = transaction
                .query(
                    "SELECT line_id, at::text, grade, text FROM brain.lines WHERE page_slug = '복숭아-농부'
                     ORDER BY line_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
                .collect();
            Ok((pages, lines))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn the_index_follows_the_page_file_and_a_line_keeps_its_row_while_its_text_stays() {
    let database = support::database("brain_index");
    database.lina_core(&["agent", "set", "a", "--model", "test-model"]);
    let (work, forge) = repository("brain-index");
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let a = AgentId::new("a");

    commit(&work, &[("사람/복숭아 농부.md", FARMER)]);
    brain::sync(&store, &forge).await.unwrap();
    let (pages, lines) = indexed(&store, &a).await;
    assert_eq!(
        pages,
        [(
            "복숭아-농부".to_owned(),
            "사람/복숭아 농부.md".to_owned(),
            "person".to_owned(),
            "복숭아 농부".to_owned(),
            "A farmer who grows peaches.\n\n".to_owned(),
        )]
    );
    let line =
        |at: &str, grade: &str, text: &str| (at.to_owned(), grade.to_owned(), text.to_owned());
    let unnumbered = |lines: &[(i64, String, String, String)]| {
        lines
            .iter()
            .map(|(_, at, grade, text)| (at.clone(), grade.clone(), text.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        unnumbered(&lines),
        [
            line("2026-01-02", "agent", "복숭아를 키운다"),
            line("2026-01-03", "external", "농장은 남쪽에 있다"),
            line("2026-01-04", "owner", "무릎을 다쳤다"),
            line("2026-01-05", "agent", "자두도 판다"),
        ]
    );
    let (kept, retagged) = (lines[1].0, lines[3].0);

    commit(&work, &[("사람/복숭아 농부.md", EDITED)]);
    brain::sync(&store, &forge).await.unwrap();
    let (_, edited) = indexed(&store, &a).await;
    assert_eq!(
        unnumbered(&edited),
        [
            line("2026-01-03", "external", "농장은 남쪽에 있다"),
            line("2026-01-06", "owner", "자두도 판다"),
            line("2026-01-02", "owner", "복숭아와 자두를 키운다"),
        ]
    );
    assert_eq!((edited[0].0, edited[1].0), (kept, retagged));
}

#[tokio::test]
async fn a_page_file_that_moves_or_changes_the_case_of_its_name_updates_path_and_title_and_keeps_compiled_at()
 {
    let database = support::database("brain_moved");
    let owner = owner(&database).await;
    let (work, forge) = repository("brain-moved");
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    // The path, title and compiled_at of the two pages after a pass.
    let synced = async || {
        brain::sync(&store, &forge).await.unwrap();
        owner
            .query(
                "SELECT path, title, compiled_at::text FROM brain.pages ORDER BY slug",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1), row.get(2)))
            .collect::<Vec<(String, String, String)>>()
    };
    let page = |path: &str, title: &str, compiled_at: &str| {
        (path.to_owned(), title.to_owned(), compiled_at.to_owned())
    };

    commit(
        &work,
        &[
            ("fruit/Peach.md", "A fruit.\n"),
            ("plum.md", "Another fruit.\n"),
        ],
    );
    let first = synced().await;
    let (peach, plum) = (&first[0].2, page("plum.md", "plum", &first[1].2));
    assert_eq!(
        first,
        [page("fruit/Peach.md", "Peach", peach), plum.clone()]
    );

    git(&work, &["mv", "fruit", "farm"]);
    commit(&work, &[]);
    assert_eq!(
        synced().await,
        [page("farm/Peach.md", "Peach", peach), plum.clone()]
    );

    git(&work, &["mv", "farm/Peach.md", "farm/peach.md"]);
    commit(&work, &[]);
    assert_eq!(
        synced().await,
        [page("farm/peach.md", "peach", peach), plum.clone()]
    );

    commit(&work, &[("farm/peach.md", "A sweet fruit.\n")]);
    let last = synced().await;
    assert!(last[0].2 > *peach, "{last:?}");
    assert_eq!(last[1], plum);
}

#[tokio::test]
async fn a_line_whose_tag_names_a_stored_message_has_it_as_its_source() {
    let database = support::database("brain_sources");
    database.lina_core(&["agent", "set", "a", "--model", "test-model"]);
    owner(&database)
        .await
        .execute(
            "INSERT INTO memory.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts)
             VALUES ('a:peach', 'agent', 'a', 'user', 'owner', 'agent', '복숭아를 키워', 'x', now())",
            &[],
        )
        .await
        .unwrap();
    let (work, forge) = repository("brain-sources");
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let a = AgentId::new("a");
    // Each source row after a pass: its line's id and text, and its message's uid.
    let sources = async || {
        brain::sync(&store, &forge).await.unwrap();
        store
            .scoped(&a, async |transaction| {
                Ok(transaction
                    .query(
                        "SELECT line_id, l.text, m.uid FROM brain.line_sources
                         JOIN brain.lines AS l USING (line_id) JOIN memory.messages AS m USING (message_id)",
                        &[],
                    )
                    .await?
                    .iter()
                    .map(|row| (row.get(0), row.get(1), row.get(2)))
                    .collect::<Vec<(i64, String, String)>>())
            })
            .await
            .unwrap()
    };

    commit(&work, &[("사람/복숭아 농부.md", FARMER)]);
    let first = sources().await;
    let cited: Vec<(&str, &str)> = first
        .iter()
        .map(|(_, text, uid)| (text.as_str(), uid.as_str()))
        .collect();
    assert_eq!(cited, [("복숭아를 키운다", "a:peach")]);

    let edited = FARMER.replace("무릎을 다쳤다", "손목을 다쳤다");
    commit(&work, &[("사람/복숭아 농부.md", &edited)]);
    assert_eq!(sources().await, first);
}

const MARKED: &str = "---
type: person
title: Owner
person: owner
---
The owner.
";
const CLEARED: &str = "---
type: person
title: Owner
---
The owner.
";
const UNMARKED: &str = "---
type: concept
title: Note
---
A note.
";

#[tokio::test]
async fn a_page_file_marked_for_a_person_is_found_by_that_person_and_a_cleared_or_removed_file_is_not()
 {
    let database = support::database("brain_marked");
    database.lina_core(&["agent", "set", "a", "--model", "test-model"]);
    let (work, forge) = repository("brain-marked");
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let a = AgentId::new("a");
    let marks = async || {
        brain::sync(&store, &forge).await.unwrap();
        store
            .scoped(&a, async |transaction| {
                let mut rows: Vec<(String, Option<String>)> = transaction
                    .query(
                        "SELECT path, marked_person FROM brain.pages WHERE path IS NOT NULL",
                        &[],
                    )
                    .await?
                    .iter()
                    .map(|row| (row.get(0), row.get(1)))
                    .collect();
                rows.sort();
                Ok(rows)
            })
            .await
            .unwrap()
    };
    let row = |path: &str, person: Option<&str>| (path.to_owned(), person.map(str::to_owned));

    commit(
        &work,
        &[
            ("also.md", MARKED),
            ("owner.md", MARKED),
            ("note.md", UNMARKED),
        ],
    );
    assert_eq!(
        marks().await,
        [
            row("also.md", Some("owner")),
            row("note.md", None),
            row("owner.md", Some("owner")),
        ]
    );

    commit(&work, &[("owner.md", CLEARED)]);
    assert_eq!(
        marks().await,
        [
            row("also.md", Some("owner")),
            row("note.md", None),
            row("owner.md", None),
        ]
    );

    fs::remove_file(work.join("also.md")).unwrap();
    commit(&work, &[]);
    assert_eq!(marks().await, [row("note.md", None), row("owner.md", None)]);
}
