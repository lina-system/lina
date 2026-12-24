//! Each call's verdict is stored with the call, names its rule by a stable id, and reads back as a short label
//! (lina#586).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use lina_core::Tools;
use lina_core::nodes;
use lina_core::store::{AgentId, Store};
use lina_core::wire::frame::Verdict;
use lina_core::wire::landlock;
use lina_core::wire::servers::Access;

use super::*;
use crate::crash_recovery::{counting_tools, new_host, seed_turn};

/// The engine's line that made these calls, which the history lists them from.
pub(super) fn made(id: &str, calls: &[(&str, &str)]) -> Value {
    let content: Vec<Value> = calls
        .iter()
        .map(|(call, tool)| json!({"type": "toolCall", "id": call, "name": tool, "arguments": {}}))
        .collect();
    line_frame(
        json!({"type": "message", "id": id, "message": {"role": "assistant", "content": content}}),
    )
}

/// The decision the history names for each call, by call id, over the messages of one turn.
pub(super) fn decisions(history: &Value, answer: &str) -> Vec<(String, Option<i64>)> {
    history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["content"] == answer)
        .flat_map(|m| m["tools"].as_array().cloned().unwrap_or_default())
        .map(|t| {
            (
                t["call_id"].as_str().unwrap().to_owned(),
                t["decision"].as_i64(),
            )
        })
        .collect()
}

pub(super) async fn decision(c: &TurnCtx, id: i64) -> Value {
    let (status, row) = exchange(client().get(format!("{}/decisions/{id}", api(&c.core)))).await;
    assert_eq!(status, 200, "{row}");
    row
}

