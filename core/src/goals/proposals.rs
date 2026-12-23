//! Approval-floor cards for public-repository library issue proposals (lina#155).
//! Branch+PR proposals need no card; only a public-repository issue posts free text publicly
//! and waits under the approval floor (`post_publish`, `Ground::Delivery`).

use serde_json::json;

use super::{NewTodo, OpenedBy, todo_approval, todo_open};
use crate::events;
use crate::memory::learn::findings;
use crate::permissions::ask::todo::content_version;
use crate::permissions::{floor, outward};
use crate::store::{self, Store, StoreError};

const CARD_CODE: &str = "post_publish";

/// Opens one approval-floor card for each pending public-issue library proposal across served
/// agents and returns how many cards were opened.
pub async fn open_pending(store: &Store) -> Result<usize, StoreError> {
    if floor::ground(CARD_CODE) != Some(floor::Ground::Delivery) {
        return Ok(0);
    }
    let agents = store
        .shared(async |tx| findings::agents_with_pending_proposals(tx).await)
        .await?;

    let mut opened = 0usize;
    for agent in &agents {
        let pending = store
            .scoped(agent, async |tx| {
                findings::pending_public_proposals(tx).await
            })
            .await?;
        for listed in pending {
            let did_open = store
                .scoped(agent, async |tx| {
                    // A forget holds the events lock when it reaches the proposal, so the lock comes before the row here too.
                    tx.execute(events::LOCK, &[]).await?;
                    // Re-read and lock inside this transaction so concurrent source withdrawal
                    // either cancels before we open a card or waits and retracts the card we attach.
                    let Some(item) =
                        findings::lock_pending_public_proposal(tx, listed.proposal_id).await?
                    else {
                        return Ok(false);
                    };
                    let once = format!("learn_proposal:{}", item.proposal_id);
                    let draft = outward::draft(&json!({
                        "repo": item.target_repo,
                        "title": item.title,
                        "body": item.body,
                    }));
                    let digest = content_version(CARD_CODE, &draft);
                    let what = format!(
                        "Post a library proposal issue on public repository {}",
                        item.target_repo
                    );
                    let material = format!(
                        "repo: {}\ntitle: {}\nbody: {}",
                        draft["repo"].as_str().unwrap_or(""),
                        draft["title"].as_str().unwrap_or(""),
                        draft["body"].as_str().unwrap_or(""),
                    );
                    let new = NewTodo {
                        goal: None,
                        task: None,
                        what: &what,
                        why: "Posting free text as an issue on a public repository is a public post under the approval floor.",
                        recommend: "",
                        material: &material,
                        once_key: Some(&once),
                        options: &[],
                        due: None,
                        judgement: true,
                        held: false,
                        opened_by: OpenedBy::Agent,
                    };
                    if let Some(todo) = todo_open(tx, agent, new).await? {
                        let approval = json!({
                            "target": item.target_repo,
                            "code": CARD_CODE,
                            "data": {
                                "proposal_id": item.proposal_id,
                                "finding_id": item.finding_id,
                                "draft": draft,
                                "digest": digest,
                            },
                        });
                        todo_approval(tx, todo, &approval).await?;
                        findings::attach_proposal_card(tx, item.proposal_id, todo.0).await?;
                        return Ok(true);
                    }
                    Ok(false)
                })
                .await?;
            if did_open {
                opened += 1;
            }
        }
    }
    Ok(opened)
}

pub(crate) async fn open_pending_logged(store: &Store) {
    if let Err(error) = open_pending(store).await {
        eprintln!("lina-core: opening library proposal approval cards failed");
        store::report(&error);
    }
}
