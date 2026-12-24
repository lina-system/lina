//! Index Brain files and publish shared refinements through the Forge.

mod history;
mod page;

use tokio_postgres::types::Json;

use crate::forge::{Author, BRAIN, Change, Forge, ForgeError, Git, Purge, repository_absent};
use crate::store::{Store, StoreError};

macro_rules! area_records {
    ($area:literal) => {
        concat!("(SELECT p.path, l.line_id, l.text FROM memory.pages p
            JOIN memory.lines l ON l.page_slug = p.slug AND l.agent_id = '*' AND l.in_file
                AND l.grade = 'owner' AND l.state = 'current'
            WHERE p.path = 'areas/area-' || encode(sha256(convert_to(", $area, ", 'UTF8')), 'hex') || '.md'
                AND p.agent_id = '*' AND p.type = 'concept' AND p.title = normalize(", $area, ", NFC)
                AND EXISTS (SELECT FROM memory.line_sources s WHERE s.line_id = l.line_id AND s.agent_id = '*'))")
    };
}
pub(crate) use area_records;

const MARK: &str = "SELECT mark FROM memory.refine_marks WHERE refiner = 'index' AND subject = '*'";
/// Forgetting a refined page clears the mark until the next index, and leaves this row.
const HAD_BRAIN: &str =
    "SELECT EXISTS (SELECT FROM memory.refine_marks WHERE refiner = 'index' AND subject = '*')
        OR EXISTS (SELECT FROM memory.forgotten WHERE kind = 'refinement')";
const LOCK: &str = "SELECT pg_advisory_xact_lock(hashtextextended('memory.index', 0))";
const LIST_PENDING_PURGES: &str = "SELECT purge_id, kind, page_id, page_path, include_history, line_digest FROM memory.list_pending_repo_purges()";
const COMPLETE_PENDING_PURGE: &str = "SELECT memory.complete_repo_purge($1)";
/// Each forgotten page. One made again under the same path since is another page, unless the Brain, whose pages are `$1`,
/// has the very file there that was forgotten.
const PURGE_PAGES_AGAIN: &str =
    "SELECT memory.enqueue_repo_purge('page', f.page_id, f.page_path, bool_or(f.kind = 'page_history'), NULL)
    FROM memory.forgotten AS f
    WHERE f.kind IN ('page', 'page_history') AND f.page_id IS NOT NULL
        AND (f.kind = 'page_history' OR NOT EXISTS (SELECT FROM memory.pages AS p WHERE p.path = f.page_path)
            OR EXISTS (SELECT FROM jsonb_array_elements($1::jsonb) AS g(page)
                WHERE g.page->>'path' = f.page_path AND g.page->>'sha256' = f.content_sha256))
        AND NOT EXISTS (SELECT FROM memory.list_pending_repo_purges() AS q WHERE q.kind = 'page'
            AND q.page_id = f.page_id AND q.page_path IS NOT DISTINCT FROM f.page_path
            AND q.include_history >= (f.kind = 'page_history'))
    GROUP BY f.page_id, f.page_path";
/// The forgotten lines among those of the pages in `$1`, by the page's path.
const FORGOTTEN_LINES: &str = "SELECT DISTINCT f.page->>'path', l.line->>'text'
    FROM jsonb_array_elements($1::jsonb) AS f(page)
    CROSS JOIN LATERAL jsonb_array_elements(f.page->'lines') AS l(line)
    JOIN memory.forgotten AS g ON g.kind = 'line' AND g.page_slug = f.page->>'slug'
        AND g.content_sha256 = encode(sha256(convert_to(memory.fold(l.line->>'text'), 'UTF8')), 'hex')
    WHERE NOT EXISTS (SELECT FROM memory.lines AS b
        WHERE b.in_file AND b.page_slug = g.page_slug AND b.text = l.line->>'text')";
const PURGE_LINE_AGAIN: &str =
    "SELECT memory.enqueue_repo_purge('line', NULL, $1::text, false, $2::text)
    WHERE NOT EXISTS (SELECT FROM memory.list_pending_repo_purges() AS q
        WHERE q.kind = 'line' AND q.page_path = $1::text AND q.line_digest = $2::text)";

