use super::*;
use lina_core::permissions::keep::Caps;
use lina_core::store::{AgentId, Store};
use lina_core::{Host, Tools};

pub(super) async fn answer(c: &TurnCtx, card: &Value, choice: &str) {
    let count = c.turns().await.len();
    let id = card["id"].as_str().unwrap();
    c.stand_in.next(&[answer_frame(id, None, "Noted.")]);
    let request = client()
        .post(format!("{}/goals/items/{id}/answer", api(&c.core)))
        .header("x-forwarded-for", crate::server::OWNER_ADDRESS)
        .json(&json!({"option":choice}));
    assert_eq!(exchange(request).await.0, 200);
    c.settled(count + 1).await;
}

async fn deletion(name: &str, clarify: bool) {
    let c = TurnCtx::with_server(name, &[], crate::server::owner_args).await;
    let text = "rm -rf data";
    if clarify {
        let q = json!({"question":"Remove the folder?", "act":{"command":text},
            "choices":["Yes","No"], "yes":"Yes", "recommend":"No", "reason":"Keep the files."});
        c.post(&awaiting(&json!([tool_call("q", "clarify", q)])))
            .await;
        answer(&c, &c.on_person().await[0], "Yes").await;
        assert_eq!(c.scalar::<i64>("SELECT count(*) FROM permissions.call_grants WHERE content_version LIKE 'act:%' AND used_at IS NULL", &[]).await, 1);
    } else {
        c.post(&replying("start")).await;
    }
    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let conversation = c
        .scalar("SELECT conversation_id FROM talk.turns LIMIT 1", &[])
        .await;
    // Cargo's target directory can be inside a checkout, widening the scope to that repository.
    let workdir = fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("lina-delete-{}", Uuid::new_v4()));
    fs::create_dir(&workdir).unwrap();
    let dir = workdir.join("data");
    let file = dir.join("note");
    // A sparse file exceeds the snapshot limit without changing the process environment.
    let oversized = || {
        fs::create_dir_all(&dir).unwrap();
        fs::File::create(&file)
            .unwrap()
            .set_len(Caps::from_env().bytes + 1)
            .unwrap();
    };
    oversized();
    let host = Host {
        store: &store,
        agent: &AgentId::new("alpha"),
        conversation,
        turn: c.turns().await[0].0,
        tools: Tools::new(c.core.home.clone(), WAIT),
        workdir,
        home: c.core.home.clone(),
        servers: Default::default(),
        scratch: None,
        role: "planner".into(),
        settling: Default::default(),
        staged_asks: Default::default(),
        hosted: Default::default(),
        mutations_blocked: Default::default(),
        saves: Default::default(),
    };
    let attempt = async |id: &str| {
        let ask = serde_json::from_value(command(id, text)).unwrap();
        let allowed = host.ask(&ask).await.is_ok();
        if allowed {
            fs::remove_dir_all(&dir).unwrap();
        }
        host.ended(&result_line(id, id, "bash", false)).await;
        allowed
    };
    for choice in ["reject", "approve"] {
        assert!(!attempt(choice).await);
        assert!(file.exists());
        let cards = c.on_person().await;
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0]["todo"]["approval"]["code"], "unkept");
        assert!(
            cards[0]["title"]
                .as_str()
                .unwrap()
                .contains("too large to keep")
        );
        answer(&c, &cards[0], choice).await;
    }
    assert!(attempt("approved").await);
    assert!(!dir.exists());
    oversized();
    assert!(!attempt("again").await);
    assert!(file.exists());
    let cards = c.on_person().await;
    assert_eq!(cards.len(), 1);
    answer(&c, &cards[0], "reject").await;
    fs::write(&file, "original").unwrap();
    assert!(attempt("fits").await);
    assert!(c.on_person().await.is_empty());
    let decision: i64 = c
        .scalar(
            "SELECT decision_id FROM permissions.decisions WHERE kind='kept' AND what=$1",
            &[&text],
        )
        .await;
    let undo = client()
        .post(format!("{}/decisions/{decision}/undo", api(&c.core)))
        .header("x-forwarded-for", crate::server::OWNER_ADDRESS);
    assert_eq!(exchange(undo).await.0, 200);
    assert_eq!(fs::read(&file).unwrap(), b"original");
    fs::remove_dir_all(&host.workdir).unwrap();
}

#[tokio::test]
async fn oversized_delete_needs_its_own_approval() {
    deletion("oversized_delete", false).await;
}

#[tokio::test]
async fn oversized_delete_cannot_spend_a_clarification() {
    deletion("oversized_clarify", true).await;
}

/// With no hold, a command that names a file of the core asks, and one in the conversation's work folder does not.
/// Under a hold the shell cannot write either, and nothing asks.
#[tokio::test]
async fn a_command_on_a_file_of_the_core_asks_only_where_no_hold_is() {
    let c = TurnCtx::with_server("core_file_shell", &[], crate::server::owner_args).await;
    c.post(&replying("start")).await;
    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let conversation = c
        .scalar("SELECT conversation_id FROM talk.turns LIMIT 1", &[])
        .await;
    let turn = c.turns().await[0].0;
    let home = fs::canonicalize(&c.core.home).unwrap();
    let workdir = home.join("work").join("shell-rule");
    fs::create_dir_all(&workdir).unwrap();
    let agent = AgentId::new("alpha");
    let ask = async |scratch: Option<std::path::PathBuf>, id: &str, text: &str| {
        let host = Host {
            store: &store,
            agent: &agent,
            conversation,
            turn,
            tools: Tools::new(home.clone(), WAIT),
            workdir: workdir.clone(),
            home: home.clone(),
            servers: Default::default(),
            scratch,
            role: "planner".into(),
            settling: Default::default(),
            staged_asks: Default::default(),
            hosted: Default::default(),
            mutations_blocked: Default::default(),
            saves: Default::default(),
        };
        let ask = serde_json::from_value(command(id, text)).unwrap();
        let allowed = host.ask(&ask).await.is_ok();
        host.ended(&result_line(id, id, "bash", false)).await;
        allowed
    };
    let on_core = format!("echo x > {}/last-panic.json", home.display());
    assert!(ask(None, "in_work", "echo x > own.txt").await);
    if lina_core::wire::landlock::available() {
        assert!(ask(Some(home.join("scratch/shell-rule")), "held", &on_core).await);
    }
    assert!(c.on_person().await.is_empty());
    assert!(!ask(None, "on_core", &on_core).await);
    let cards = c.on_person().await;
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["todo"]["approval"]["code"], "unkept");
}
