//! Standing area-of-responsibility invariants, RLS, routing, prompt precedence,
//! existing-goal isolation, and World-off behavior (lina#1633).

use lina_core::goals::{self, GoalTitle, NewTodo, OpenedBy, handoff};
use lina_core::intake::{self, IntakeConfig, IntakeRequest, Source};
use lina_core::store::{AgentId, Store};
use lina_core::world::responsibilities::{
    self, OwnerIntent, ResolvedBy, ServedAgent, SetRequest, classify_standing_request,
};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

async fn seed_agent(owner: &Client, id: &str, name: &str, specialty: &str, persona: &str) {
    owner
        .execute(
            "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
             VALUES ($1, $2, $3, $4, 'test-model', 'medium', 'UTC', 4000)
             ON CONFLICT (agent_id) DO NOTHING",
            &[&id, &name, &specialty, &persona],
        )
        .await
        .unwrap();
}

async fn set_lead(owner: &Client, id: &str) {
    owner
        .execute(
            "INSERT INTO world.person (singleton, lina_agent) VALUES (true, $1)
             ON CONFLICT (singleton) DO UPDATE SET lina_agent = EXCLUDED.lina_agent",
            &[&id],
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn schema_enforces_one_default_per_scope_and_owner_only_writes() {
    let (db, owner) = open_owner("resp_schema_rls").await;
    seed_agent(&owner, "muse", "Muse", "Music", "Loves vinyl records.").await;
    seed_agent(&owner, "beta", "Beta", "General", "Speaks plainly.").await;

    let muse_view = responsibilities::assign(
        &mut { connect(&db.owner_dsn()).await },
        &SetRequest {
            area: "Accounts",
            scope: None,
            label: Some("Accounts"),
            keywords: Some(&["statement".into(), "ledger".into()]),
            agent_id: "muse",
            make_default: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(muse_view.area, "accounts");
    assert_eq!(muse_view.scope, "default");
    assert_eq!(muse_view.default_agent.as_deref(), Some("muse"));

    // Raw SQL cannot insert a second default for the same (area, scope).
    let dup = owner
        .execute(
            "INSERT INTO world.responsibilities (area, scope, agent_id, is_default)
             VALUES ('accounts', 'default', 'beta', true)",
            &[],
        )
        .await;
    assert_eq!(err_code(dup), SqlState::UNIQUE_VIOLATION);

    // Different scope holds its own independent default.
    let work_view = responsibilities::assign(
        &mut { connect(&db.owner_dsn()).await },
        &SetRequest {
            area: "accounts",
            scope: Some("work"),
            label: Some("Work Accounts"),
            keywords: Some(&["statement".into()]),
            agent_id: "beta",
            make_default: Some(true),
        },
    )
    .await
    .unwrap();
    assert_eq!(work_view.default_agent.as_deref(), Some("beta"));

    // Foreign key rejects unknown agents.
    let fk = owner
        .execute(
            "INSERT INTO world.responsibilities (area, scope, agent_id, is_default)
             VALUES ('accounts', 'default', 'ghost', false)",
            &[],
        )
        .await;
    assert_eq!(err_code(fk), SqlState::FOREIGN_KEY_VIOLATION);

    // lina_app reads team assignments across agents but cannot write.
    let beta_app = agent(&db, "beta").await;
    let rows = q3::<String, String, bool>(
        &beta_app,
        "SELECT area, agent_id, is_default FROM world.responsibilities WHERE scope = 'default' ORDER BY agent_id",
        &[],
    )
    .await;
    assert_eq!(rows, vec![("accounts".into(), "muse".into(), true)]);
    assert_refused(
        &beta_app,
        "UPDATE world.responsibilities SET agent_id = 'beta'",
        SqlState::INSUFFICIENT_PRIVILEGE,
    )
    .await;
    assert_refused(
        &beta_app,
        "INSERT INTO world.responsibility_areas (area, scope, label) VALUES ('x', 'default', 'X')",
        SqlState::INSUFFICIENT_PRIVILEGE,
    )
    .await;
    assert_refused(
        &beta_app,
        "DELETE FROM world.responsibilities WHERE area = 'accounts'",
        SqlState::INSUFFICIENT_PRIVILEGE,
    )
    .await;
}

#[tokio::test]
async fn persona_and_summary_cannot_override_assignment_and_music_history_survives_restart() {
    let (db, owner) = open_owner("resp_persona_restart").await;
    let music_persona = "You adore jazz vinyl and cello suites.";
    let old_accounts_persona = "I am the accounts specialist who handles all statements.";
    seed_agent(&owner, "muse", "Muse", "Music", music_persona).await;
    seed_agent(
        &owner,
        "ledger",
        "Ledger",
        "Accounts specialist",
        old_accounts_persona,
    )
    .await;
    set_lead(&owner, "ledger").await;

    // Seed muse's musical preference page and prior conversation history.
    owner
        .execute(
            "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person, compiled_at)
             VALUES ('tastes:music@muse', 'muse', 'person', 'Music', 'Prefers Bill Evans and late-night vinyl.', 'owner', now())",
            &[],
        )
        .await
        .unwrap();
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let conv_id = Uuid::new_v4();
    let music_turn = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
             VALUES ($1, 'muse', 'app', 'stale prompt', '[]'::jsonb)",
            &[&conv_id],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'muse', $2, 'complete', 'test-model', 'medium')",
            &[&music_turn, &conv_id],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts)
             VALUES ('msg-music-1', 'agent', 'muse', $1, $1, $2, 'user', 'owner', 'agent', 'Spin Sunday jazz again.', encode(sha256(convert_to('Spin Sunday jazz again.', 'UTF8')), 'hex'), now())",
            &[&conv_id.to_string(), &music_turn],
        )
        .await
        .unwrap();

    // Seed a summary on ledger claiming ledger still handles accounts.
    let ledger_conv = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, summary, prompt_rules)
             VALUES ($1, 'ledger', 'app', '', 'Ledger handles all accounts and monthly statements.', '[]'::jsonb)",
            &[&ledger_conv],
        )
        .await
        .unwrap();

    // Assign accounts to muse while World is explicitly off.
    let world_on: bool = one(&owner, "SELECT world.is_enabled()", &[]).await;
    assert!(!world_on);
    let mut own = connect(&db.owner_dsn()).await;
    responsibilities::assign(
        &mut own,
        &SetRequest {
            area: "accounts",
            scope: None,
            label: Some("Accounts"),
            keywords: Some(&["statement".into(), "invoice".into(), "accounts".into()]),
            agent_id: "muse",
            make_default: Some(true),
        },
    )
    .await
    .unwrap();

    // Unaddressed statement routes to muse, not ledger, leaving the original message verbatim.
    let statement_text = "Check October's bank statement against the receipts.";
    let req = IntakeRequest {
        request_key: "unaddr-1".into(),
        agent: String::new(),
        source: Source::Owner,
        sender: "owner".into(),
        text: statement_text.into(),
        outside: None,
        reply_to: None,
        thread_key: None,
        is_bot: false,
        kind: None,
        size: None,
    };
    let decision = intake::receive(&store, &req, &IntakeConfig::default())
        .await
        .unwrap();
    assert_eq!(decision.agent, "muse");
    assert_eq!(decision.assigned_agent.as_deref(), Some("muse"));
    assert!(decision.reason.contains("responsibility:accounts"));

    // Owner's original writing in talk.messages is byte-for-byte intact.
    let stored_msg: String = one(
        &owner,
        "SELECT content FROM talk.messages WHERE conversation_id = $1 AND role = 'user' AND content LIKE '%October%' ORDER BY message_id DESC LIMIT 1",
        &[&conv_id.to_string()],
    )
    .await;
    assert!(stored_msg.ends_with(statement_text), "got: {stored_msg}");

    // Stored system prompt refreshes on muse (and ledger) via real prompt_note / keep_prompt path,
    // superseding any persona/summary title without mutating persona.
    let muse = AgentId::new("muse");
    let ledger = AgentId::new("ledger");
    store
        .scoped(&muse, async |tx| {
            let note = responsibilities::prompt_note(tx, &muse).await?.unwrap();
            assert!(note.contains("Your current areas: Accounts (default)."));
            assert!(note.contains("supersede any past job title in your persona or summaries"));
            Ok(())
        })
        .await
        .unwrap();
    store
        .scoped(&ledger, async |tx| {
            let note = responsibilities::prompt_note(tx, &ledger).await?.unwrap();
            assert!(note.contains("Your current areas: none."));
            assert!(note.contains("Current defaults held by others: Accounts: muse."));
            Ok(())
        })
        .await
        .unwrap();
    // Fresh conversation creation through intake writes the authoritative note after persona.
    let fresh_conv = store
        .scoped(&AgentId::new("muse"), async |tx| {
            let row = tx
                .query_one(
                    "SELECT system_prompt FROM talk.conversations WHERE conversation_id = $1",
                    &[&conv_id],
                )
                .await?;
            Ok(row.get::<_, String>(0))
        })
        .await
        .unwrap();
    assert!(!fresh_conv.is_empty());
    let fresh_agent_req = IntakeRequest {
        request_key: "prompt-check-1".into(),
        agent: "fresh".into(),
        source: Source::Owner,
        sender: "owner".into(),
        text: "Say hello".into(),
        outside: None,
        reply_to: None,
        thread_key: None,
        is_bot: false,
        kind: None,
        size: None,
    };
    seed_agent(&owner, "fresh", "Fresh", "Music", music_persona).await;
    intake::receive(&store, &fresh_agent_req, &IntakeConfig::default())
        .await
        .unwrap();
    let fresh_sys: String = one(
        &owner,
        "SELECT system_prompt FROM talk.conversations WHERE agent_id = 'fresh' AND kind = 'app'",
        &[],
    )
    .await;
    assert!(fresh_sys.contains(music_persona));
    assert!(fresh_sys.contains("Current defaults held by others: Accounts: muse."));
    assert!(
        fresh_sys.find("Current standing areas of responsibility:") > fresh_sys.find(music_persona)
    );

    // Simulate restart by dropping Store and opening a fresh connection pool.
    drop(store);
    let restarted = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let persona_after: String = one(
        &owner,
        "SELECT persona FROM world.agents WHERE agent_id = 'muse'",
        &[],
    )
    .await;
    assert_eq!(persona_after, music_persona);
    let music_page: String = one(
        &owner,
        "SELECT compiled_truth FROM memory.pages WHERE slug = 'tastes:music@muse'",
        &[],
    )
    .await;
    assert!(music_page.contains("Bill Evans"));
    let music_history: i64 = count_of(
        &owner,
        "SELECT count(*) FROM talk.messages WHERE uid = 'msg-music-1' AND content = 'Spin Sunday jazz again.'",
        &[],
    )
    .await;
    assert_eq!(music_history, 1);
    let res = restarted
        .shared(async |tx| {
            responsibilities::resolve_for_text(tx, "Check November statements", None).await
        })
        .await
        .unwrap();
    assert_eq!(res.agent_id.as_deref(), Some("muse"));
    assert_eq!(res.by, ResolvedBy::AreaDefault);
}

