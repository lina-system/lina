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

#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("the brain repository")]
    Forge(#[from] ForgeError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

pub async fn sync(store: &Store, forge: &Git) -> Result<(), IndexError> {
    let head = forge.head(BRAIN).await?;
    if let Some(head) = &head {
        index(store, forge, head).await?;
    }
    history::publish(store, forge, head.as_deref()).await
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
            if let Ok(bytes) = forge.read(BRAIN, None, p).await {
                to_remove.push((p.clone(), bytes));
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

/// Removes one forgotten in-file timeline bullet from an owner Brain page while preserving all other lines
/// and unrelated pages.
pub async fn forget_in_file_line(
    store: &Store,
    forge: &Git,
    page_path: &str,
    line_text: &str,
) -> Result<(), IndexError> {
    let Ok((bytes, oid)) = forge.read_version(BRAIN, None, page_path).await else {
        return Ok(());
    };
    let Ok(body) = std::str::from_utf8(&bytes) else {
        return Ok(());
    };
    let target = line_text.trim();
    if target.is_empty() {
        return Ok(());
    }
    let kept: Vec<&str> = body
        .lines()
        .filter(|l| {
            let trimmed = l.trim();
            let is_bullet = trimmed.starts_with("- ") || trimmed.starts_with("* ");
            !(is_bullet && trimmed.contains(target))
        })
        .collect();
    let mut updated = kept.join("\n");
    if body.ends_with('\n') && !updated.ends_with('\n') {
        updated.push('\n');
    }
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
