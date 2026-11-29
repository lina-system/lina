use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Url;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncWriteExt as _, Stdout};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::{Instant, MissedTickBehavior};
use uuid::Uuid;

use crate::bridge_round::{MAX_ACTIVE_ROUNDS, Round};
use crate::model::ModelClient;
use crate::protocol::bridge::{MAX_LINE_BYTES, Progress, ResultFrame, valid_id};
use crate::protocol::{Command, InterruptReason, ParentRequestKind, Route, Start, Update, now_ns};
use crate::turn::Worker;

mod input;

struct Active {
    turn_id: Option<String>,
    bridged: bool,
    cancel: Option<oneshot::Sender<()>>,
    pending: Option<ParentRequest>,
    round: Option<Round>,
    activity_ns: Option<u64>,
}

struct ParentRequest {
    kind: ParentRequestKind,
    request_id: Value,
    reply: oneshot::Sender<Value>,
}

struct Host {
    home: Option<PathBuf>,
    endpoint: Option<Url>,
    worker: Worker,
    tasks: JoinSet<()>,
    active: HashMap<String, Active>,
    completed_sessions: HashSet<String>,
    progress: u64,
    stdout: Stdout,
}

pub(crate) async fn run() -> io::Result<()> {
    let (input, mut commands) = mpsc::channel(1);
    std::thread::Builder::new()
        .name("turn-host-stdin".into())
        .spawn(move || input::read_lines(io::stdin().lock(), input))?;
    let (updates, mut output) = mpsc::channel(64);
    let home = std::env::var_os("HERMES_HOME").map(PathBuf::from);
    let secret = std::env::var("OPENAI_API_KEY")
        .ok()
        .filter(|value| !value.is_empty())
        .map(Arc::<str>::from);
    let model = Arc::new(ModelClient::new(secret.as_deref()).map_err(io::Error::other)?);
    let mut host = Host {
        home,
        endpoint: None,
        worker: Worker {
            model,
            secret,
            updates,
        },
        tasks: JoinSet::new(),
        active: HashMap::new(),
        completed_sessions: HashSet::new(),
        progress: 0,
        stdout: tokio::io::stdout(),
    };
    host.write(json!({
        "type": "hello", "host_pid": std::process::id(), "boot_id": Uuid::new_v4().simple().to_string(),
        "build_sha": env!("LINA_TURN_HOST_BUILD_SHA"), "cwd": std::env::current_dir()?,
        "capabilities": [crate::protocol::bridge::CAPABILITY],
        "hermes_home": host.home.as_ref().map_or_else(String::new, |path| path.to_string_lossy().into_owned())
    })).await?;
    let interval = std::env::var("HERMES_COMPUTE_HOST_HEARTBEAT_SECS")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
        .unwrap_or(Duration::from_secs(15));
    let period = interval.max(Duration::from_millis(1));
    let mut heartbeat = tokio::time::interval_at(Instant::now() + period, period);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let second = Duration::from_secs(1);
    let mut activity = tokio::time::interval_at(Instant::now() + second, second);
    activity.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut eof = false;
    let deadline = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(deadline);
    loop {
        if eof && host.active.is_empty() {
            break;
        }
        tokio::select! {
            line = commands.recv(), if !eof => {
                match line {
                    Some(input::Line::Frame(line)) => if host.command(&line).await? { break; },
                    Some(input::Line::Invalid) => host.write(json!({"type":"error","message":"incomplete or oversized frame"})).await?,
                    None => {
                        eof = true;
                        deadline.as_mut().reset(Instant::now() + Duration::from_secs(2));
                    }
                }
            }
            Some(update) = output.recv() => host.update(update).await?,
            Some(result) = host.tasks.join_next(), if !host.tasks.is_empty() => {
                result.map_err(io::Error::other)?;
            }
            _ = heartbeat.tick(), if !interval.is_zero() => host.heartbeat().await?,
            _ = activity.tick(), if !host.active.is_empty() => host.report_activity().await?,
            () = &mut deadline, if eof => break,
        }
    }
    Ok(())
}

