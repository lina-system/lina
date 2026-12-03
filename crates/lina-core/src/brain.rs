//! The brain's index (lina#1032): the rows of the wiki's page files in the forge's brain repository, kept at its head.
//! A pass at a new head reads every page file there and hands them to `brain.index`, which converges the rows in one
//! transaction and marks the head; a pass at the marked head does nothing. A pass that fails leaves the mark, so the
//! next one tries again, and nothing of the index runs on a turn.

mod page;

use tokio_postgres::types::Json;

use crate::forge::{BRAIN, Forge, ForgeError};
use crate::store::{Store, StoreError};

const MARK: &str = "SELECT mark FROM memory.refine_marks WHERE refiner = 'index' AND subject = '*'";

#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("the brain repository")]
    Forge(#[from] ForgeError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Brings the index to the head of the brain repository; a repository with no commit has nothing to index.
pub async fn sync(store: &Store, forge: &impl Forge) -> Result<(), IndexError> {
    let Some(head) = forge.head(BRAIN).await? else {
        return Ok(());
    };
    let mark = store
        .shared(async |transaction| {
            let mark = transaction.query_opt(MARK, &[]).await?;
            Ok(mark.map(|row| row.get::<_, String>(0)))
        })
        .await?;
    if mark.as_deref() == Some(head.as_str()) {
        return Ok(());
    }
    let pages = page::pages(forge.files(BRAIN, &head, ".md").await?);
    store
        .shared(async |transaction| {
            transaction
                .execute("SELECT brain.index($1, $2)", &[&head, &Json(&pages)])
                .await?;
            Ok(())
        })
        .await?;
    Ok(())
}
