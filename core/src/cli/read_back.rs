use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use std::{env, fs, process};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use deadpool_postgres::ClientWrapper;
use lina_core::talk::before;
use lina_core::wire::frame::{CommandEnv, Effort, Model, Open, Outcome, When};
use lina_core::wire::pump::{self, Launch, Report};
use lina_core::wire::session::Event;
use serde_json::Value;
use tokio::net::TcpListener;
use uuid::Uuid;

use crate::{Error, owner_store, set_agent};

const AGENTS: &str = "SELECT a.agent_id, c.conversation_id FROM world.agents AS a \
    LEFT JOIN talk.conversations AS c ON c.agent_id = a.agent_id AND c.kind = 'app' \
    WHERE a.model IS NOT NULL AND a.deleted_at IS NULL ORDER BY a.agent_id";

const SAID: &str = "SELECT m.uid, m.content, m.forgotten_at IS NOT NULL \
    FROM talk.messages AS m JOIN talk.turns AS t USING (turn_id) \
    WHERE t.conversation_id = $1 AND m.content <> '' \
    AND (m.role = 'user' OR (m.role = 'assistant' AND t.state IN ('complete', 'interrupted'))) \
    ORDER BY t.seq, m.message_id";

const LINES: &str = "SELECT line FROM talk.session_lines WHERE conversation_id = $1 ORDER BY seq";
const MODEL: &str = "read-back";
/// Fewer distinct terms than this can fall below search's hit cap among common rows.
const DISTINCT: usize = 6;

type Bodies = Arc<Mutex<Vec<Value>>>;

pub async fn run(flags: &[&str]) -> Result<(), Error> {
    let ["--engine", engine] = flags else {
        return Err(Error::Usage);
    };
    let engine = PathBuf::from(engine);
    let mut owner = owner_store().await?;
    let bodies = Bodies::default();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}/v1", listener.local_addr()?);
    let app = Router::new().fallback(heard).with_state(bodies.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let dir = env::temp_dir().join(format!("lina-read-back-{}", process::id()));
    fs::create_dir_all(&dir)?;

    let read = async {
        let mut failed = 0;
        let agents = owner.query(AGENTS, &[]).await?;
        for row in &agents {
            let agent: String = row.get(0);
            let Some(conv) = row.get::<_, Option<Uuid>>(1) else {
                println!("{agent}: no app conversation");
                continue;
            };
            let failures = usize::from(!searched(&mut owner, &agent, conv).await?)
                + usize::from(
                    !opened(&mut owner, &agent, conv, &engine, &dir, &base_url, &bodies).await?,
                );
            println!("{agent}: {}", if failures == 0 { "pass" } else { "FAIL" });
            failed += failures;
        }
        Ok::<_, Error>((agents.len(), failed))
    }
    .await;

    fs::remove_dir_all(&dir)?;
    let (agents, failed) = read?;
    println!("read-back: {agents} agents, {failed} checks failed");
    if failed > 0 {
        return Err(Error::Storage(format!("read-back: {failed} checks failed")));
    }
    Ok(())
}

fn lock_bodies(bodies: &Bodies) -> std::sync::MutexGuard<'_, Vec<Value>> {
    bodies.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Answer 400 so the engine settles the turn immediately without retrying or leaving the machine.
async fn heard(State(bodies): State<Bodies>, body: String) -> StatusCode {
    lock_bodies(&bodies).push(serde_json::from_str(&body).unwrap_or_default());
    StatusCode::BAD_REQUEST
}

