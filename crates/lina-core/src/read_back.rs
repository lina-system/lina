//! `lina-core data read-back --engine <lina-engine>`: shows that every served agent's conversation is
//! still there after the move to the engine (docs/core/engine.md). For each agent, its oldest and newest message are
//! found by search, and the real engine opens the conversation's stored lines and builds its next request. The store
//! is only read: the engine runs without it, and what it writes is dropped. Its model is a listener of this command
//! on 127.0.0.1 that answers every request with an error, so no model is called and nothing leaves the machine.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use std::{env, fs, process};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use deadpool_postgres::ClientWrapper;
use lina_core::wire::before;
use lina_core::wire::frame::{CommandEnv, Effort, Model, Open, Outcome, When};
use lina_core::wire::pump::{self, Launch, Report};
use lina_core::wire::session::Event;
use serde_json::Value;
use tokio::net::TcpListener;
use uuid::Uuid;

use crate::Error;

const AGENTS: &str = "SELECT a.agent_id, c.conversation_id FROM memory.agents AS a
        LEFT JOIN memory.conversations AS c ON c.agent_id = a.agent_id AND c.kind = 'app'
    WHERE a.model IS NOT NULL AND a.deleted_at IS NULL
    ORDER BY a.agent_id";

/// The messages a person reads in the conversation, in the store's order, as the next request carries them: every
/// user row and what complete and interrupted turns said.
const SAID: &str = "SELECT m.uid, m.content, m.forgotten_at IS NOT NULL
    FROM memory.messages AS m JOIN memory.turns AS t USING (turn_id)
    WHERE t.conversation_id = $1 AND m.content <> ''
        AND (m.role = 'user' OR (m.role = 'assistant' AND t.state IN ('complete', 'interrupted')))
    ORDER BY t.seq, m.message_id";

const LINES: &str = "SELECT line FROM memory.session_lines WHERE conversation_id = $1 ORDER BY seq";

const MODEL: &str = "read-back";
/// A message of fewer words than this may share all of them with more rows than search returns.
const DISTINCT: usize = 6;

struct Said {
    uid: String,
    text: String,
    forgotten: bool,
}

type Bodies = Arc<Mutex<Vec<Value>>>;

pub async fn run(flags: &[&str]) -> Result<(), Error> {
    let ["--engine", engine] = flags else {
        return Err(Error::Usage);
    };
    let engine = PathBuf::from(engine);
    let mut owner = crate::owner_store().await?;
    let bodies = Bodies::default();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}/v1", listener.local_addr()?);
    let app = Router::new().fallback(heard).with_state(bodies.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let dir = env::temp_dir().join(format!("lina-read-back-{}", process::id()));
    fs::create_dir_all(&dir)?;
    let read = read(&mut owner, &engine, &dir, &base_url, &bodies).await;
    // The engine's home is under it, so it goes whether or not the read-back got to its end.
    fs::remove_dir_all(&dir)?;
    let (agents, failed) = read?;
    println!("read-back: {agents} agents, {failed} checks failed");
    if failed > 0 {
        return Err(Error::Storage(format!("read-back: {failed} checks failed")));
    }
    Ok(())
}

/// How many agents were read and how many checks failed.
async fn read(
    owner: &mut ClientWrapper,
    engine: &Path,
    dir: &Path,
    base_url: &str,
    bodies: &Bodies,
) -> Result<(usize, usize), Error> {
    let mut failed = 0;
    let agents = owner.query(AGENTS, &[]).await?;
    for row in &agents {
        let agent: String = row.get(0);
        let Some(conversation) = row.get::<_, Option<Uuid>>(1) else {
            println!("{agent}: no app conversation");
            continue;
        };
        let reader = Reader {
            agent: &agent,
            conversation,
        };
        let checks = [
            reader.searched(owner).await?,
            reader.opened(owner, engine, dir, base_url, bodies).await?,
        ];
        let failures = checks.iter().filter(|passed| !**passed).count();
        println!("{agent}: {}", if failures == 0 { "pass" } else { "FAIL" });
        failed += failures;
    }
    Ok((agents.len(), failed))
}

