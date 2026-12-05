//! A note to a running run in the core's record (lina#1404): which tool gets one, and where it is stored.

mod support;

use std::time::Duration;

use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::work::{self, NewRun, NewTask, Noted, RunId, StartedBy, TaskKind};
use uuid::Uuid;

const LEASE: Duration = Duration::from_secs(60);

const NOTES: &str = "SELECT run_id, words FROM work.run_notes";

const MESSAGES: &str = "SELECT count(*) FROM memory.messages";

async fn alpha<R>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
) -> R {
    store.scoped(&AgentId::new("alpha"), work).await.unwrap()
}

/// The run of a new goal's one task, claimed by a joined machine that offers only `tool`.
async fn running(store: &Store, tool: &str) -> RunId {
    let owner = AgentId::new("alpha");
    alpha(store, async |transaction| {
        let conversation: Uuid = transaction
            .query_one(
                "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.')
                 RETURNING conversation_id",
                &[],
            )
            .await?
            .get(0);
        let goal = work::goal_open(
            transaction,
            &owner,
            conversation,
            "ship",
            "do it",
            None,
            None,
        )
        .await?;
        let task = NewTask {
            title: "ship".to_owned(),
            purpose: "ship".to_owned(),
            done_when: "it is shipped".to_owned(),
            kind: TaskKind::Other { doer: None },
            brief: "ship it".to_owned(),
            skills: Vec::new(),
            tool: None,
            after: Vec::new(),
            needs: Default::default(),
            secrets: Vec::new(),
        };
        let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
        let new = NewRun {
            brief: "ship it",
            started_by: StartedBy::Plan,
            tool: None,
        };
        let run = work::run_queue(transaction, task, new).await?.unwrap();
        work::machine_invite(transaction, "box", &owner, "box", LEASE).await?;
        let machine = work::machine_join(transaction, "box", "synthetic-token-box")
            .await?
            .unwrap();
        let claimed = work::run_claim(transaction, machine, &[tool.to_owned()], &[], LEASE)
            .await?
            .unwrap();
        assert_eq!(claimed.run, run);
        Ok(run)
    })
    .await
}

async fn stored(store: &Store) -> (Vec<(Uuid, String)>, i64) {
    alpha(store, async |transaction| {
        let notes = transaction.query(NOTES, &[]).await?;
        let notes = notes.iter().map(|row| (row.get(0), row.get(1))).collect();
        let messages = transaction.query_one(MESSAGES, &[]).await?.get(0);
        Ok((notes, messages))
    })
    .await
}

#[tokio::test]
async fn a_running_run_of_a_tool_that_takes_no_message_gets_no_note() {
    let database = support::database("run_note_none");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let run = running(&store, "codex").await;

    let noted = alpha(&store, async |transaction| {
        work::run_note(transaction, run, "Use the new list.").await
    })
    .await;

    assert_eq!(noted, Noted::NoNotes("codex".to_owned()));
    assert_eq!(stored(&store).await.0, []);
}

#[tokio::test]
async fn a_note_is_stored_once_pointing_at_its_run_and_writes_no_message() {
    let database = support::database("run_note_once");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let run = running(&store, "claude").await;
    let (_, before) = stored(&store).await;

    let noted = alpha(&store, async |transaction| {
        work::run_note(transaction, run, "Use the new list.").await
    })
    .await;

    assert_eq!(noted, Noted::Left);
    assert_eq!(
        stored(&store).await,
        (vec![(run.0, "Use the new list.".to_owned())], before)
    );
}