async fn query_said(
    owner: &mut ClientWrapper,
    conv: Uuid,
) -> Result<Vec<(String, String, bool)>, Error> {
    Ok(owner
        .query(SAID, &[&conv])
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

async fn searched(owner: &mut ClientWrapper, agent: &str, conv: Uuid) -> Result<bool, Error> {
    let said = query_said(owner, conv).await?;
    if said.is_empty() {
        println!("{agent}: no message to search for");
        return Ok(true);
    }
    let tx = owner.transaction().await?;
    set_agent(&tx, agent).await?;
    let mut passed = true;
    for (end, order) in [
        ("oldest", said.iter().collect::<Vec<_>>()),
        ("newest", said.iter().rev().collect::<Vec<_>>()),
    ] {
        let mut found = None;
        for (uid, text, forgotten) in order {
            if *forgotten {
                println!("{agent}: {end} message {uid}: not searchable: forgotten");
                continue;
            }
            let hit = before::found(&tx, uid, text).await?;
            let terms = before::terms(text);
            let common = !hit && terms.len() < DISTINCT;
            let status = match (hit, common) {
                (true, _) => "found",
                (false, true) => "not told apart: too few words",
                (false, false) => "NOT found",
            };
            println!(
                "{agent}: {end} message {uid} {status} by search for {:?}",
                terms.join(" ")
            );
            if !common {
                found = Some(hit);
                break;
            }
        }
        passed &= found.unwrap_or(false);
    }
    Ok(passed)
}

async fn opened(
    owner: &mut ClientWrapper,
    agent: &str,
    conv: Uuid,
    engine: &Path,
    dir: &Path,
    base_url: &str,
    bodies: &Bodies,
) -> Result<bool, Error> {
    let stored: Vec<String> = owner
        .query(LINES, &[&conv])
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    if stored.is_empty() {
        println!("{agent}: engine: the conversation has no session lines");
        return Ok(false);
    }
    let entry = |line: &str| serde_json::from_str::<Value>(line).unwrap_or_default();
    // Verify parentId links because the engine walks back from the leaf and silently truncates on gaps.
    let broken = stored
        .iter()
        .skip(2)
        .scan(Value::Null, |parent, line| {
            let e = entry(line);
            let linked = e["parentId"] == *parent;
            *parent = e["id"].clone();
            Some(linked)
        })
        .filter(|linked| !linked)
        .count();
    let last = (stored.len() > 2).then(|| entry(&stored[stored.len() - 1])["id"].clone());
    let summary = stored
        .get(2)
        .map(|l| entry(l))
        .filter(|f| f["type"] == "compaction")
        .map(|f| f["summary"].as_str().unwrap_or_default().to_owned());
    lock_bodies(bodies).clear();
    let mut launch = Launch::new(engine.to_path_buf(), dir.to_path_buf(), dir.join("home"));
    launch.args = vec!["lina".into()];
    let model = Model {
        id: MODEL.into(),
        api: "openai-completions".into(),
        base_url: base_url.into(),
        api_key: None,
        context_window: 1_000_000,
        max_output: 1024,
        reasoning: false,
        images: false,
    };
    let open = Open {
        system_prompt: String::new(),
        tools: Vec::new(),
        models: vec![model],
        model: MODEL.into(),
        effort: Effort::None,
        session: conv.to_string(),
        mcp_servers: Vec::new(),
        tool_limit: 0,
        result_max: lina_core::RESULT_MAX,
        env: CommandEnv::default(),
        write: None,
        round_limit: None,
        subagents: lina_core::talk::subagent::LIMITS,
        agents: Vec::new(),
        edit: Default::default(),
        compaction: false,
        worker_activity: false,
        worker_commands: false,
        browser: None,
        request_ids: false,
        async_jobs: false,
    };
    let (handle, mut reports) = pump::start(open, stored.clone(), launch)?;
    handle.say("read-back", When::Now, None);
    let (mut added, mut rewrote, mut settled, mut ended) = (Vec::new(), None, None, None);
    let _ = tokio::time::timeout(Duration::from_secs(120), async {
        while let Some(report) = reports.recv().await {
            match report {
                Report::Event(Event::Line(line)) => added.push(line),
                Report::Event(Event::Rewrite { from, .. }) => {
                    rewrote = Some(rewrote.map_or(from, |e: u64| e.min(from)))
                }
                Report::Event(Event::Settled { outcome, .. }) => {
                    settled = Some(outcome);
                    return;
                }
                Report::Event(_) => {}
                Report::End(end) => {
                    ended = Some(end);
                    return;
                }
            }
        }
    })
    .await;
    drop(handle);
    while let Some(report) = reports.recv().await {
        if let Report::End(_) = report {
            break;
        }
    }

    let mut passed = true;
    let mut check = |ok: bool, line: String| {
        println!("{agent}: engine: {}{line}", if ok { "" } else { "FAIL: " });
        passed &= ok;
    };
    check(
        broken == 0,
        if broken == 0 {
            format!(
                "the {} stored entries form one chain",
                stored.len().saturating_sub(2)
            )
        } else {
            format!("{broken} stored entries do not follow the one before them")
        },
    );
    check(
        !rewrote.is_some_and(|from| from < stored.len() as u64),
        match rewrote {
            Some(from) => format!("a rewrite from line {from} of {}", stored.len()),
            None => format!("no rewrite of the {} stored lines", stored.len()),
        },
    );
    match (&settled, &ended) {
        (Some(Outcome::Failed(_) | Outcome::RateLimited { .. }), _) => {
            check(
                true,
                "the turn settled as failed at the refusing listener".into(),
            );
        }
        (Some(o), _) => check(false, format!("the turn settled as {o:?}")),
        (None, Some(e)) => check(false, format!("the session ended: {}", e.name())),
        (None, None) => check(false, "the turn did not settle within 120 s".into()),
    }
    let parent = added.first().map(|l| entry(l)["parentId"].clone());
    let expected = last.unwrap_or(Value::Null);
    check(
        parent.as_ref() == Some(&expected),
        match &parent {
            Some(p) if *p == expected => {
                format!("its first new line follows {expected}, the last stored entry")
            }
            Some(p) => format!("its first new line follows {p}, not {expected}"),
            None => "it wrote no new line".into(),
        },
    );
    let requests = lock_bodies(bodies).clone();
    let sent = requests.first().map(request_text).unwrap_or_default();
    check(
        requests.len() == 1,
        format!("{} request reached the listener", requests.len()),
    );
    let said = query_said(owner, conv).await?;
    if let Some((uid, text, _)) = said.last() {
        check(
            sent.contains(text.as_str()),
            format!("the request carries the newest message {uid}"),
        );
    }
    match (&summary, said.first()) {
        (Some(block), _) => check(
            sent.contains(block.as_str()),
            "the request carries the summary block".into(),
        ),
        (None, Some((uid, text, _))) => check(
            sent.contains(text.as_str()),
            format!("the request carries the oldest message {uid}"),
        ),
        (None, None) => {}
    }
    Ok(passed)
}

fn request_text(body: &Value) -> String {
    let mut text = String::new();
    for msg in body["messages"].as_array().into_iter().flatten() {
        match &msg["content"] {
            Value::String(s) => text.push_str(s),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .for_each(|p| text.push_str(p)),
            _ => {}
        }
        text.push('\n');
    }
    text
}