/// Every request the engine sends is kept and refused: 400 is not retried, so the turn settles as failed at once.
async fn heard(State(bodies): State<Bodies>, body: String) -> StatusCode {
    let body = serde_json::from_str(&body).unwrap_or_default();
    bodies
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(body);
    StatusCode::BAD_REQUEST
}

struct Reader<'a> {
    agent: &'a str,
    conversation: Uuid,
}

impl Reader<'_> {
    async fn said(&self, owner: &mut ClientWrapper) -> Result<Vec<Said>, Error> {
        let rows = owner.query(SAID, &[&self.conversation]).await?;
        Ok(rows
            .iter()
            .map(|row| Said {
                uid: row.get(0),
                text: row.get(1),
                forgotten: row.get(2),
            })
            .collect())
    }

    /// The oldest and the newest message, each found by search as the agent searches. A forgotten message is not
    /// searchable, and a message of a few common words can sit below the hits search returns among the many rows
    /// that hold the same words; the nearest message beside either stands in for it.
    async fn searched(&self, owner: &mut ClientWrapper) -> Result<bool, Error> {
        let said = self.said(owner).await?;
        if said.is_empty() {
            println!("{}: no message to search for", self.agent);
            return Ok(true);
        }
        let transaction = owner.transaction().await?;
        transaction
            .query_one(
                "SELECT set_config('lina.agent_id', $1, true)",
                &[&self.agent],
            )
            .await?;
        let mut passed = true;
        let ends: [(&str, Vec<&Said>); 2] = [
            ("oldest", said.iter().collect()),
            ("newest", said.iter().rev().collect()),
        ];
        for (end, order) in ends {
            let mut found = None;
            for message in order {
                if message.forgotten {
                    println!(
                        "{}: {end} message {}: not searchable: forgotten",
                        self.agent, message.uid
                    );
                    continue;
                }
                let hit = before::found(&transaction, &message.uid, &message.text).await?;
                let terms = before::terms(&message.text);
                let common = !hit && terms.len() < DISTINCT;
                println!(
                    "{}: {end} message {} {} by search for {:?}",
                    self.agent,
                    message.uid,
                    match (hit, common) {
                        (true, _) => "found",
                        (false, true) => "not told apart: too few words",
                        (false, false) => "NOT found",
                    },
                    terms.join(" ")
                );
                if common {
                    continue;
                }
                found = Some(hit);
                break;
            }
            passed &= found.unwrap_or(false);
        }
        Ok(passed)
    }

    /// The stored entries must form one chain. Then the real engine starts on them and gets one `say`: it must change
    /// no stored line, its first line must follow the last stored entry, and its one request must carry the newest
    /// message and either the summary block or the oldest message.
    async fn opened(
        &self,
        owner: &mut ClientWrapper,
        engine: &Path,
        dir: &Path,
        base_url: &str,
        bodies: &Bodies,
    ) -> Result<bool, Error> {
        let agent = self.agent;
        let stored: Vec<String> = owner
            .query(LINES, &[&self.conversation])
            .await?
            .iter()
            .map(|row| row.get(0))
            .collect();
        if stored.is_empty() {
            println!("{agent}: engine: the conversation has no session lines");
            return Ok(false);
        }
        let entry = |line: &str| serde_json::from_str::<Value>(line).unwrap_or_default();
        // The engine reads the history back from the leaf through each parent and does not say when one is missing,
        // so a broken link would cut the history without an error.
        let broken = stored
            .iter()
            .skip(2)
            .scan(Value::Null, |parent, line| {
                let entry = entry(line);
                let linked = entry["parentId"] == *parent;
                *parent = entry["id"].clone();
                Some(linked)
            })
            .filter(|linked| !linked)
            .count();
        let last = (stored.len() > 2).then(|| entry(&stored[stored.len() - 1])["id"].clone());
        let summary = stored
            .get(2)
            .map(|line| entry(line))
            .filter(|first| first["type"] == "compaction")
            .map(|first| first["summary"].as_str().unwrap_or_default().to_owned());
        bodies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let mut launch = Launch::new(engine.to_path_buf(), dir.to_path_buf(), dir.join("home"));
        launch.args = vec!["lina".into()];
        let open = Open {
            system_prompt: String::new(),
            tools: Vec::new(),
            models: vec![Model {
                id: MODEL.to_owned(),
                api: "openai-completions".to_owned(),
                base_url: base_url.to_owned(),
                api_key: None,
                context_window: 1_000_000,
                max_output: 1024,
                reasoning: false,
                images: false,
            }],
            model: MODEL.to_owned(),
            effort: Effort::None,
            session: self.conversation.to_string(),
            mcp_servers: Vec::new(),
            tool_limit: 0,
            env: CommandEnv::default(),
            ended_lines: 0,
        };
        let (handle, mut reports) = pump::start(open, stored.clone(), launch)?;
        handle.say("read-back", When::Now, None);
        let (mut added, mut rewrote, mut settled, mut ended) = (Vec::new(), None, None, None);
        let _ = tokio::time::timeout(Duration::from_secs(120), async {
            while let Some(report) = reports.recv().await {
                match report {
                    Report::Event(Event::Line(line)) => added.push(line),
                    Report::Event(Event::Rewrite { from, .. }) => {
                        rewrote = Some(rewrote.map_or(from, |earlier: u64| earlier.min(from)));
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
            match broken {
                0 => format!(
                    "the {} stored entries form one chain",
                    stored.len().saturating_sub(2)
                ),
                n => format!("{n} stored entries do not follow the one before them"),
            },
        );
        let touched = rewrote.is_some_and(|from| from < stored.len() as u64);
        check(
            !touched,
            match rewrote {
                Some(from) => format!("a rewrite from line {from} of {}", stored.len()),
                None => format!("no rewrite of the {} stored lines", stored.len()),
            },
        );
        match (&settled, &ended) {
            (Some(Outcome::Failed(_) | Outcome::RateLimited { .. }), _) => {
                check(
                    true,
                    "the turn settled as failed at the refusing listener".to_owned(),
                );
            }
            (Some(outcome), _) => check(false, format!("the turn settled as {outcome:?}")),
            (None, Some(end)) => check(false, format!("the session ended: {}", end.name())),
            (None, None) => check(false, "the turn did not settle within 120 s".to_owned()),
        }
        let parent = added.first().map(|line| entry(line)["parentId"].clone());
        let expected = last.unwrap_or(Value::Null);
        check(
            parent.as_ref() == Some(&expected),
            match &parent {
                Some(parent) if *parent == expected => {
                    format!("its first new line follows {expected}, the last stored entry")
                }
                Some(parent) => format!("its first new line follows {parent}, not {expected}"),
                None => "it wrote no new line".to_owned(),
            },
        );
        let requests = bodies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let sent = requests.first().map(request_text).unwrap_or_default();
        check(
            requests.len() == 1,
            format!("{} request reached the listener", requests.len()),
        );
        let said = self.said(owner).await?;
        if let Some(newest) = said.last() {
            check(
                sent.contains(&newest.text),
                format!("the request carries the newest message {}", newest.uid),
            );
        }
        match (&summary, said.first()) {
            (Some(block), _) => check(
                sent.contains(block.as_str()),
                "the request carries the summary block".to_owned(),
            ),
            (None, Some(oldest)) => check(
                sent.contains(&oldest.text),
                format!("the request carries the oldest message {}", oldest.uid),
            ),
            (None, None) => {}
        }
        Ok(passed)
    }
}

fn request_text(body: &Value) -> String {
    let mut text = String::new();
    for message in body["messages"].as_array().into_iter().flatten() {
        match &message["content"] {
            Value::String(content) => text.push_str(content),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .for_each(|part| text.push_str(part)),
            _ => {}
        }
        text.push('\n');
    }
    text
}
