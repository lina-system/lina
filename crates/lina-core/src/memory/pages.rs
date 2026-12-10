//! Memory page index sync (lina#1032): keeps `memory.index` converged with the forge brain head.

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

pub async fn sync(store: &Store, forge: &impl Forge) -> Result<(), IndexError> {
    let Some(head) = forge.head(BRAIN).await? else {
        return Ok(());
    };
    let mark = store
        .shared(async |tx| {
            Ok(tx
                .query_opt(MARK, &[])
                .await?
                .map(|r| r.get::<_, String>(0)))
        })
        .await?;
    if mark.as_deref() == Some(head.as_str()) {
        return Ok(());
    }
    let pages = page::pages(forge.files(BRAIN, &head, ".md").await?);
    store
        .shared(async |tx| {
            tx.execute("SELECT memory.index($1, $2)", &[&head, &Json(&pages)])
                .await?;
            Ok(())
        })
        .await?;
    Ok(())
}