#[tokio::test]
async fn multiple_areas_shared_coverage_no_displacement_and_lead_fallback() {
    let (db, owner) = open_owner("resp_multi_fallback").await;
    seed_agent(&owner, "muse", "Muse", "Music", "Loves music.").await;
    seed_agent(&owner, "beta", "Beta", "General", "Direct.").await;
    seed_agent(&owner, "lead", "Lead", "Coordinator", "Coordinates work.").await;
    set_lead(&owner, "lead").await;
    let mut own = connect(&db.owner_dsn()).await;

    // Assign several areas to muse.
    for (area, kw) in [("accounts", "statement"), ("scheduling", "calendar")] {
        responsibilities::assign(
            &mut own,
            &SetRequest {
                area,
                scope: None,
                label: None,
                keywords: Some(&[kw.into()]),
                agent_id: "muse",
                make_default: None,
            },
        )
        .await
        .unwrap();
    }
    // Adding a second agent with omitted default or explicit false must not displace muse.
    let shared = responsibilities::assign(
        &mut own,
        &SetRequest {
            area: "accounts",
            scope: None,
            label: None,
            keywords: None,
            agent_id: "beta",
            make_default: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(shared.default_agent.as_deref(), Some("muse"));
    assert_eq!(shared.agents, vec!["muse".to_owned(), "beta".to_owned()]);
    assert_eq!(shared.keywords, vec!["statement".to_owned()]);

    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let req = IntakeRequest {
        request_key: "single-goal-1".into(),
        agent: String::new(),
        source: Source::Owner,
        sender: "owner".into(),
        text: "Review the November statement".into(),
        outside: None,
        reply_to: None,
        thread_key: Some("acct-thread-1".into()),
        is_bot: false,
        kind: None,
        size: None,
    };
    let dec = intake::receive(&store, &req, &IntakeConfig::default())
        .await
        .unwrap();
    assert_eq!(dec.agent, "muse");
    let goals_count: i64 = count_of(&owner, "SELECT count(*) FROM goals.goals", &[]).await;
    let turns_count: i64 = count_of(&owner, "SELECT count(*) FROM talk.turns", &[]).await;
    assert_eq!(goals_count, 0);
    assert_eq!(turns_count, 1);

    // Owner standing instruction check: one-off, unclear, third-party, and non-assignment statements never displace muse.
    let areas = store
        .shared(async |tx| responsibilities::list_areas(tx).await)
        .await
        .unwrap();
    let known = store
        .shared(async |tx| responsibilities::served_agents(tx).await)
        .await
        .unwrap();
    assert_eq!(
        classify_standing_request("Check just this one statement.", &areas, "beta", &known),
        OwnerIntent::OneOff
    );
    assert_eq!(
        classify_standing_request("Maybe handle future statements?", &areas, "beta", &known),
        OwnerIntent::Unclear
    );
    assert_eq!(
        classify_standing_request(
            "From now on, Muse handles accounts.",
            &areas,
            "beta",
            &known
        ),
        OwnerIntent::Unclear
    );
    assert_eq!(
        classify_standing_request(
            "Use larger text for future statements.",
            &areas,
            "beta",
            &known,
        ),
        OwnerIntent::Unclear
    );
    assert_eq!(
        classify_standing_request(
            "Handle future statements from now on.",
            &areas,
            "beta",
            &known,
        ),
        OwnerIntent::SetStandingDefault {
            area: "accounts".into(),
            scope: "default".into(),
        }
    );
    assert_eq!(
        classify_standing_request(
            "From now on, Beta handles accounts.",
            &areas,
            "beta",
            &[
                ServedAgent {
                    id: "muse".into(),
                    name: "Muse".into(),
                },
                ServedAgent {
                    id: "beta".into(),
                    name: "Beta".into(),
                },
            ],
        ),
        OwnerIntent::SetStandingDefault {
            area: "accounts".into(),
            scope: "default".into(),
        }
    );

    // Deactivating the specialist falls back to the active lead without losing area metadata.
    owner
        .execute(
            "UPDATE world.agents SET model = NULL WHERE agent_id = 'muse'",
            &[],
        )
        .await
        .unwrap();
    let fallback = store
        .shared(async |tx| {
            responsibilities::resolve_for_text(tx, "Check December statement", None).await
        })
        .await
        .unwrap();
    assert_eq!(fallback.agent_id.as_deref(), Some("lead"));
    assert_eq!(fallback.area.as_deref(), Some("accounts"));
    assert_eq!(fallback.by, ResolvedBy::ActiveLead);

    // Removing active lead leaves the request unassigned.
    owner
        .execute(
            "UPDATE world.agents SET deleted_at = now() WHERE agent_id = 'lead'",
            &[],
        )
        .await
        .unwrap();
    let unassigned = store
        .shared(async |tx| {
            responsibilities::resolve_for_text(tx, "Check January statement", None).await
        })
        .await
        .unwrap();
    assert_eq!(unassigned.agent_id, None);
    assert_eq!(unassigned.by, ResolvedBy::Unassigned);

    // Retrying an already-committed unaddressed intake key still returns its existing decision
    // even after the default specialist and active lead are gone.
    let retry = intake::receive(&store, &req, &IntakeConfig::default())
        .await
        .unwrap();
    assert!(retry.deduplicated);
    assert_eq!(retry.decision_id, dec.decision_id);
    assert_eq!(retry.agent, "muse");
}

#[tokio::test]
async fn changing_default_preserves_existing_goal_holds_approvals_and_grants_no_access() {
    let (db, owner) = open_owner("resp_goal_and_access").await;
    seed_agent(&owner, "muse", "Muse", "Music", "Loves music.").await;
    seed_agent(&owner, "beta", "Beta", "General", "Speaks plainly.").await;
    owner
        .execute(
            "UPDATE world.agents SET mcp_servers = ARRAY['bank-mcp'] WHERE agent_id = 'muse'",
            &[],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person, compiled_at)
             VALUES ('private:bank@muse', 'muse', 'person', 'Private bank note', 'Secret ledger credential note.', 'owner', now())",
            &[],
        )
        .await
        .unwrap();

    let mut own = connect(&db.owner_dsn()).await;
    responsibilities::assign(
        &mut own,
        &SetRequest {
            area: "accounts",
            scope: None,
            label: Some("Accounts"),
            keywords: Some(&["statement".into()]),
            agent_id: "muse",
            make_default: Some(true),
        },
    )
    .await
    .unwrap();

    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let muse = AgentId::new("muse");
    let (goal_id, question_id, approval_id) = store
        .scoped(&muse, async |tx| {
            let taker = handoff::taker(tx, &muse).await?.unwrap();
            let goal = handoff::hand(
                tx,
                &taker,
                handoff::Handed {
                    title: GoalTitle::parse("Reconcile October statement").unwrap(),
                    direction: "Check October bank statement.",
                    purpose: Some("accounts"),
                    area: None,
                },
            )
            .await?;
            let q = goals::todo_open(
                tx,
                &muse,
                NewTodo {
                    goal: Some(goal),
                    task: None,
                    what: "Which account number applies?",
                    why: "Two statements arrived.",
                    recommend: "",
                    material: "",
                    once_key: Some("acct-q-1"),
                    options: &[],
                    due: None,
                    judgement: false,
                    held: true,
                    opened_by: OpenedBy::Agent,
                },
            )
            .await?
            .unwrap();
            let app = goals::todo_open(
                tx,
                &muse,
                NewTodo {
                    goal: Some(goal),
                    task: None,
                    what: "Approve sending reconciliation",
                    why: "Outward send.",
                    recommend: "",
                    material: "",
                    once_key: Some("outward:acct-1"),
                    options: &["approve".into(), "reject".into()],
                    due: None,
                    judgement: true,
                    held: false,
                    opened_by: OpenedBy::Agent,
                },
            )
            .await?
            .unwrap();
            Ok((goal.0, q.0, app.0))
        })
        .await
        .unwrap();

    // Change standing default for accounts from muse to beta (World still off).
    let world_on: bool = one(&owner, "SELECT world.is_enabled()", &[]).await;
    assert!(!world_on);
    let promoted = responsibilities::assign(
        &mut own,
        &SetRequest {
            area: "accounts",
            scope: None,
            label: None,
            keywords: None,
            agent_id: "beta",
            make_default: Some(true),
        },
    )
    .await
    .unwrap();
    assert_eq!(promoted.default_agent.as_deref(), Some("beta"));

    // Existing goal, pending question, hold, and approval stay attached to muse.
    let goal_agent: String = one(
        &owner,
        "SELECT agent FROM goals.goals WHERE goal_id = $1",
        &[&goal_id],
    )
    .await;
    assert_eq!(goal_agent, "muse");
    let (q_keeper, q_held): (String, bool) = r2(
        &owner,
        "SELECT keeper, shown_at IS NULL FROM goals.todos WHERE todo_id = $1",
        &[&question_id],
    )
    .await;
    assert_eq!((q_keeper.as_str(), q_held), ("muse", true));
    let app_keeper: String = one(
        &owner,
        "SELECT keeper FROM goals.todos WHERE todo_id = $1",
        &[&approval_id],
    )
    .await;
    assert_eq!(app_keeper, "muse");

    // A correction naming the existing goal still routes to that goal and muse.
    let correction = IntakeRequest {
        request_key: "corr-goal-1".into(),
        agent: "muse".into(),
        source: Source::Owner,
        sender: "owner".into(),
        text: format!("Correction for goal:{goal_id}: include the amended October PDF."),
        outside: None,
        reply_to: None,
        thread_key: None,
        is_bot: false,
        kind: None,
        size: None,
    };
    let corr_dec = intake::receive(&store, &correction, &IntakeConfig::default())
        .await
        .unwrap();
    assert_eq!(corr_dec.target_id, Some(goal_id));
    assert_eq!(
        one::<String>(
            &owner,
            "SELECT agent FROM goals.goals WHERE goal_id = $1",
            &[&goal_id],
        )
        .await,
        "muse"
    );

    // Changing area grants beta zero MCP tools and zero private memory access.
    let beta_mcp: Vec<String> = one(
        &owner,
        "SELECT mcp_servers FROM world.agents WHERE agent_id = 'beta'",
        &[],
    )
    .await;
    assert!(beta_mcp.is_empty());
    let beta_app = agent(&db, "beta").await;
    let leaked_pages: i64 = count_of(
        &beta_app,
        "SELECT count(*) FROM memory.pages WHERE slug = 'private:bank@muse'",
        &[],
    )
    .await;
    assert_eq!(leaked_pages, 0);
}
