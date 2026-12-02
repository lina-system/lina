//! The brain's index (lina#1032): the rows of the wiki's page files in the forge's brain repository, kept at its head.
//! A pass at a new head reads every page file there and hands them to `brain.index`, which converges the rows in one
//! transaction and marks the head; a pass at the marked head does nothing. A pass that fails leaves the mark, so the
//! next one tries again, and nothing of the index runs on a turn.

mod page;

use tokio_postgres::types::Json;

use crate::forge::{BRAIN, Forge};
use crate::store::Store;
use crate::turn;

const MARK: &str = "SELECT mark FROM memory.refine_marks WHERE refiner = 'index' AND subject = '*'";

/// Brings the index to the head of the brain repository; a repository with no commit has nothing to index.
pub async fn sync(store: &Store, forge: &impl Forge) {
    let head = match forge.head(BRAIN).await {
        Ok(Some(head)) => head,
        Ok(None) => return,
        Err(error) => return eprintln!("lina-core: the head of the brain repository: {error}"),
    };
    let mark = store
        .shared(async |transaction| {
            let mark = transaction.query_opt(MARK, &[]).await?;
            Ok(mark.map(|row| row.get::<_, String>(0)))
        })
        .await;
    match mark {
        Ok(mark) if mark.as_deref() == Some(head.as_str()) => return,
        Ok(_) => {}
        Err(error) => return turn::report(&error),
    }
    let files = match forge.files(BRAIN, &head, ".md").await {
        Ok(files) => files,
        Err(error) => {
            return eprintln!("lina-core: the page files of the brain repository: {error}");
        }
    };
    let pages = page::pages(files);
    let indexed = store
        .shared(async |transaction| {
            transaction
                .execute("SELECT brain.index($1, $2)", &[&head, &Json(&pages)])
                .await?;
            Ok(())
        })
        .await;
    if let Err(error) = indexed {
        turn::report(&error);
    }
}