fn outside(name: &str) -> std::path::PathBuf {
    let dir = fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("lina-{name}-{}", Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    dir
}

#[tokio::test]
async fn the_history_names_each_calls_decision_whose_read_gives_its_rule_and_label() {
    let c = TurnCtx::new("verdict_read").await;
    let dir = outside("verdict-read");
    fs::create_dir(dir.join(".ssh")).unwrap();
    let (config, notes) = (dir.join(".ssh/config"), dir.join("notes.md"));
    fs::write(&config, "Host old\n").unwrap();
    let page = Path::new("https://example.com/ok");
    let same = |id| ask(id, "web_search", json!({"q": "same"}), "read", None);
    let written = if landlock::available() {
        "policy.bash.scratch_held"
    } else {
        "policy.kept.copy"
    };
    let calls = [
        ("free", "web_search", "policy.free_tool"),
        ("page", "fetch", "policy.read.allowed"),
        ("look", "bash", "policy.bash.read_only"),
        ("make", "bash", written),
        ("note", "write", "policy.write.allowed"),
        ("config", "write", "policy.kept.copy"),
        ("list", "work_list", "policy.host_tool"),
        ("wipe", "bash", "policy.block.hard_line"),
        ("lost", "write", "policy.block.no_targets"),
        ("same-1", "web_search", "policy.free_tool"),
        ("same-2", "web_search", "policy.free_tool"),
        ("same-3", "web_search", "policy.free_tool"),
        ("same-4", "web_search", "policy.block.repeated"),
    ];
    let named: Vec<(&str, &str)> = calls.iter().map(|(id, tool, _)| (*id, *tool)).collect();
    let write = |id, path: &Path| {
        let args = json!({"path": path, "content": "new"});
        ask(id, "write", args, "write", Some(&[path]))
    };
    let stream = c
        .post(&awaiting(&json!([
            made("made-1", &named),
            ask("free", "web_search", json!({"q": "rust"}), "read", None),
            ask("page", "fetch", json!({"url": page}), "read", Some(&[page])),
            command("look", "echo hello"),
            command("make", "printf x > note.txt"),
            write("note", &notes),
            write("config", &config),
            tool_call("list", "work_list", json!({})),
            command("wipe", "rm -rf /"),
            ask("lost", "write", json!({"path": "a.md"}), "write", None),
            same("same-1"),
            same("same-2"),
            same("same-3"),
            same("same-4"),
            answer_frame("said-1", None, "First.")
        ])))
        .await;
    let turn = c.settled(1).await[0].0;

    let history = c.history().await;
    let listed = decisions(&history, "First.");
    assert_eq!(listed.len(), calls.len(), "{history}");
    for (call, _, rule) in &calls {
        let id = listed
            .iter()
            .find(|(id, _)| id == call)
            .and_then(|(_, decision)| *decision)
            .unwrap_or_else(|| panic!("no decision for {call}: {listed:?}"));
        let row = decision(&c, id).await;
        assert_eq!(row["evidence"]["rule"], *rule, "{call}: {row}");
        assert_eq!(row["evidence"]["turn"], turn.to_string(), "{call}");
        assert!(
            row["label"].as_str().is_some_and(|l| !l.trim().is_empty()),
            "{call} has no label: {row}"
        );
        assert!(row.get("guard").is_none(), "{call}: {row}");
        // The label is read on open: the history carries the id alone.
        assert!(!history.to_string().contains(row["label"].as_str().unwrap()));
    }

    // The verdict stays out of what the turn sends and of the notices.
    let (status, notices) = exchange(client().get(format!("{}/notices", api(&c.core)))).await;
    assert_eq!((status, &notices["notices"]), (200, &json!([])));
    let sent = format!("{stream:?}");
    assert!(
        !sent.contains("policy.") && !sent.contains("decision"),
        "{sent}"
    );

    // A guard below the rules that refused the allowed call reads back beside the rule.
    let page_id = listed.iter().find(|(id, _)| id == "page").unwrap().1;
    c.owner
        .execute(
            "INSERT INTO permissions.decisions (agent_id, kind, what, choice, evidence)
             VALUES ('alpha', 'guarded', 'fetch', 'refused before its first step',
                jsonb_build_object('guard', 'browser.private_address', 'allowed', $1::bigint))",
            &[&page_id],
        )
        .await
        .unwrap();
    let row = decision(&c, page_id.unwrap()).await;
    assert_eq!(
        (&row["evidence"]["rule"], &row["guard"]),
        (
            &json!("policy.read.allowed"),
            &json!("browser.private_address")
        )
    );

    // The model may use a call id again, in a later turn or in a subagent: each call keeps its own verdict.
    let mut sub_ask = ask("sub-ask", "search", json!({"query": "notes"}), "read", None);
    let mut sub_call = tool_call("sub-call", "search", json!({"query": "notes"}));
    for frame in [&mut sub_ask, &mut sub_call] {
        frame["call"] = json!("page");
        frame["subagent"] = json!(true);
    }
    c.post(&awaiting(&json!([
        made("made-2", &[("page", "bash")]),
        command("page", "echo again"),
        json!({"type": "wait", "for": "verdict"}),
        sub_ask,
        json!({"type": "wait", "for": "verdict"}),
        sub_call,
        answer_frame("said-2", None, "Second.")
    ])))
    .await;
    c.settled(2).await;
    let history = c.history().await;
    assert_eq!(decisions(&history, "First."), listed);
    let second = decisions(&history, "Second.");
    assert_eq!(second.len(), 1, "{history}");
    let row = decision(&c, second[0].1.unwrap()).await;
    assert_eq!(row["evidence"]["rule"], "policy.bash.read_only");
    let of_subagent: Vec<String> = c
        .col(
            "SELECT evidence ->> 'rule' FROM permissions.decisions
             WHERE evidence ->> 'call' = 'page' AND evidence ->> 'subagent' = 'true'",
            &[],
        )
        .await;
    assert_eq!(
        of_subagent,
        ["policy.host_tool"],
        "the ask and its call share one verdict"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_call_id_used_twice_in_one_turn_gives_each_call_its_own_verdict() {
    let c = TurnCtx::new("verdict_reused_id").await;
    let (mut read, mut wipe) = (command("read", "echo a"), command("wipe", "rm -rf /"));
    for frame in [&mut read, &mut wipe] {
        frame["call"] = json!("same");
    }
    c.post(&awaiting(&json!([
        made("made-1", &[("same", "bash")]),
        read,
        json!({"type": "wait", "for": "verdict"}),
        made("made-2", &[("same", "bash")]),
        wipe,
        answer_frame("said", None, "Done.")
    ])))
    .await;
    assert_eq!(c.answer("read")["verdict"], "allow");
    assert_eq!(c.answer("wipe")["verdict"], "block");
    let mut rules = Vec::new();
    for (_, id) in decisions(&c.history().await, "Done.") {
        let row = decision(&c, id.expect("each call names its decision")).await;
        rules.push(row["evidence"]["rule"].as_str().unwrap().to_owned());
    }
    assert_eq!(rules, ["policy.bash.read_only", "policy.block.hard_line"]);
}

/// The paths a chat with a scratch folder does not reach on a machine that holds commands to it.
#[tokio::test]
async fn a_call_let_through_with_no_hold_names_its_rule() {
    let database = support::database("engine_turn_verdict_paths");
    alpha(&database);
    database.lina_core(&["agent", "set", "alpha", "--mcp-servers", "files"]);
    let owner = owner_client(&database).await;
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let agent = AgentId::new("alpha");
    let (conversation, turn) = (Uuid::new_v4(), Uuid::new_v4());
    seed_turn(&owner, "alpha", conversation, turn, "app", "running").await;
    store
        .shared(async |tx| {
            nodes::machine_invite(tx, "files.invalid", &agent, "join", WAIT).await?;
            nodes::machine_join(tx, "join", "test-only-verdicts").await
        })
        .await
        .unwrap()
        .unwrap();
    let dir = outside("verdict-paths");
    // A snapshot leaves the core's own folder out, so a command there has nothing to keep.
    let home = dir.join("home");
    let (own, work) = (home.join("notes"), dir.join("work"));
    fs::create_dir_all(&own).unwrap();
    fs::create_dir_all(work.join("data")).unwrap();
    fs::write(work.join("data/a.txt"), "a").unwrap();

    let host = |workdir: &Path| {
        let tools = Tools::new(home.clone(), WAIT);
        let mut host = new_host(
            &store,
            &agent,
            conversation,
            turn,
            tools,
            workdir.to_owned(),
            home.clone(),
        );
        let access = Access {
            secrets: Vec::new(),
            session: None,
        };
        host.servers.insert("files".to_owned(), access);
        host
    };
    let mut served = ask("mcp", "list_files", json!({}), "read", Some(&[]));
    served["server"] = json!("files");
    for (workdir, frame, rule) in [
        (&own, served, "policy.mcp.read"),
        (
            &own,
            command("touch", "touch new.txt"),
            "policy.bash.allowed",
        ),
        (
            &own,
            command("copy", "scp notes.md files.invalid:/srv/notes/"),
            "policy.ssh.own_host_copy",
        ),
        (
            &own,
            command("nothing", "rm -rf missing"),
            "policy.kept.nothing",
        ),
        (&work, command("kept", "rm -rf data"), "policy.kept.copy"),
    ] {
        let call = frame["call"].as_str().unwrap().to_owned();
        let verdict: Verdict = host(workdir)
            .ask(&serde_json::from_value(frame).unwrap())
            .await
            .into();
        assert!(matches!(verdict, Verdict::Allow), "{call}: {verdict:?}");
        let rules: Vec<String> = col(
            &owner,
            "SELECT evidence ->> 'rule' FROM permissions.decisions
             WHERE evidence ->> 'call' = $1 AND evidence ->> 'turn' = $2",
            &[&call, &turn.to_string()],
        )
        .await;
        assert_eq!(rules, [rule], "{call}");
    }
    if landlock::available() {
        let mut held = host(&own);
        held.scratch = Some(work.clone());
        for (frame, rule) in [
            (command("held", "touch new.txt"), "policy.bash.scratch_held"),
            (
                command("held-copy", "scp notes.md files.invalid:/srv/notes/"),
                "policy.ssh.own_host_copy",
            ),
        ] {
            let call = frame["call"].as_str().unwrap().to_owned();
            let verdict: Verdict = held
                .ask(&serde_json::from_value(frame).unwrap())
                .await
                .into();
            assert!(matches!(verdict, Verdict::Allow), "{call}: {verdict:?}");
            let stored: String = scalar(
                &owner,
                "SELECT evidence ->> 'rule' FROM permissions.decisions WHERE evidence ->> 'call' = $1",
                &[&call],
            )
            .await;
            assert_eq!(stored, rule, "{call}");
        }
    }
    for (call, change, rule) in [
        (
            "removed",
            "UPDATE world.agents SET mcp_servers = '{}' WHERE agent_id = 'alpha'",
            "policy.block.mcp_removed",
        ),
        (
            "unread",
            "REVOKE SELECT ON world.agents FROM lina_app",
            "policy.block.mcp_unread",
        ),
    ] {
        owner.batch_execute(change).await.unwrap();
        let mut frame = ask("mcp", "list_files", json!({}), "read", Some(&[]));
        frame["id"] = json!(call);
        frame["call"] = json!(call);
        frame["server"] = json!("files");
        let verdict: Verdict = host(&own)
            .ask(&serde_json::from_value(frame).unwrap())
            .await
            .into();
        assert!(
            matches!(verdict, Verdict::Block { .. }),
            "{call}: {verdict:?}"
        );
        let stored: String = scalar(
            &owner,
            "SELECT evidence ->> 'rule' FROM permissions.decisions WHERE evidence ->> 'call' = $1",
            &[&call],
        )
        .await;
        assert_eq!(stored, rule, "{call}");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn an_approved_call_names_the_approval_it_ran_on() {
    let c = TurnCtx::with_server("verdict_approved", &[], crate::server::owner_args).await;
    let (carded, questioned) = ("chmod 777 carded", "chmod 777 questioned");
    c.post(&awaiting(&json!([command("asked", carded)]))).await;
    let waits: Value = c
        .scalar(
            "SELECT to_jsonb(d) FROM permissions.decisions AS d WHERE evidence ->> 'call' = 'asked'",
            &[],
        )
        .await;
    assert_eq!(waits["evidence"]["rule"], "approval.asked");
    // The row outlives what the card asked about, so the words stay on the card.
    assert!(!waits.to_string().contains(carded), "{waits}");
    unkept::answer(&c, &c.on_person().await[0], "approve").await;
    let question = json!({"question": "May I open it?", "act": {"command": questioned}, "choices": ["Yes", "No"],
        "yes": "Yes", "recommend": "No", "reason": "It is shared."});
    c.post(&awaiting(&json!([tool_call("q", "clarify", question)])))
        .await;
    unkept::answer(&c, &c.on_person().await[0], "Yes").await;
    c.post(&awaiting(&json!([
        made("made", &[("card", "bash"), ("yes", "bash")]),
        command("card", carded),
        command("yes", questioned),
        answer_frame("said", None, "Opened.")
    ])))
    .await;
    let listed = decisions(&c.history().await, "Opened.");
    assert_eq!(listed.len(), 2, "{listed:?}");
    let answered: i64 = c
        .scalar(
            "SELECT decision_id FROM permissions.decisions WHERE kind = 'approval_answer'",
            &[],
        )
        .await;
    for (call, id) in listed {
        assert_eq!(c.answer(&call)["verdict"], "allow", "{call}");
        let row = decision(&c, id.unwrap()).await;
        assert!(row["label"].is_string(), "{row}");
        let evidence = &row["evidence"];
        if call == "card" {
            assert_eq!(evidence["rule"], "approval.grant");
            assert_eq!(evidence["answer_id"], answered);
        } else {
            assert_eq!(evidence["rule"], "approval.act_grant");
            let granted: String = c
                .scalar(
                    "SELECT content_version FROM permissions.call_grants WHERE summary = $1",
                    &[&questioned],
                )
                .await;
            assert_eq!(evidence["grant_key"], granted);
        }
    }
}

/// A detached subagent's engine numbers its calls on its own, so its verdicts never stand for the turn's calls.
#[tokio::test]
async fn a_detached_subagents_call_names_its_rule_as_a_subagents() {
    let c = TurnCtx::new("verdict_detached").await;
    let task = awaiting(&json!([
        ask("bg-ask", "web_search", json!({"q": "notes"}), "read", None),
        tool_call("bg-call", "search", json!({"query": "notes"})),
        answer_frame("bg-said", None, "Found.")
    ]));
    c.stand_in.next(&[
        json!({"type": "detach_task", "id": "d", "call": "d", "label": "Look", "task": task, "context": ""}),
        json!({"type": "wait", "for": "detach_accepted"}),
        answer_frame("said", None, "Started."),
    ]);
    c.post("Look in the background.").await;
    let origin = c.turns().await[0].0.to_string();
    for (call, rule) in [
        ("bg-ask", "policy.free_tool"),
        ("bg-call", "policy.host_tool"),
    ] {
        wait_until("the subagent's verdict was never stored", async || {
            let rules: Vec<String> = c
                .col(
                    "SELECT evidence ->> 'rule' FROM permissions.decisions
                     WHERE evidence ->> 'call' = $1 AND evidence ->> 'turn' = $2 AND evidence ->> 'subagent' = 'true'",
                    &[&call, &origin],
                )
                .await;
            (rules == [rule]).then_some(())
        })
        .await;
    }
}

const GRANTED: &str = "chmod 777 granted";

/// A chat whose person approved [`GRANTED`], and the turn that asked.
async fn granted(name: &str) -> (TurnCtx, Store, Uuid, Uuid) {
    let c = TurnCtx::with_server(name, &[], crate::server::owner_args).await;
    c.post(&awaiting(&json!([command("asked", GRANTED)]))).await;
    unkept::answer(&c, &c.on_person().await[0], "approve").await;
    let store = Store::connect(&c.database.app_dsn(), 2).await.unwrap();
    let conversation = c
        .scalar("SELECT conversation_id FROM talk.turns LIMIT 1", &[])
        .await;
    let turn = c.turns().await[0].0;
    (c, store, conversation, turn)
}

/// The kind and the rule of each verdict stored for a call.
async fn stored(c: &TurnCtx, call: &str) -> Vec<String> {
    c.col(
        "SELECT kind || ' ' || (evidence ->> 'rule') FROM permissions.decisions
         WHERE evidence ->> 'call' = $1 ORDER BY decision_id",
        &[&call],
    )
    .await
}

#[tokio::test]
async fn a_call_stopped_while_it_is_staged_stores_only_that_it_did_not_run() {
    let (c, store, conversation, turn) = granted("verdict_stopped").await;
    let agent = AgentId::new("alpha");
    let ran = Arc::new(AtomicUsize::new(0));
    let host = new_host(
        &store,
        &agent,
        conversation,
        turn,
        counting_tools(&c.core.home, Arc::clone(&ran)),
        c.core.home.clone(),
        c.core.home.clone(),
    );
    c.owner
        .batch_execute(
            "CREATE FUNCTION talk.hold_stage() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 PERFORM pg_advisory_xact_lock(58601);
                 RETURN NEW;
             END $$;
             CREATE TRIGGER hold_stage BEFORE INSERT ON talk.tool_calls
                 FOR EACH ROW EXECUTE FUNCTION talk.hold_stage();",
        )
        .await
        .unwrap();
    // An earlier call's result fails to save while this one waits inside its staging.
    let stop = async || {
        wait_until("the call never reached its staging", async || {
            c.scalar::<bool>(
                "SELECT EXISTS (SELECT FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
                    WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted)",
                &[],
            )
            .await
            .then_some(())
        })
        .await;
        host.mutations_blocked.store(true, Ordering::SeqCst);
        c.owner
            .batch_execute("SELECT pg_advisory_unlock(58601)")
            .await
            .unwrap();
    };
    let hold = async || {
        host.mutations_blocked.store(false, Ordering::SeqCst);
        c.owner
            .batch_execute("SELECT pg_advisory_lock(58601)")
            .await
            .unwrap();
    };

    let hosted = serde_json::from_value(tool_call("hosted", "mutate_target", json!({}))).unwrap();
    hold().await;
    let ((_, is_error), ()) = tokio::join!(host.tool_call(&hosted), stop());
    assert!(is_error);
    assert_eq!(ran.load(Ordering::SeqCst), 0);

    let asked = serde_json::from_value(command("approved", GRANTED)).unwrap();
    hold().await;
    let (verdict, ()) = tokio::join!(host.ask(&asked), stop());
    let verdict: Verdict = verdict.into();
    assert!(matches!(verdict, Verdict::Block { .. }), "{verdict:?}");

    for call in ["hosted", "approved"] {
        assert_eq!(
            stored(&c, call).await,
            ["blocked policy.block.unsaved_result"],
            "{call}"
        );
    }
    let staged: i64 = c
        .scalar(
            "SELECT count(*) FROM talk.tool_calls WHERE call_id IN ('hosted', 'approved')",
            &[],
        )
        .await;
    let unused: i64 = c
        .scalar(
            "SELECT count(*) FROM permissions.call_grants WHERE used_at IS NULL",
            &[],
        )
        .await;
    assert_eq!(
        (staged, unused),
        (0, 1),
        "the approval is still there to use"
    );
}

#[tokio::test]
async fn a_failed_dispatch_update_never_leaves_two_verdicts_for_a_call() {
    let (c, store, conversation, turn) = granted("verdict_dispatch").await;
    let agent = AgentId::new("alpha");
    let ran = Arc::new(AtomicUsize::new(0));
    let host = new_host(
        &store,
        &agent,
        conversation,
        turn,
        counting_tools(&c.core.home, Arc::clone(&ran)),
        c.core.home.clone(),
        c.core.home.clone(),
    );
    c.owner
        .batch_execute(
            "CREATE FUNCTION talk.fail_dispatch() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 RAISE EXCEPTION 'simulated dispatch update failure';
             END $$;
             CREATE TRIGGER fail_dispatch BEFORE UPDATE OF dispatch ON talk.tool_calls
                 FOR EACH ROW EXECUTE FUNCTION talk.fail_dispatch();",
        )
        .await
        .unwrap();
    let verdict_of = |allowed: bool, rule: &str| {
        if allowed {
            format!("allowed {rule}")
        } else {
            "blocked policy.block.unrecorded".to_owned()
        }
    };

    let hosted = serde_json::from_value(tool_call("hosted", "mutate_target", json!({}))).unwrap();
    let (_, is_error) = host.tool_call(&hosted).await;
    assert_eq!(ran.load(Ordering::SeqCst), usize::from(!is_error));
    assert_eq!(
        stored(&c, "hosted").await,
        [verdict_of(!is_error, "policy.host_tool")]
    );

    host.mutations_blocked.store(false, Ordering::SeqCst);
    let asked = serde_json::from_value(command("approved", GRANTED)).unwrap();
    let verdict: Verdict = host.ask(&asked).await.into();
    let allowed = matches!(verdict, Verdict::Allow);
    assert_eq!(
        stored(&c, "approved").await,
        [verdict_of(allowed, "approval.grant")]
    );
}

/// A subagent's search is let through at its ask, so a later refusal of the same call adds no second verdict.
#[tokio::test]
async fn a_subagents_search_refused_after_its_ask_keeps_its_one_verdict() {
    let c = TurnCtx::new("verdict_subagent_once").await;
    let go = c.stand_in.home.join("go");
    let mut sub_ask = ask("sub-ask", "search", json!({"query": "notes"}), "read", None);
    let mut sub_call = tool_call("sub-call", "search", json!({"query": "notes"}));
    for frame in [&mut sub_ask, &mut sub_call] {
        frame["call"] = json!("sub");
        frame["subagent"] = json!(true);
    }
    let message = awaiting(&json!([
        sub_ask,
        json!({"type": "wait", "for": "verdict"}),
        json!({"type": "wait", "file": go}),
        sub_call,
        answer_frame("said", None, "Done.")
    ]));
    let answered = |id: &str| c.stand_in.sent().iter().any(|f| f["id"] == id);
    let talking = c.post(&message);
    tokio::pin!(talking);
    wait_talking(
        &mut talking,
        || answered("sub-ask"),
        "the ask had no verdict",
    )
    .await;
    c.owner
        .batch_execute("REVOKE EXECUTE ON FUNCTION memory.forget_mark() FROM lina_app")
        .await
        .unwrap();
    fs::write(&go, "").unwrap();
    // The turn may end as soon as the search has its result.
    tokio::select! {
        _ = &mut talking => {}
        () = wait_until("the search had no result", async || {
            answered("sub-call").then_some(())
        }) => {}
    }
    assert_eq!(c.answer("sub-call")["is_error"], true);
    assert_eq!(stored(&c, "sub").await, ["allowed policy.host_tool"]);
}

#[tokio::test]
async fn a_call_whose_verdict_cannot_be_stored_does_not_run() {
    let c = TurnCtx::new("verdict_unstored").await;
    let dir = outside("verdict-unstored");
    let notes = dir.join("notes.md");
    c.owner
        .batch_execute(
            "ALTER TABLE permissions.decisions ADD CONSTRAINT fail_verdict CHECK (kind NOT IN ('allowed', 'kept'))",
        )
        .await
        .unwrap();
    let page = Path::new("https://example.com/ok");
    let mut hosted = ask("hosted", "search", json!({"query": "notes"}), "read", None);
    hosted["subagent"] = json!(true);
    let asks = ["free", "page", "look", "make", "note", "hosted"];
    c.post(&awaiting(&json!([
        ask("free", "web_search", json!({"q": "rust"}), "read", None),
        ask("page", "fetch", json!({"url": page}), "read", Some(&[page])),
        command("look", "echo hello"),
        command("make", "printf x > note.txt"),
        ask(
            "note",
            "write",
            json!({"path": notes, "content": "new"}),
            "write",
            Some(&[&notes])
        ),
        hosted,
        tool_call("todo", "todo_open", json!({"what": "Read the notes"})),
    ])))
    .await;
    for id in asks {
        assert_eq!(c.answer(id)["verdict"], "block", "{id}");
    }
    assert_eq!(c.answer("todo")["is_error"], true);
    assert_eq!(
        c.scalar::<i64>(
            "SELECT count(*) FROM goals.todos WHERE what = 'Read the notes'",
            &[]
        )
        .await,
        0
    );
    let stored: Vec<String> = c
        .col(
            "SELECT DISTINCT evidence ->> 'rule' FROM permissions.decisions WHERE kind = 'blocked' AND evidence ->> 'call' <> 'make'",
            &[],
        )
        .await;
    assert_eq!(stored, ["policy.block.unrecorded"]);
    // Where nothing holds the terminal, a command that may write runs on a copy unless the person approved it. The copy's
    // verdict cannot be stored either, so the command asks, and the row of its card says that nothing was sent.
    let (verdict, card) = if landlock::available() {
        ("blocked policy.block.unrecorded", None)
    } else {
        (
            "blocked approval.asked",
            Some("make done not_sent approval"),
        )
    };
    assert_eq!(self::stored(&c, "make").await, [verdict]);

    // The tool itself is never entered, and no row says the call was staged.
    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let agent = AgentId::new("alpha");
    let conversation = c
        .scalar("SELECT conversation_id FROM talk.turns LIMIT 1", &[])
        .await;
    let ran = Arc::new(AtomicUsize::new(0));
    let host = new_host(
        &store,
        &agent,
        conversation,
        c.turns().await[0].0,
        counting_tools(&c.core.home, Arc::clone(&ran)),
        dir.clone(),
        c.core.home.clone(),
    );
    let call = tool_call("effect", "mutate_target", json!({}));
    let (_, is_error) = host.tool_call(&serde_json::from_value(call).unwrap()).await;
    assert!(is_error);
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    let rows: Vec<String> = c
        .col(
            "SELECT concat_ws(' ', call_id, state, dispatch, question ->> 'kind')
             FROM talk.tool_calls WHERE call_id = ANY($1) ORDER BY call_id",
            &[&vec!["note", "make", "todo", "effect"]],
        )
        .await;
    assert_eq!(rows, Vec::from_iter(card));
    let work = c.core.home.join("work").join(conversation.to_string());
    assert!(work.is_dir());
    assert!(!work.join("note.txt").exists());
    assert!(!notes.exists());
    fs::remove_dir_all(dir).unwrap();
}