impl Host {
    async fn write(&mut self, mut frame: Value) -> io::Result<()> {
        if !matches!(
            frame["type"].as_str(),
            Some("read_file.policy" | "iteration.summary" | "context.preflight" | "model.retry")
        ) {
            frame["host_ns"] = json!(now_ns());
        }
        if let Some(secret) = self.worker.secret.as_deref() {
            redact(&mut frame, secret);
        }
        let mut line = serde_json::to_vec(&frame)?;
        line.push(b'\n');
        self.stdout.write_all(&line).await?;
        self.stdout.flush().await
    }

    async fn heartbeat(&mut self) -> io::Result<()> {
        self.write(json!({
            "type": "hb", "active_turns": self.active.len(), "progress_counter": self.progress,
            "rss_mb": 0.0
        }))
        .await
    }

    async fn report_activity(&mut self) -> io::Result<()> {
        let frames: Vec<_> = self.active.iter().map(|(sid, turn)| json!({
            "type": "rpc", "sid": "", "message": {
                "jsonrpc": "2.0", "method": "compute_host.activity", "params": {
                    "session_id": sid, "turn_id": turn.turn_id, "activity_ns": turn.activity_ns
                }
            }
        })).collect();
        for frame in frames {
            self.write(frame).await?;
        }
        Ok(())
    }

