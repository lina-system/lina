use crate::common::*;
use crate::opening;

const PRIVATE: &str = "zanzibar-lantern-7731";

async fn stuck_goal(s: &Store) -> GoalId {
    let agent = AgentId::new("beta");
    let conv = goal_conv(s, "beta").await;
    let msg = format!("The code word is {PRIVATE}.");
    let sql = "INSERT INTO memory.messages (uid, source, agent_id, conversation_id, role, speaker, scope, content, content_sha256, ts) VALUES ('beta:private', 'agent', 'beta', $1, 'user', 'owner', 'agent', $2, 'x', now())";
    scoped(s, "beta", async |tx| {
        tx.execute(sql, &[&conv.to_string(), &msg]).await?;
        Ok(())
    })
    .await;
    shared(s, async |tx| {
        let g = work::goal_open(
            tx,
            &agent,
            conv,
            "Renew the lease",
            "do it well",
            None,
            None,
        )
        .await?;
        for _ in 0..3 {
            assert!(work::goal_wake(tx, g).await?);
        }
        Ok(g)
    })
    .await
}
async fn watch_talk(
    name: &str,
    agents: &[&str],
    setup: impl FnOnce(&Database),
    ask_as: &[&str],
) -> (GoalId, Vec<Request>) {
    let (db, s) = store_agents(name, agents).await;
    setup(&db);
    let goal = stuck_goal(&s).await;
    let replies = (0..ask_as.len())
        .map(|_| ("app", text("Renew the lease is stuck.")))
        .collect();
    let m = keyed(replies);
    let core = Core::start(&db, &m);
    for a in ask_as {
        talk_agent(&core, a, "What is stuck now?").await;
    }
    (goal, m.requests())
}
fn last_note(req: &Request) -> String {
    opening::noted(messages(req).last().unwrap()).0
}

#[tokio::test]
async fn the_watcher_is_told_every_stuck_goal_and_reads_no_conversation_of_another_agent() {
    let set = |db: &Database| {
        db.lina_core(&["agent", "set", "beta", "--display-name", "Beta Keeper"]);
        db.lina_core(&["person", "set", "--watch-agent", "alpha"]);
    };
    let (goal, reqs) = watch_talk("goal_watch", &["alpha", "beta"], set, &["alpha"]).await;
    let note = last_note(&reqs[0]);
    let line = format!("Renew the lease (goal {}, kept by Beta Keeper)", goal.0);
    let head = format!("Goals of every agent changed since your last step:\n- {line}: stuck");
    let tail = format!("Stuck now: {line}.");
    assert!(note.contains(&head) && note.ends_with(&tail), "{note}");
    assert!(
        !reqs[0].body.to_string().contains(PRIVATE),
        "the request carries beta's message"
    );
}

#[tokio::test]
async fn the_watch_agent_is_told_the_stuck_goal_and_the_lina_agent_is_not() {
    let set = |db: &Database| {
        db.lina_core(&[
            "person",
            "set",
            "--lina-agent",
            "alpha",
            "--watch-agent",
            "gamma",
        ]);
    };
    let (goal, reqs) = watch_talk(
        "goal_watch_agent",
        &["alpha", "beta", "gamma"],
        set,
        &["gamma", "alpha"],
    )
    .await;
    let note = last_note(&reqs[0]);
    let tail = format!(
        "Stuck now: Renew the lease (goal {}, kept by beta).",
        goal.0
    );
    assert!(note.ends_with(&tail), "{note}");
    assert!(
        !reqs[1].body.to_string().contains("Renew the lease"),
        "the lina_agent is told another agent's goal"
    );
}

#[tokio::test]
async fn with_no_watch_agent_the_lina_agent_is_told_no_goal_of_another_agent() {
    let set = |db: &Database| {
        db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    };
    let (_, reqs) = watch_talk("goal_watch_unset", &["alpha", "beta"], set, &["alpha"]).await;
    assert!(
        !reqs[0].body.to_string().contains("Renew the lease"),
        "the lina_agent is told another agent's goal"
    );
}

#[tokio::test]
async fn the_watcher_counts_a_goal_held_at_the_ceiling() {
    let (db, s) = store_agents("goal_watch_held", &["alpha", "beta"]).await;
    set_ceiling(&s, 1).await;
    db.lina_core(&["person", "set", "--watch-agent", "alpha"]);
    let nt = NewTodo {
        why: "The finish waits on it.",
        judgement: true,
        held: true,
        ..new_todo(None, "Which wood?")
    };
    open_todo(&s, "beta", nt).await;
    let (goal, _, _) = open_goal(&s, "beta", "Oil the hinge", "do it well", &[]).await;

    let m = Magpie::start(vec![text("Noted.")]);
    let core = Core::start(&db, &m);
    talk(&core, "What is open now?").await;

    let [first] = <[Request; 1]>::try_from(m.requests()).unwrap();
    let note = last_note(&first);
    let line = format!(
        "Oil the hinge (goal {}, kept by beta): not_started - judgement to-dos are at the ceiling",
        goal.0
    );
    assert!(
        note.contains(&line) && note.contains("Now: 1 not_started. Stuck now: none."),
        "{note}"
    );
}