#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("the brain repository")]
    Forge(#[from] ForgeError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

#[derive(Debug, thiserror::Error)]
pub enum AreaPageError {
    #[error("{0}")]
    Mismatch(String),
    #[error("the area page changed while writing; try again")]
    Stale,
    #[error("the area page is not valid UTF-8")]
    NotUtf8,
    #[error(transparent)]
    Index(#[from] IndexError),
}

pub struct AreaPageWrite {
    pub path: String,
    pub commit: Option<String>,
    pub already_recorded: bool,
}

/// Shared Brain path for an area, matching `area_records!` and `goals::drift`.
pub(crate) fn area_path(area: &str) -> String {
    format!("areas/area-{}.md", page::hex(area.as_bytes()))
}

pub(crate) fn line_digest(text: &str) -> String {
    page::line_digest(text)
}

pub async fn sync(store: &Store, forge: &Git) -> Result<(), IndexError> {
    purge_again(store, forge).await?;
    let synced = drain_pending(store, forge).await?;
    if !synced {
        sync_inner(store, forge).await?;
    }
    Ok(())
}

/// Executes any persisted Brain repository purges left pending by earlier forget calls.
pub async fn drain_pending_repo_purges(store: &Store, forge: &Git) -> Result<(), IndexError> {
    let _ = drain_pending(store, forge).await?;
    Ok(())
}

async fn sync_inner(store: &Store, forge: &Git) -> Result<(), IndexError> {
    let head = forge.head(BRAIN).await?;
    if let Some(head) = &head {
        index(store, forge, head).await?;
    }
    history::publish(store, forge, head.as_deref()).await
}

struct PendingPurge {
    purge_id: i64,
    kind: String,
    page_id: Option<i64>,
    page_path: Option<String>,
    include_history: bool,
    line_digest: Option<String>,
}

/// The commit the index was last made from.
async fn indexed(store: &Store) -> Result<Option<String>, StoreError> {
    store
        .shared(async |tx| Ok(tx.query_opt(MARK, &[]).await?.map(|r| r.get(0))))
        .await
}

/// A Brain that does not have the indexed commit is another one than the index knows. One put back from a backup still
/// holds what was forgotten since, whose purge is long done, so all of it is queued once more. Answers whether it was.
async fn purge_again(store: &Store, forge: &Git) -> Result<bool, IndexError> {
    let Some(mark) = indexed(store).await? else {
        return Ok(false);
    };
    let head = match forge.head(BRAIN).await {
        Err(error) if repository_absent(&error) => return Ok(false),
        found => found?,
    };
    let Some(head) = head.filter(|head| *head != mark) else {
        return Ok(false);
    };
    if forge.descends(BRAIN, &mark).await? {
        return Ok(false);
    }
    let pages = page::pages(forge.files(BRAIN, &head, ".md").await?);
    store
        .shared(async |tx| {
            tx.execute(PURGE_PAGES_AGAIN, &[&Json(&pages)]).await?;
            for row in tx.query(FORGOTTEN_LINES, &[&Json(&pages)]).await? {
                let (path, text): (&str, &str) = (row.get(0), row.get(1));
                tx.execute(PURGE_LINE_AGAIN, &[&path, &page::line_digest(text)])
                    .await?;
            }
            Ok(())
        })
        .await?;
    Ok(true)
}

async fn pending(store: &Store) -> Result<Vec<PendingPurge>, StoreError> {
    store
        .shared(async |tx| {
            let rows = tx.query(LIST_PENDING_PURGES, &[]).await?;
            Ok(rows
                .into_iter()
                .map(|r| PendingPurge {
                    purge_id: r.get(0),
                    kind: r.get(1),
                    page_id: r.get(2),
                    page_path: r.get(3),
                    include_history: r.get(4),
                    line_digest: r.get(5),
                })
                .collect())
        })
        .await
}

async fn drain_pending(store: &Store, forge: &Git) -> Result<bool, IndexError> {
    if pending(store).await?.is_empty() {
        return Ok(false);
    }
    // Before a purge moves the index on to this Brain.
    purge_again(store, forge).await?;

    let mut sync_ids = Vec::new();
    for item in pending(store).await? {
        match item.kind.as_str() {
            "page" => {
                if let Some(page_id) = item.page_id {
                    forget_page(
                        store,
                        forge,
                        page_id,
                        item.page_path.as_deref(),
                        item.include_history,
                    )
                    .await?;
                }
                complete_purge(store, item.purge_id).await?;
            }
            "line" => {
                if let (Some(path), Some(digest)) =
                    (item.page_path.as_deref(), item.line_digest.as_deref())
                {
                    forget_in_file_line(store, forge, path, digest).await?;
                }
                complete_purge(store, item.purge_id).await?;
            }
            "sync" => sync_ids.push(item.purge_id),
            _ => complete_purge(store, item.purge_id).await?,
        }
    }

    if !sync_ids.is_empty() {
        sync_inner(store, forge).await?;
        for purge_id in sync_ids {
            complete_purge(store, purge_id).await?;
        }
        return Ok(true);
    }
    Ok(false)
}

async fn complete_purge(store: &Store, purge_id: i64) -> Result<(), StoreError> {
    store
        .shared(async |tx| {
            tx.execute(COMPLETE_PENDING_PURGE, &[&purge_id]).await?;
            Ok(())
        })
        .await
}

async fn index(store: &Store, forge: &Git, head: &str) -> Result<(), IndexError> {
    if indexed(store).await?.as_deref() == Some(head) {
        return Ok(());
    }
    store
        .shared(async |tx| {
            // The core's tick and a forget index at the same time. The head is read again under the lock, so a
            // writer that waited neither inserts the other's pages twice nor puts an older commit over a newer one.
            tx.execute(LOCK, &[]).await?;
            let mark = tx.query_opt(MARK, &[]).await?.map(|r| r.get(0));
            let (head, mut files) = match unindexed(forge, mark).await {
                Ok(Some(snapshot)) => snapshot,
                Ok(None) => return Ok(Ok(())),
                Err(error) => return Ok(Err(error)),
            };
            let versions = history::split(tx, &mut files).await?;
            let pages = page::pages(files);
            tx.execute("SELECT memory.index($1, $2)", &[&head, &Json(&pages)])
                .await?;
            history::apply(tx, versions).await?;
            Ok(Ok(()))
        })
        .await??;
    Ok(())
}

/// The Brain's current commit and its pages, or `None` when the index already holds that commit.
async fn unindexed(
    forge: &Git,
    mark: Option<String>,
) -> Result<Option<(String, Vec<(String, Vec<u8>)>)>, ForgeError> {
    let Some(head) = forge
        .head(BRAIN)
        .await?
        .filter(|h| mark.as_ref() != Some(h))
    else {
        return Ok(None);
    };
    let files = forge.files(BRAIN, &head, ".md").await?;
    Ok(Some((head, files)))
}

/// Removes a forgotten page from the Brain repository (and rewrites reachable history when `include_history`
/// is true), then updates the index mark so the store and repository stay aligned.
pub async fn forget_page(
    store: &Store,
    forge: &Git,
    page_id: i64,
    page_path: Option<&str>,
    include_history: bool,
) -> Result<(), IndexError> {
    let versions: std::collections::HashSet<String> = store
        .shared(async |tx| {
            let rows = tx
                .query(
                    "SELECT content_sha256 FROM memory.forgotten
                     WHERE kind = 'refinement' AND page_id = $1",
                    &[&page_id],
                )
                .await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await?;
    let refinement = history::path(page_id);
    let mut paths: Vec<_> = page_path.into_iter().map(Purge::Path).collect();
    if !versions.is_empty() && page_path != Some(&refinement) {
        paths.push(Purge::Versions(&refinement, &versions));
    }
    if include_history {
        if let Some(head) = forge.purge_path(BRAIN, &paths).await? {
            index(store, forge, &head).await?;
        }
    } else {
        let mut to_remove = Vec::new();
        for target in paths {
            let (path, recorded) = match target {
                Purge::Path(path) => (path, None),
                Purge::Versions(path, versions) => (path, Some(versions)),
            };
            match forge.read(BRAIN, None, path).await {
                Ok(bytes) => {
                    if recorded.is_none_or(|known| known.contains(&history::digest(&bytes))) {
                        to_remove.push((path.to_owned(), bytes));
                    }
                }
                Err(ForgeError::Missing) => {}
                Err(e) => return Err(e.into()),
            }
        }
        if !to_remove.is_empty() {
            let head = forge
                .commit(
                    BRAIN,
                    Change::RemoveExact(&to_remove),
                    &Author::core(),
                    "Forget page from Brain",
                )
                .await?;
            index(store, forge, &head).await?;
        }
    }
    Ok(())
}

/// Removes one forgotten in-file timeline entry from an owner Brain page while preserving all other entries
/// and unrelated pages.
pub async fn forget_in_file_line(
    store: &Store,
    forge: &Git,
    page_path: &str,
    target_digest: &str,
) -> Result<(), IndexError> {
    let (bytes, oid) = match forge.read_version(BRAIN, None, page_path).await {
        Ok(pair) => pair,
        Err(ForgeError::Missing) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let Ok(body) = std::str::from_utf8(&bytes) else {
        return Ok(());
    };
    if target_digest.is_empty() {
        return Ok(());
    }
    let updated = page::remove_timeline_entry(body, target_digest);
    if updated.as_bytes() == bytes.as_slice() {
        return Ok(());
    }
    let (head, _) = forge
        .replace(
            BRAIN,
            page_path,
            updated.into_bytes(),
            Some(&oid),
            &Author::core(),
            "Forget line from Brain page",
        )
        .await?;
    index(store, forge, &head).await?;
    Ok(())
}

/// Makes the Brain for its first page. One the store has indexed before is lost, not new: an empty one in its place would
/// pass for it in the next backup.
async fn make_first(store: &Store, forge: &Git) -> Result<(), IndexError> {
    let had = store
        .shared(async |tx| Ok(tx.query_one(HAD_BRAIN, &[]).await?.get::<_, bool>(0)))
        .await?;
    // After the store: another first page can have made and indexed it since this one looked.
    match forge.head(BRAIN).await {
        Err(error) if repository_absent(&error) => {}
        found => return Ok(found.map(drop)?),
    }
    if had {
        return Err(ForgeError::NoRepository(BRAIN.to_owned()).into());
    }
    Ok(forge.make_repository(BRAIN).await?)
}

/// Appends one owner-grade line citing `msg:<uid>` to the area's shared Brain page and indexes the
/// resulting commit immediately. Retries once if a concurrent Desk edit moves the file first.
pub async fn append_area_line(
    store: &Store,
    forge: &Git,
    area: &str,
    date: &str,
    uid: &str,
    text: &str,
) -> Result<AreaPageWrite, AreaPageError> {
    let path = area_path(area);
    if purge_again(store, forge).await? {
        drain_pending(store, forge).await?;
    }
    for attempt in 0..2 {
        let (existing, was) = match forge.read_version(BRAIN, None, &path).await {
            Ok((bytes, oid)) => {
                let body = String::from_utf8(bytes).map_err(|_| AreaPageError::NotUtf8)?;
                (Some(body), Some(oid))
            }
            Err(ForgeError::Missing) => (None, None),
            Err(error) if repository_absent(&error) => {
                make_first(store, forge).await?;
                (None, None)
            }
            Err(error) => return Err(IndexError::from(error).into()),
        };
        let Some(updated) = page::append_area_line(existing.as_deref(), area, date, uid, text)
            .map_err(AreaPageError::Mismatch)?
        else {
            let head = forge.head(BRAIN).await.map_err(IndexError::from)?;
            if let Some(head) = &head {
                index(store, forge, head).await?;
            }
            return Ok(AreaPageWrite {
                path,
                commit: head,
                already_recorded: true,
            });
        };
        match forge
            .replace(
                BRAIN,
                &path,
                updated.into_bytes(),
                was.as_deref(),
                &Author::core(),
                &format!("Record owner intent for {area}"),
            )
            .await
        {
            Ok((head, _)) => {
                index(store, forge, &head).await?;
                return Ok(AreaPageWrite {
                    path,
                    commit: Some(head),
                    already_recorded: false,
                });
            }
            Err(ForgeError::Stale(_)) if attempt == 0 => continue,
            Err(ForgeError::Stale(_)) => return Err(AreaPageError::Stale),
            Err(error) => return Err(IndexError::from(error).into()),
        }
    }
    Err(AreaPageError::Stale)
}
