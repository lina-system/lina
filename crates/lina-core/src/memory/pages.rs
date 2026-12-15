//! Index Brain files and publish shared refinements through the Forge.

mod history;
mod page;

use tokio_postgres::types::Json;

use crate::forge::{Author, BRAIN, Change, Forge, ForgeError, Git};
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
const LIST_PENDING_PURGES: &str = "SELECT purge_id, kind, page_id, page_path, include_history, line_digest FROM memory.list_pending_repo_purges()";
const COMPLETE_PENDING_PURGE: &str = "SELECT memory.complete_repo_purge($1)";

#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("the brain repository")]
    Forge(#[from] ForgeError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

pub(crate) fn line_digest(text: &str) -> String {
    page::line_digest(text)
}

pub async fn sync(store: &Store, forge: &Git) -> Result<(), IndexError> {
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

async fn drain_pending(store: &Store, forge: &Git) -> Result<bool, IndexError> {
    let pending: Vec<PendingPurge> = store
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
        .await?;
    if pending.is_empty() {
        return Ok(false);
    }

    let mut sync_ids = Vec::new();
    for item in pending {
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
    let mark = store
        .shared(async |tx| {
            Ok(tx
                .query_opt(MARK, &[])
                .await?
                .map(|r| r.get::<_, String>(0)))
        })
        .await?;
    if mark.as_deref() == Some(head) {
        return Ok(());
    }
    let mut files = forge.files(BRAIN, head, ".md").await?;
    store
        .shared(async |tx| {
            let versions = history::split(tx, &mut files).await?;
            let pages = page::pages(files);
            tx.execute("SELECT memory.index($1, $2)", &[&head, &Json(&pages)])
                .await?;
            history::apply(tx, versions).await
        })
        .await?;
    Ok(())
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
    let mut paths = Vec::new();
    if let Some(p) = page_path {
        paths.push(p.to_owned());
    }
    paths.push(format!("Refinements/{page_id}.md"));
    if include_history {
        let new_head = forge.purge_path(BRAIN, &paths).await?;
        if let Some(head) = new_head {
            store
                .shared(async |tx| {
                    tx.execute(
                        "INSERT INTO memory.refine_marks (refiner, subject, mark) VALUES ('index', '*', $1)
                         ON CONFLICT (refiner, subject) DO UPDATE SET mark = excluded.mark",
                        &[&head],
                    )
                    .await?;
                    Ok(())
                })
                .await?;
        }
    } else {
        let mut to_remove = Vec::new();
        for p in &paths {
            match forge.read(BRAIN, None, p).await {
                Ok(bytes) => to_remove.push((p.clone(), bytes)),
                Err(ForgeError::Missing) => {}
                Err(e) => return Err(e.into()),
            }
        }
        if !to_remove.is_empty() {
            let head = forge
                .commit(
                    BRAIN,
                    Change::Remove(&to_remove),
                    &Author::core(),
                    "Forget page from Brain",
                )
                .await?;
            store
                .shared(async |tx| {
                    tx.execute(
                        "INSERT INTO memory.refine_marks (refiner, subject, mark) VALUES ('index', '*', $1)
                         ON CONFLICT (refiner, subject) DO UPDATE SET mark = excluded.mark",
                        &[&head],
                    )
                    .await?;
                    Ok(())
                })
                .await?;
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
    store
        .shared(async |tx| {
            tx.execute(
                "INSERT INTO memory.refine_marks (refiner, subject, mark) VALUES ('index', '*', $1)
                 ON CONFLICT (refiner, subject) DO UPDATE SET mark = excluded.mark",
                &[&head],
            )
            .await?;
            Ok(())
        })
        .await?;
    Ok(())
}