    async fn command(&mut self, line: &[u8]) -> io::Result<bool> {
        if line.len() > MAX_LINE_BYTES && !input::large_control(line, false) {
            self.write(json!({"type":"error","message":"frame too large"}))
                .await?;
            return Ok(false);
        }
        let Ok(frame) = serde_json::from_slice::<Value>(line) else {
            self.write(json!({"type": "error", "message": "invalid json"}))
                .await?;
            return Ok(false);
        };
        if matches!(
            frame["type"].as_str(),
            Some("tool.result" | "tool.progress" | "tool.call")
        ) {
            self.bridge_input(&frame, line).await?;
            return Ok(false);
        }
        let command = match Command::from_frame(frame.clone()) {
            Ok(command) => command,
            Err(_) => {
                let invalid = if frame["type"] == "turn.start" {
                    json!({"type": "turn.error", "sid": frame["sid"], "request_id": frame["request_id"],
                           "reason": "ineligible_turn", "message": "invalid or missing turn plan"})
                } else {
                    json!({"type": "error", "request_id": frame["request_id"], "message": "invalid control frame"})
                };
                self.write(invalid).await?;
                return Ok(false);
            }
        };
        match command {
            Command::Start(start) => self.start(*start).await?,
            Command::Interrupt {
                route,
                turn_id,
                reason,
            } => {
                self.cancel(&route, turn_id.as_deref(), reason).await?;
            }
            Command::Respond { route, params } => {
                let failure = if !self.active.contains_key(&route.sid)
                    && !self.completed_sessions.contains(&route.sid)
                {
                    Some("session not found")
                } else if !params.is_object() {
                    Some("response params must be an object")
                } else {
                    None
                };
                let response = if let Some(message) = failure {
                    route.reply(
                        "respond.error",
                        Map::from_iter([("message".into(), json!(message))]),
                    )
                } else {
                    route.reply("respond.ack", Map::from_iter([("response".into(), json!({
                        "jsonrpc": "2.0", "id": route.request_id, "result": {"status": "expired"}
                    }))]))
                };
                self.write(response).await?;
            }
            Command::Control { route } => {
                self.write(route.reply(
                    "control.error",
                    Map::from_iter([(
                        "message".into(),
                        json!("control is unavailable on the Rust turn host"),
                    )]),
                ))
                .await?;
            }
            Command::ReadPolicyAck(route) => {
                self.acknowledge(ParentRequestKind::ReadPolicy, route, frame);
            }
            Command::IterationSummaryAck(route) => {
                self.acknowledge(ParentRequestKind::IterationSummary, route, frame);
            }
            Command::ContextPreflightAck(route) => {
                self.acknowledge(ParentRequestKind::ContextPreflight, route, frame);
            }
            Command::ModelRetryAck(route) => {
                self.acknowledge(ParentRequestKind::ModelRetry, route, frame);
            }
            Command::Shutdown { request_id } => {
                self.write(json!({"type": "shutdown.ack", "request_id": request_id}))
                    .await?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn bridge_input(&mut self, frame: &Value, line: &[u8]) -> io::Result<()> {
        let active = frame["sid"]
            .as_str()
            .and_then(|sid| self.active.get_mut(sid))
            .filter(|turn| turn.cancel.is_some());
        if let Some(turn) = active
            && let Some(round) = turn.round.as_mut()
            && frame["turn_id"].as_str() == Some(&round.turn_id.0)
            && frame["round_no"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                == Some(round.number.get())
        {
            use crate::bridge_round::BridgeError;
            let ready = match frame["type"].as_str() {
                Some("tool.result") if line.len() <= MAX_LINE_BYTES => ResultFrame::decode(line)
                    .ok_or(BridgeError::Invalid)
                    .and_then(|result| round.result(result, line.len())),
                Some("tool.progress") if line.len() <= MAX_LINE_BYTES => Progress::decode(line)
                    .ok_or(BridgeError::Invalid)
                    .and_then(|progress| round.progress(progress))
                    .map(|activity| {
                        if activity {
                            turn.activity_ns = Some(now_ns());
                        }
                        false
                    }),
                _ => Err(BridgeError::Invalid),
            };
            if !matches!(ready, Ok(false))
                && let Some(round) = turn.round.take()
            {
                round.finish(ready.is_ok());
            }
            return Ok(());
        }
        self.write(json!({"type":"error","message":"no matching tool bridge round"}))
            .await
    }

    fn acknowledge(&mut self, kind: ParentRequestKind, route: Route, frame: Value) {
        if let Some(turn) = self.active.get_mut(&route.sid)
            && frame["turn_id"].as_str() == turn.turn_id.as_deref()
            && turn.pending.as_ref().is_some_and(|request| {
                request.kind == kind && request.request_id == route.request_id
            })
            && let Some(request) = turn.pending.take()
        {
            drop(request.reply.send(frame));
        }
    }

    async fn start(&mut self, mut start: Start) -> io::Result<()> {
        let route = &start.route;
        let eligible = !route.sid.is_empty()
            && start.turn_plan.admitted_tools()
            && (start.turn_plan.tool_bridge.is_none()
                || (valid_id(&route.sid) && start.turn_id.as_deref().is_some_and(valid_id)))
            && start.cwd.is_absolute()
            && start.attached_images.is_empty()
            && start.terminal_backend.as_deref() == Some("local")
            && !start.turn_plan.model.is_empty()
            && start
                .profile_home
                .as_ref()
                .filter(|home| !home.as_os_str().is_empty())
                .is_none_or(|home| Some(home) == self.home.as_ref());
        if !eligible {
            return self
                .write(route.error(
                    "ineligible_turn",
                    "turn requires the scoped profile and a local text session",
                ))
                .await;
        }
        if self.active.contains_key(&route.sid) {
            return self
                .write(route.error("session_busy", "session busy"))
                .await;
        }
        let endpoint = match self.worker.model.endpoint(&start.turn_plan.base_url) {
            Ok(endpoint) => endpoint,
            Err(err) => {
                return self
                    .write(route.error("model_endpoint", &err.to_string()))
                    .await;
            }
        };
        if self
            .endpoint
            .as_ref()
            .is_some_and(|bound| bound != &endpoint)
        {
            return self
                .write(route.error(
                    "model_endpoint",
                    "host is bound to a different model endpoint",
                ))
                .await;
        }
        self.endpoint = Some(endpoint.clone());
        start
            .turn_id
            .get_or_insert_with(|| Uuid::new_v4().simple().to_string());
        let (cancel, cancelled) = oneshot::channel();
        self.active.insert(
            route.sid.clone(),
            Active {
                turn_id: start.turn_id.clone(),
                bridged: start.turn_plan.tool_bridge.is_some(),
                cancel: Some(cancel),
                pending: None,
                round: None,
                activity_ns: None,
            },
        );
        self.write(route.reply(
            "turn.started",
            Map::from_iter([("started_ns".into(), json!(now_ns()))]),
        ))
        .await?;
        let worker = Worker {
            model: Arc::clone(&self.worker.model),
            secret: self.worker.secret.clone(),
            updates: self.worker.updates.clone(),
        };
        self.tasks.spawn(worker.run(start, endpoint, cancelled));
        Ok(())
    }

    async fn cancel(
        &mut self,
        route: &Route,
        turn_id: Option<&str>,
        reason: Option<InterruptReason>,
    ) -> io::Result<()> {
        let applied_ns = self
            .active
            .get_mut(&route.sid)
            .filter(|turn| {
                let matches_turn = turn.turn_id.as_deref() == turn_id;
                if turn.bridged {
                    turn_id.is_some() && matches_turn && reason.is_some()
                } else {
                    turn_id.is_none() || matches_turn
                }
            })
            .and_then(|turn| {
                let cancel = turn.cancel.take()?;
                let applied_ns = now_ns();
                cancel.send(()).ok()?;
                // Signal the worker before closing the exchange so it settles as interrupted.
                turn.round = None;
                Some(applied_ns)
            });
        let mut fields = Map::from_iter([("applied".into(), json!(applied_ns.is_some()))]);
        if let Some(applied_ns) = applied_ns {
            fields.insert("applied_ns".into(), json!(applied_ns));
        }
        self.write(route.reply("interrupt.ack", fields)).await
    }

    async fn update(&mut self, update: Update) -> io::Result<()> {
        match update {
            Update::Frame(frame) => {
                let event = frame["message"]["params"]["type"].as_str();
                if event != Some("message.start")
                    && let Some(sid) = frame["sid"].as_str()
                    && let Some(turn) = self.active.get_mut(sid)
                {
                    turn.activity_ns = Some(now_ns());
                }
                self.write(frame).await
            }
            Update::Bridge { round, frames } => {
                if round.waiting()
                    && self.active.values().filter(|t| t.round.is_some()).count()
                        < MAX_ACTIVE_ROUNDS
                    && let Some(turn) = self.active.get_mut(&round.sid.0)
                    && turn.cancel.is_some()
                    && turn.turn_id.as_deref() == Some(&round.turn_id.0)
                    && turn.round.is_none()
                {
                    turn.round = Some(round);
                    for frame in frames {
                        self.stdout.write_all(&frame).await?;
                    }
                    self.stdout.flush().await?;
                }
                Ok(())
            }
            Update::ParentRequest {
                kind,
                route,
                frame,
                reply,
            } => {
                if let Some(turn) = self.active.get_mut(&route.sid)
                    && (turn.cancel.is_some()
                        || (kind == ParentRequestKind::ReadPolicy && frame["op"] == "redact"))
                {
                    turn.pending = Some(ParentRequest {
                        kind,
                        request_id: route.request_id,
                        reply,
                    });
                    self.write(frame).await?;
                }
                Ok(())
            }
            Update::Done { sid, frames } => {
                self.active.remove(&sid);
                self.completed_sessions.insert(sid);
                self.progress = self.progress.saturating_add(1);
                for frame in frames {
                    self.write(frame).await?;
                }
                Ok(())
            }
        }
    }
}

fn redact(value: &mut Value, secret: &str) {
    match value {
        Value::String(text) if text.contains(secret) => *text = text.replace(secret, "[REDACTED]"),
        Value::Array(items) => items.iter_mut().for_each(|item| redact(item, secret)),
        Value::Object(fields) => fields.values_mut().for_each(|item| redact(item, secret)),
        _ => {}
    }
}
