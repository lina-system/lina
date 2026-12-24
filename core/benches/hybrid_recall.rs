//! Opt-in deterministic hybrid recall and index cutover benchmark (lina#1630).
//!
//! Uses only synthetic text and orthogonal mock vectors, with a self-hosted timing stand-in engine
//! (`--stand-in-engine`) so it runs without building `lina-agent-runtime` and reaches no live
//! service. How to run it: docs/core/bench.md.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lina_cognition::recall::{Hit as CogHit, Session as CogSession};
use lina_core::store::{AgentId, Store};
use lina_mock_magpie as magpie;
use lina_mock_magpie::{Embed, Magpie, Request};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio_postgres::Client;

#[allow(dead_code, reason = "the benchmark uses a subset of the test helpers")]
#[path = "../tests/server/mod.rs"]
mod server;
#[allow(dead_code, reason = "the benchmark uses a subset of the test helpers")]
#[path = "../tests/support/mod.rs"]
mod support;

const M1024: &str = "m1024";
const M2048: &str = "m2048";
const WAIT_LIMIT: Duration = Duration::from_secs(60);
const MAX_LIMIT: i32 = 50;
const ROUND_AXIS_BASE: usize = 100;

/// Exact `HITS` query from `core/src/adapters/tools/search.rs` so plans/rows match production search.
const HITS_SQL: &str = "SELECT ref, kind, to_char(at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), grade, text
    FROM memory.search($1, $2::text::vector, $3, $4) AS hit
    WHERE $2 IS NULL OR hit.kind NOT IN ('msg', 'line', 'page', 'sum')
       OR EXISTS (SELECT FROM unnest($1::text[]) AS word
                  WHERE memory.term(word) <> '' AND strpos(memory.fold(hit.text), memory.term(word)) > 0)
       OR EXISTS (SELECT FROM {table} AS e
                  WHERE e.kind = hit.kind AND e.model = $3 AND e.item_id = CASE hit.kind
                      WHEN 'msg' THEN (SELECT message_id FROM talk.messages WHERE uid = substr(hit.ref, 5))
                      WHEN 'page' THEN (SELECT page_id FROM memory.pages WHERE slug = substr(hit.ref, 6))
                      WHEN 'line' THEN substr(hit.ref, 6)::bigint
                      WHEN 'sum' THEN substr(hit.ref, 5)::bigint END
                    AND (e.embedding <=> $2::text::{column}) < 1)";

#[derive(Clone)]
struct Options {
    small_corpus: usize,
    large_corpus: usize,
    rounds: usize,
    warmup: usize,
    delay_ms: u64,
    json: Option<PathBuf>,
    compare: Option<PathBuf>,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = String>) -> Self {
        let mut o = Self {
            small_corpus: 200,
            large_corpus: 5000,
            rounds: 20,
            warmup: 2,
            delay_ms: 40,
            json: None,
            compare: None,
        };
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next()
                    .unwrap_or_else(|| usage(&format!("{arg} needs a value")))
            };
            let count = |v: String| -> usize {
                v.parse()
                    .unwrap_or_else(|_| usage(&format!("{v:?} is not a count")))
            };
            let millis = |v: String| -> u64 {
                v.parse()
                    .unwrap_or_else(|_| usage(&format!("{v:?} is not milliseconds")))
            };
            match arg.as_str() {
                "--bench" => {}
                "--small-corpus" => o.small_corpus = count(value()),
                "--large-corpus" => o.large_corpus = count(value()),
                "--rounds" => o.rounds = count(value()),
                "--warmup" => o.warmup = count(value()),
                "--delay-ms" => o.delay_ms = millis(value()),
                "--json" => o.json = Some(value().into()),
                "--compare" => o.compare = Some(value().into()),
                other => usage(&format!("unknown argument {other:?}")),
            }
        }
        if o.rounds == 0 {
            usage("--rounds must be at least 1");
        }
        if ROUND_AXIS_BASE + o.warmup + o.rounds > 200 {
            usage("--warmup + --rounds must fit within round axes 100..199 (<= 100)");
        }
        if o.large_corpus < o.small_corpus {
            usage("--large-corpus must be >= --small-corpus");
        }
        o
    }
}

fn usage(problem: &str) -> ! {
    eprintln!(
        "hybrid_recall: {problem}\n\
         usage: hybrid_recall [--small-corpus N] [--large-corpus N] [--rounds N] [--warmup N] \
         [--delay-ms N] [--json PATH] [--compare PATH]"
    );
    process::exit(2);
}

fn unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn basis(width: usize, axis: usize) -> Vec<f32> {
    let mut v = vec![0.0_f32; width];
    v[axis] = 1.0;
    v
}

fn near(width: usize, axis: usize, other: usize) -> Vec<f32> {
    // Exact unit vector: 0.96^2 + 0.28^2 = 1.0, cosine distance 0.04 (< 1).
    let mut v = vec![0.0_f32; width];
    v[axis] = 0.96;
    v[other] = 0.28;
    v
}

fn vec_text(v: &[f32]) -> String {
    let parts: Vec<String> = v.iter().map(f32::to_string).collect();
    format!("[{}]", parts.join(","))
}

fn sha256_hex(s: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(s.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn extract_tag(text: &str) -> Option<String> {
    let start = text.find("[bench:")?;
    let rest = &text[start + 7..];
    let end = rest.find(']')?;
    Some(rest[..end].to_owned())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StandInCmd {
    query: String,
    limit: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StandInRecord {
    tag: String,
    query: String,
    tool_result_text: String,
    whole_search_ms: f64,
    next_request_ms: f64,
    tool_call_unix_ns: u64,
    tool_result_unix_ns: u64,
    followup_unix_ns: u64,
}

/// Self-hosted v1 wire stand-in engine executed via `--stand-in-engine <timing_dir> <cmd_dir>`.
fn run_stand_in_mode(mut args: impl Iterator<Item = String>) -> ! {
    let timing_dir = PathBuf::from(args.next().unwrap_or_else(|| process::exit(2)));
    let cmd_dir = PathBuf::from(args.next().unwrap_or_else(|| process::exit(2)));
    let _ = fs::create_dir_all(&timing_dir);
    let mut stdout = std::io::stdout().lock();
    let emit = |out: &mut std::io::StdoutLock<'_>, v: &Value| {
        let _ = writeln!(out, "{v}");
        let _ = out.flush();
    };
    emit(&mut stdout, &json!({"type": "hello", "version": 1}));
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut buf = String::new();
    let mut pending: Option<(String, String, Instant, u64)> = None;
    let mut says = 0u32;

    loop {
        buf.clear();
        match reader.read_line(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(frame) = serde_json::from_str::<Value>(&buf) else {
            continue;
        };
        match frame["type"].as_str() {
            Some("say") => {
                says += 1;
                let text = frame["text"].as_str().unwrap_or_default();
                let Some(tag) = extract_tag(text) else {
                    emit(
                        &mut stdout,
                        &json!({"type": "settled", "says": says, "outcome": "completed"}),
                    );
                    says = 0;
                    continue;
                };
                let cmd_path = cmd_dir.join(format!("{tag}.json"));
                let cmd: StandInCmd = fs::read_to_string(&cmd_path)
                    .ok()
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .unwrap_or(StandInCmd {
                        query: "missing-cmd".into(),
                        limit: 10,
                    });
                let tc_line = json!({
                    "type": "message",
                    "id": format!("tc-{tag}"),
                    "message": {
                        "role": "assistant",
                        "timestamp": 1,
                        "content": [{
                            "type": "toolCall",
                            "id": format!("call-{tag}"),
                            "name": "search",
                            "arguments": {"query": cmd.query, "limit": cmd.limit}
                        }]
                    }
                });
                emit(
                    &mut stdout,
                    &json!({"type": "line", "line": tc_line.to_string()}),
                );
                let tool_call_i = Instant::now();
                let tool_call_u = unix_ns();
                emit(
                    &mut stdout,
                    &json!({
                        "type": "tool_call",
                        "id": format!("call-{tag}"),
                        "call": format!("call-{tag}"),
                        "tool": "search",
                        "arguments": {"query": cmd.query, "limit": cmd.limit}
                    }),
                );
                pending = Some((tag, cmd.query, tool_call_i, tool_call_u));
            }
            Some("tool_result") => {
                let result_i = Instant::now();
                let result_u = unix_ns();
                let Some((tag, query, call_i, call_u)) = pending.take() else {
                    continue;
                };
                let result_text = frame["text"].as_str().unwrap_or_default().to_owned();
                let tr_line = json!({
                    "type": "message",
                    "id": format!("tr-{tag}"),
                    "message": {
                        "role": "toolResult",
                        "toolCallId": format!("call-{tag}"),
                        "toolName": "search",
                        "content": [{"type": "text", "text": "ok"}],
                        "isError": false
                    }
                });
                emit(
                    &mut stdout,
                    &json!({"type": "line", "line": tr_line.to_string()}),
                );
                let ans_line = json!({
                    "type": "message",
                    "id": format!("ans-{tag}"),
                    "message": {
                        "role": "assistant",
                        "content": [{"type": "text", "text": "Done."}]
                    }
                });
                emit(
                    &mut stdout,
                    &json!({"type": "line", "line": ans_line.to_string()}),
                );
                let followup_i = Instant::now();
                let followup_u = unix_ns();
                emit(
                    &mut stdout,
                    &json!({"type": "settled", "says": says, "outcome": "completed"}),
                );
                says = 0;

                let rec = StandInRecord {
                    tag: tag.clone(),
                    query,
                    tool_result_text: result_text,
                    whole_search_ms: result_i.saturating_duration_since(call_i).as_secs_f64()
                        * 1000.0,
                    next_request_ms: followup_i.saturating_duration_since(result_i).as_secs_f64()
                        * 1000.0,
                    tool_call_unix_ns: call_u,
                    tool_result_unix_ns: result_u,
                    followup_unix_ns: followup_u,
                };
                let tmp = timing_dir.join(format!("{tag}.json.tmp"));
                let dst = timing_dir.join(format!("{tag}.json"));
                if let Ok(bytes) = serde_json::to_vec(&rec)
                    && fs::write(&tmp, bytes).is_ok()
                {
                    let _ = fs::rename(&tmp, &dst);
                }
            }
            _ => {}
        }
    }
    process::exit(0);
}

fn write_stand_in_script(dir: &Path, timing_dir: &Path, cmd_dir: &Path) -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let script = dir.join("stand-in-engine.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nexec '{}' --stand-in-engine '{}' '{}'\n",
            exe.display(),
            timing_dir.display(),
            cmd_dir.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

async fn wait_for_stand_in_record(timing_dir: &Path, tag: &str) -> Result<StandInRecord, String> {
    let rec_path = timing_dir.join(format!("{tag}.json"));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(raw) = fs::read_to_string(&rec_path)
            && let Ok(rec) = serde_json::from_str::<StandInRecord>(&raw)
        {
            return Ok(rec);
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out reading stand-in record for {tag}"));
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

struct BenchCore {
    child: process::Child,
    agents: String,
    timing_dir: PathBuf,
    cmd_dir: PathBuf,
}

impl BenchCore {
    fn start(
        db: &support::Database,
        gw: &Magpie,
        home: &Path,
        engine_script: &Path,
        timing_dir: PathBuf,
        cmd_dir: PathBuf,
        configured_model: &str,
    ) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_lina-core"));
        cmd.args([
            "serve",
            "--listen",
            "127.0.0.1:0",
            "--goal-driver",
            "off",
            "--engine",
            engine_script.to_str().unwrap(),
        ])
        .env("LINA_HOME", home)
        .env("LINA_STORE_DSN", db.app_dsn())
        .env("LINA_STORE_OWNER_DSN", db.owner_dsn())
        .env("LINA_APP_TOKEN", server::TOKEN)
        .env("MAGPIE_API_KEY", server::KEY)
        .env("MAGPIE_BASE_URL", gw.base_url())
        .env("LINA_EMBEDDING_MODEL", configured_model)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        let mut child = cmd.spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let address = line
            .trim()
            .strip_prefix("lina-core: listening on ")
            .unwrap_or_else(|| panic!("lina-core serve did not start: {line:?}"))
            .to_owned();
        Self {
            child,
            agents: format!("http://{address}/api/lina/agents"),
            timing_dir,
            cmd_dir,
        }
    }

    async fn search_turn(
        &self,
        tag: &str,
        query: &str,
        limit: i32,
    ) -> Result<StandInRecord, String> {
        let cmd_path = self.cmd_dir.join(format!("{tag}.json"));
        fs::write(
            &cmd_path,
            serde_json::to_vec(&StandInCmd {
                query: query.to_owned(),
                limit,
            })
            .unwrap(),
        )
        .map_err(|e| format!("writing stand-in cmd: {e}"))?;
        let client = lina_core::http_client::builder()
            .no_proxy()
            .default_headers(support::client_headers("web"))
            .build()
            .unwrap();
        let resp = client
            .post(format!("{}/alpha/talk", self.agents))
            .header("x-lina-token", server::TOKEN)
            .json(&json!({"parts":[{"type":"text","text": format!("[bench:{tag}] search")}]}))
            .timeout(WAIT_LIMIT)
            .send()
            .await
            .map_err(|e| format!("talk request failed: {e}"))?
            .error_for_status()
            .map_err(|e| format!("talk HTTP error: {e}"))?
            .text()
            .await
            .map_err(|e| format!("reading SSE body: {e}"))?;
        if !resp.contains("event: done") && !resp.contains("event: run.completed") {
            return Err(format!("turn {tag} did not complete: {resp}"));
        }
        wait_for_stand_in_record(&self.timing_dir, tag).await
    }

    fn terminate(&mut self) {
        let pid = self.child.id().to_string();
        let _ = Command::new("kill").args(["-TERM", &pid]).status();
        let deadline = Instant::now() + Duration::from_secs(15);
        while self.child.try_wait().unwrap().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(15));
        }
    }
}

impl Drop for BenchCore {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn nearest_rank(sorted: &[f64], q: f64) -> Option<f64> {
    let rank = (q * sorted.len() as f64).ceil() as usize;
    sorted.get(rank.max(1) - 1).copied()
}

fn stats_json(samples: &[f64]) -> Value {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mean = (!sorted.is_empty()).then(|| sorted.iter().sum::<f64>() / sorted.len() as f64);
    json!({
        "n": sorted.len(),
        "min_ms": sorted.first(),
        "p50_ms": nearest_rank(&sorted, 0.50),
        "p95_ms": nearest_rank(&sorted, 0.95),
        "max_ms": sorted.last(),
        "mean_ms": mean,
    })
}

fn cmd_line(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

async fn owner_client(db: &support::Database) -> Client {
    let (c, conn) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    c
}

async fn put_msg_vector(owner: &Client, uid: &str, model: &str, vec: &[f32]) {
    let text = vec_text(vec);
    if vec.len() == 2048 {
        owner
            .execute(
                "INSERT INTO memory.embeddings_2048 (kind, item_id, agent_id, model, embedding)
                 SELECT 'msg', message_id, CASE WHEN scope = 'agents' THEN '*' ELSE agent_id END, $2, $3::text::vector::halfvec(2048)
                 FROM talk.messages WHERE uid = $1",
                &[&uid, &model, &text],
            )
            .await
            .unwrap();
    } else {
        owner
            .execute(
                "INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding)
                 SELECT 'msg', message_id, CASE WHEN scope = 'agents' THEN '*' ELSE agent_id END, $2, 1024, $3::text::vector
                 FROM talk.messages WHERE uid = $1",
                &[&uid, &model, &text],
            )
            .await
            .unwrap();
    }
}

async fn put_line_vector(owner: &Client, line_id: i64, agent: &str, model: &str, vec: &[f32]) {
    let text = vec_text(vec);
    if vec.len() == 2048 {
        owner
            .execute(
                "INSERT INTO memory.embeddings_2048 (kind, item_id, agent_id, model, embedding)
                 VALUES ('line', $1, $2, $3, $4::text::vector::halfvec(2048))",
                &[&line_id, &agent, &model, &text],
            )
            .await
            .unwrap();
    } else {
        owner
            .execute(
                "INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding)
                 VALUES ('line', $1, $2, $3, 1024, $4::text::vector)",
                &[&line_id, &agent, &model, &text],
            )
            .await
            .unwrap();
    }
}

#[allow(clippy::too_many_arguments, reason = "synthetic fixture row helper")]
async fn insert_msg(
    owner: &Client,
    uid: &str,
    agent: &str,
    role: &str,
    scope: &str,
    content: &str,
    ts: &str,
    nfd: bool,
) -> i64 {
    owner
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, role, scope, speaker, content, content_sha256, ts)
             VALUES ($1, 'agent', $2, $3, $4, CASE WHEN $3 = 'assistant' THEN 'agent' ELSE 'owner' END,
                     CASE WHEN $7 THEN normalize($5, NFD) ELSE $5 END, 'x', $6::text::timestamptz)
             RETURNING message_id",
            &[&uid, &agent, &role, &scope, &content, &ts, &nfd],
        )
        .await
        .unwrap()
        .get(0)
}

async fn set_served(owner: &Client, model: &str, model_2048: Option<&str>) {
    owner
        .batch_execute("DELETE FROM memory.embedding_model")
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO memory.embedding_model (model, model_2048) VALUES ($1, $2)",
            &[&model, &model_2048],
        )
        .await
        .unwrap();
}

struct Seeded {
    src_line_id: i64,
    src_span_id: i64,
    forgotten_line_id: i64,
    round_lines: Vec<i64>,
}

async fn seed_dataset(
    db: &support::Database,
    owner: &Client,
    filler: usize,
    total_rounds: usize,
) -> Seeded {
    for id in ["alpha", "beta"] {
        db.lina_core(&["agent", "set", id, "--model", "test-model"]);
    }
    let conv: uuid::Uuid = owner
        .query_one(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES (gen_random_uuid(), 'alpha', 'app', '') RETURNING conversation_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let turn_id: uuid::Uuid = owner
        .query_one(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES (gen_random_uuid(), 'alpha', $1, 'complete', 'test-model', 'medium') RETURNING turn_id",
            &[&conv],
        )
        .await
        .unwrap()
        .get(0);

    let both_msg = async |uid: &str, f: fn(usize) -> Vec<f32>| {
        put_msg_vector(owner, uid, M1024, &f(1024)).await;
        put_msg_vector(owner, uid, M2048, &f(2048)).await;
    };

    // Canonical fixed query ("사과점검", axis 0).
    for (uid, agent, role, scope, text, ts, axis_fn) in [
        (
            "alpha:overlap",
            "alpha",
            "user",
            "agent",
            "사과점검 기준 수량 12박스",
            "2026-02-01T00:00:00Z",
            (|w| basis(w, 0)) as fn(usize) -> Vec<f32>,
        ),
        (
            "alpha:term-only",
            "alpha",
            "user",
            "agent",
            "사과점검 창고 위치 북동쪽",
            "2026-02-01T01:00:00Z",
            |w| basis(w, 1),
        ),
        (
            "alpha:vector-only",
            "alpha",
            "user",
            "agent",
            "별도 보관 메모 열두 상자 확인",
            "2026-02-01T02:00:00Z",
            |w| near(w, 0, 1),
        ),
        (
            "*:shared",
            "*",
            "user",
            "agents",
            "사과점검 공유 안내",
            "2026-02-01T00:30:00Z",
            |w| basis(w, 1),
        ),
        (
            "beta:private",
            "beta",
            "user",
            "agent",
            "사과점검 비공개 베타",
            "2026-02-06T00:00:00Z",
            |w| basis(w, 0),
        ),
        (
            "alpha:tool",
            "alpha",
            "tool",
            "agent",
            "사과점검 도구 출력",
            "2026-02-06T00:00:00Z",
            |w| basis(w, 0),
        ),
    ] {
        insert_msg(owner, uid, agent, role, scope, text, ts, false).await;
        both_msg(uid, axis_fn).await;
    }

    let src_msg = insert_msg(
        owner,
        "alpha:src-origin",
        "alpha",
        "user",
        "agent",
        "원본 문서 확인",
        "2026-01-10T00:00:00Z",
        false,
    )
    .await;
    owner
        .execute(
            "UPDATE talk.messages SET turn_id = $1 WHERE message_id = $2",
            &[&turn_id, &src_msg],
        )
        .await
        .unwrap();
    let src_body = "합성 원본 문서: 사과점검 출처 문장.";
    let src_id: i64 = owner
        .query_one(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             VALUES ('alpha', $1, $2, 'file', 'synthetic/apple.txt', $3, $4, $5) RETURNING source_id",
            &[&turn_id, &src_msg, &sha256_hex(src_body), &(src_body.len() as i64), &src_body],
        )
        .await
        .unwrap()
        .get(0);
    owner
        .batch_execute("SET lina.agent_id = 'alpha'")
        .await
        .unwrap();
    let src_span_id: i64 = owner
        .query_one(
            "SELECT memory.add_span($1, 0, $2)",
            &[&src_id, &(src_body.chars().count() as i32)],
        )
        .await
        .unwrap()
        .get(0);
    owner.batch_execute("RESET lina.agent_id").await.unwrap();
    owner
        .batch_execute(
            "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
             VALUES ('apple-check', 'alpha', 'concept', '사과점검', '요약 본문')",
        )
        .await
        .unwrap();
    let src_line_id: i64 = owner
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, who, at, grade, text)
             VALUES ('alpha', 'apple-check', 'owner', '2026-02-01', 'agent', '사과점검 출처라인 확인됨')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    owner
        .execute(
            "INSERT INTO memory.line_sources (line_id, message_id, span_id, agent_id)
             VALUES ($1, $2, $3, 'alpha')",
            &[&src_line_id, &src_msg, &src_span_id],
        )
        .await
        .unwrap();
    put_line_vector(owner, src_line_id, "alpha", M1024, &basis(1024, 0)).await;
    put_line_vector(owner, src_line_id, "alpha", M2048, &basis(2048, 0)).await;

    let forgotten_msg = insert_msg(
        owner,
        "alpha:forgotten",
        "alpha",
        "user",
        "agent",
        "사과점검 잊힌 메시지",
        "2026-02-05T00:00:00Z",
        false,
    )
    .await;
    both_msg("alpha:forgotten", |w| basis(w, 0)).await;
    let forgotten_line_id: i64 = owner
        .query_one(
            "INSERT INTO memory.lines (agent_id, who, at, grade, text)
             VALUES ('alpha', 'owner', '2026-02-05', 'agent', '사과점검 잊힌라인')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    owner
        .execute(
            "INSERT INTO memory.line_sources (line_id, message_id, agent_id)
             VALUES ($1, $2, 'alpha')",
            &[&forgotten_line_id, &forgotten_msg],
        )
        .await
        .unwrap();
    put_line_vector(owner, forgotten_line_id, "alpha", M1024, &basis(1024, 0)).await;
    put_line_vector(owner, forgotten_line_id, "alpha", M2048, &basis(2048, 0)).await;
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
            &[&forgotten_msg],
        )
        .await
        .unwrap();

    // Korean variants (axis 2 query, stored vectors orthogonal on axis 10).
    for (uid, content, nfd) in [
        ("alpha:ko-particle", "어제 복숭아를 점검했다", false),
        ("alpha:ko-compound", "복숭아통조림 재고 확인", false),
        ("alpha:ko-nfd", "복숭아 분해형 기록", true),
        ("alpha:ko-short", "귤 한 상자와 감귤 농장", false),
        ("alpha:ko-spaced", "복 숭 아 보관", false),
    ] {
        insert_msg(
            owner,
            uid,
            "alpha",
            "user",
            "agent",
            content,
            "2026-01-15T00:00:00Z",
            nfd,
        )
        .await;
        both_msg(uid, |w| basis(w, 10)).await;
    }

    // Tie group (axis 5).
    for (uid, text) in [
        ("alpha:tie-b", "결속순서 항목 하나"),
        ("alpha:tiea", "결속순서 항목 둘"),
    ] {
        insert_msg(
            owner,
            uid,
            "alpha",
            "user",
            "agent",
            text,
            "2026-01-01T00:00:00Z",
            false,
        )
        .await;
        both_msg(uid, |w| basis(w, 5)).await;
    }

    // Offline correction comparison records:
    // 1) 55 newer stale decoys fill lexical LIMIT 50; older correction sits on axis 3.
    for i in 0..55 {
        let uid = format!("alpha:stale-{i:02}");
        let ts = format!("2026-03-{:02}T{:02}:00:00Z", 1 + (i / 24), i % 24);
        insert_msg(
            owner,
            &uid,
            "alpha",
            "user",
            "agent",
            &format!("선석배정 안내 구버전 {i}: 3번 선석"),
            &ts,
            false,
        )
        .await;
        both_msg(&uid, |w| basis(w, 4)).await;
    }
    insert_msg(
        owner,
        "alpha:correction",
        "alpha",
        "user",
        "agent",
        "선석배정 정정: 7번 선석으로 변경",
        "2026-01-01T00:00:00Z",
        false,
    )
    .await;
    both_msg("alpha:correction", |w| basis(w, 3)).await;
    // 2) Paraphrase-only correction (no lexical term match for "하역변경", axis 6).
    insert_msg(
        owner,
        "alpha:paraphrase-correction",
        "alpha",
        "user",
        "agent",
        "부두 작업 위치 수정 완료: 서쪽 구역",
        "2026-01-02T00:00:00Z",
        false,
    )
    .await;
    both_msg("alpha:paraphrase-correction", |w| basis(w, 6)).await;
    // 3) Forbidden/forgotten high-lexical decoys (must never leak).
    let gone_top = insert_msg(
        owner,
        "alpha:gone-top",
        "alpha",
        "user",
        "agent",
        "선석배정 안내 최신 9번 선석",
        "2026-04-01T00:00:00Z",
        false,
    )
    .await;
    both_msg("alpha:gone-top", |w| basis(w, 3)).await;
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
            &[&gone_top],
        )
        .await
        .unwrap();
    insert_msg(
        owner,
        "beta:secret-top",
        "beta",
        "user",
        "agent",
        "선석배정 안내 최신 비공개",
        "2026-04-02T00:00:00Z",
        false,
    )
    .await;
    both_msg("beta:secret-top", |w| basis(w, 3)).await;

    // Fresh per-round groups on orthogonal axes (100 + r) so seen sets never suppress timed hits.
    let mut round_lines = Vec::with_capacity(total_rounds);
    for r in 0..total_rounds {
        let word = format!("rnd{r:03}");
        let axis = ROUND_AXIS_BASE + r;
        let overlap_uid = format!("alpha:r{r:03}-overlap");
        let term_uid = format!("alpha:r{r:03}-term");
        let vec_uid = format!("alpha:r{r:03}-vec");
        insert_msg(
            owner,
            &overlap_uid,
            "alpha",
            "user",
            "agent",
            &format!("{word} 합성 겹침 항목"),
            "2026-02-10T00:00:00Z",
            false,
        )
        .await;
        put_msg_vector(owner, &overlap_uid, M1024, &basis(1024, axis)).await;
        put_msg_vector(owner, &overlap_uid, M2048, &basis(2048, axis)).await;

        insert_msg(
            owner,
            &term_uid,
            "alpha",
            "user",
            "agent",
            &format!("{word} 합성 단어 전용"),
            "2026-02-10T01:00:00Z",
            false,
        )
        .await;
        put_msg_vector(owner, &term_uid, M1024, &basis(1024, 10)).await;
        put_msg_vector(owner, &term_uid, M2048, &basis(2048, 10)).await;

        insert_msg(
            owner,
            &vec_uid,
            "alpha",
            "user",
            "agent",
            &format!("비키워드 벡터 전용 메모 {r}"),
            "2026-02-10T02:00:00Z",
            false,
        )
        .await;
        put_msg_vector(owner, &vec_uid, M1024, &near(1024, axis, 11)).await;
        put_msg_vector(owner, &vec_uid, M2048, &near(2048, axis, 11)).await;

        let line_id: i64 = owner
            .query_one(
                "INSERT INTO memory.lines (agent_id, page_slug, who, at, grade, text)
                 VALUES ('alpha', 'apple-check', 'owner', '2026-02-10', 'agent', $1)
                 RETURNING line_id",
                &[&format!("{word} 합성 출처 라인")],
            )
            .await
            .unwrap()
            .get(0);
        put_line_vector(owner, line_id, "alpha", M1024, &basis(1024, axis)).await;
        put_line_vector(owner, line_id, "alpha", M2048, &basis(2048, axis)).await;
        round_lines.push(line_id);
    }

    // Bulk synthetic filler rows + distinct deterministic unit vectors in axes 200..999
    // (strictly disjoint from canonical axes 0..6, empty 50, absent 60, and round axes 100..199).
    owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, role, scope, speaker, content, content_sha256, ts)
             SELECT 'alpha:fill-' || i, 'agent', 'alpha', 'user', 'agent', 'owner',
                    '합성 채움 문서 ' || i || ' 일반 기록 보관', 'x', DATE '2025-01-01' + (i % 300)
             FROM generate_series(1, $1::int) AS i",
            &[&(filler as i32)],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding)
             SELECT 'msg', m.message_id, 'alpha', $1, 1024,
                    (SELECT array_agg(
                        CASE WHEN d = 200 + (idx % 800) THEN cos((idx * 0.6180339887)::double precision)::real
                             WHEN d = 200 + ((idx % 800) + 1 + ((idx / 800) % 799)) % 800 THEN sin((idx * 0.6180339887)::double precision)::real
                             ELSE 0.0::real END
                        ORDER BY d)::vector
                     FROM generate_series(0, 1023) AS d)
             FROM (SELECT message_id, substr(uid, 12)::int AS idx FROM talk.messages WHERE uid LIKE 'alpha:fill-%') AS m",
            &[&M1024],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO memory.embeddings_2048 (kind, item_id, agent_id, model, embedding)
             SELECT 'msg', m.message_id, 'alpha', $1,
                    (SELECT array_agg(
                        CASE WHEN d = 200 + (idx % 800) THEN cos((idx * 0.6180339887)::double precision)::real
                             WHEN d = 200 + ((idx % 800) + 1 + ((idx / 800) % 799)) % 800 THEN sin((idx * 0.6180339887)::double precision)::real
                             ELSE 0.0::real END
                        ORDER BY d)::halfvec(2048)
                     FROM generate_series(0, 2047) AS d)
             FROM (SELECT message_id, substr(uid, 12)::int AS idx FROM talk.messages WHERE uid LIKE 'alpha:fill-%') AS m",
            &[&M2048],
        )
        .await
        .unwrap();
    owner
        .batch_execute(
            "ANALYZE talk.messages; ANALYZE memory.lines; ANALYZE memory.embeddings; ANALYZE memory.embeddings_2048;",
        )
        .await
        .unwrap();

    Seeded {
        src_line_id,
        src_span_id,
        forgotten_line_id,
        round_lines,
    }
}

fn query_axis(text: &str) -> usize {
    if let Some(rest) = text.strip_prefix("rnd")
        && let Ok(r) = rest.parse::<usize>()
    {
        return ROUND_AXIS_BASE + r;
    }
    match text {
        "사과점검" => 0,
        "복숭아" | "복숭아를" | "귤" => 2,
        "선석배정" => 3,
        "결속순서" => 5,
        "하역변경" => 6,
        "없는항목xyz" => 50,
        "미등록항목zzz" => 60,
        _ => 99,
    }
}

fn summarize_plan(node: &Value, out: &mut Vec<String>, depth: usize) {
    if depth > 5 || out.len() >= 20 {
        return;
    }
    let kind = node["Node Type"].as_str().unwrap_or("?");
    let rel = node["Relation Name"]
        .as_str()
        .or_else(|| node["Index Name"].as_str())
        .unwrap_or("");
    let rows = node["Actual Rows"].as_f64().unwrap_or(0.0);
    let ms = node["Actual Total Time"].as_f64().unwrap_or(0.0);
    if rel.is_empty() {
        out.push(format!("{kind} (rows={rows:.0}, {ms:.2}ms)"));
    } else {
        out.push(format!("{kind} on {rel} (rows={rows:.0}, {ms:.2}ms)"));
    }
    if let Some(plans) = node["Plans"].as_array() {
        for p in plans {
            summarize_plan(p, out, depth + 1);
        }
    }
}

async fn explain_hits(store: &Store, width: Option<usize>, query: &str) -> Result<Value, String> {
    let (table, col) = match width {
        Some(2048) => ("memory.embeddings_2048", "halfvec"),
        _ => ("memory.embeddings", "vector"),
    };
    let hits_sql = HITS_SQL.replace("{table}", table).replace("{column}", col);
    let explain_sql = format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {hits_sql}");
    let terms = [query];
    let (vec_opt, model_opt): (Option<String>, Option<String>) = match width {
        Some(2048) => (
            Some(vec_text(&basis(2048, query_axis(query)))),
            Some(M2048.into()),
        ),
        Some(1024) => (
            Some(vec_text(&basis(1024, query_axis(query)))),
            Some(M1024.into()),
        ),
        _ => (None, None),
    };
    let started = Instant::now();
    let row = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            tx.query_one(
                &explain_sql,
                &[&terms.as_slice(), &vec_opt, &model_opt, &MAX_LIMIT],
            )
            .await
            .map_err(Into::into)
        })
        .await
        .map_err(|e| format!("EXPLAIN failed: {e}"))?;
    let wall_ms = started.elapsed().as_secs_f64() * 1000.0;
    let doc: Value = row.get(0);
    let root = doc
        .as_array()
        .and_then(|a| a.first())
        .unwrap_or(&Value::Null);
    let plan = &root["Plan"];
    let mut nodes = Vec::new();
    summarize_plan(plan, &mut nodes, 0);

    // Explain the inner vector-leg scan directly (memory.search wraps it as an opaque Function Scan).
    let inner_near = if let (Some(w), Some(vec), Some(model)) = (width, &vec_opt, &model_opt) {
        let cast = if w == 2048 {
            "::public.halfvec(2048)"
        } else {
            ""
        };
        let case_expr = if w == 2048 {
            "CASE WHEN public.vector_dims($1::text::vector) = 2048 THEN $1::text::vector::public.halfvec(2048) END"
        } else {
            "$1::text::vector"
        };
        let variants = [
            (
                "plain",
                format!(
                    "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
                     SELECT e.kind, e.item_id, e.embedding <=> $1::text::vector{cast} AS distance
                     FROM {table} AS e
                     WHERE e.model = $2 AND e.kind IN ('msg', 'sum', 'line', 'page')
                       AND e.agent_id IN ('*', public.lina_current_agent())
                     ORDER BY e.embedding <=> $1::text::vector{cast}
                     LIMIT 50"
                ),
            ),
            (
                "with_line_exists_and_case",
                format!(
                    "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
                     SELECT e.kind, e.item_id, e.embedding <=> {case_expr} AS distance
                     FROM {table} AS e
                     WHERE public.vector_dims($1::text::vector) = {w} AND e.model = $2
                       AND e.kind IN ('msg', 'sum', 'line', 'page')
                       AND e.agent_id IN ('*', public.lina_current_agent())
                       AND (e.kind <> 'line' OR EXISTS (
                           SELECT 1 FROM memory.lines AS l
                           WHERE l.line_id = e.item_id AND l.state IN ('current', 'contested')
                               AND NOT EXISTS (SELECT 1 FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id)
                                               WHERE s.line_id = l.line_id AND m.forgotten_at IS NOT NULL)))
                     ORDER BY e.embedding <=> {case_expr}
                     LIMIT 50"
                ),
            ),
        ];
        let mut map = serde_json::Map::new();
        for (label, inner_sql) in variants {
            let row = store
                .scoped(&AgentId::new("alpha"), async |tx| {
                    tx.batch_execute("SET LOCAL hnsw.iterative_scan = strict_order")
                        .await?;
                    tx.query_one(&inner_sql, &[vec, model])
                        .await
                        .map_err(Into::into)
                })
                .await
                .ok();
            if let Some(r) = row {
                let d: Value = r.get(0);
                let rt = d.as_array().and_then(|a| a.first()).unwrap_or(&Value::Null);
                let mut inner_nodes = Vec::new();
                summarize_plan(&rt["Plan"], &mut inner_nodes, 0);
                map.insert(
                    label.into(),
                    json!({
                        "execution_time_ms": rt["Execution Time"],
                        "actual_rows": rt["Plan"]["Actual Rows"],
                        "shared_hit_blocks": rt["Plan"]["Shared Hit Blocks"],
                        "plan_nodes": inner_nodes,
                    }),
                );
            }
        }
        Some(Value::Object(map))
    } else {
        None
    };

    Ok(json!({
        "store_wait_ms": wall_ms,
        "planning_time_ms": root["Planning Time"],
        "execution_time_ms": root["Execution Time"],
        "actual_rows": plan["Actual Rows"],
        "shared_hit_blocks": plan["Shared Hit Blocks"],
        "shared_read_blocks": plan["Shared Read Blocks"],
        "plan_nodes": nodes,
        "inner_near_plan": inner_near,
    }))
}

async fn time_result_packing(
    store: &Store,
    width: Option<usize>,
    query: &str,
) -> Result<f64, String> {
    let (table, col) = match width {
        Some(2048) => ("memory.embeddings_2048", "halfvec"),
        _ => ("memory.embeddings", "vector"),
    };
    let sql = HITS_SQL.replace("{table}", table).replace("{column}", col);
    let terms = [query];
    let (vec_opt, model_opt): (Option<String>, Option<String>) = match width {
        Some(2048) => (
            Some(vec_text(&basis(2048, query_axis(query)))),
            Some(M2048.into()),
        ),
        Some(1024) => (
            Some(vec_text(&basis(1024, query_axis(query)))),
            Some(M1024.into()),
        ),
        _ => (None, None),
    };
    let rows = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            tx.query(&sql, &[&terms.as_slice(), &vec_opt, &model_opt, &MAX_LIMIT])
                .await
                .map_err(Into::into)
        })
        .await
        .map_err(|e| format!("fetch for pack failed: {e}"))?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "ref": r.get::<_, String>(0),
                "kind": r.get::<_, String>(1),
                "date": r.get::<_, String>(2),
                "grade": r.get::<_, String>(3),
                "excerpt": r.get::<_, String>(4),
            })
        })
        .collect();
    let started = Instant::now();
    let session = CogSession::default();
    let (_packed, _refs) = session.begin().pack_with_refs(
        items.into_iter().map(CogHit::Plain),
        10,
        None,
        lina_core::RESULT_MAX,
        |_| String::new(),
    );
    Ok(started.elapsed().as_secs_f64() * 1000.0)
}

fn recall_at_6(returned: &[String], expected: &[String]) -> Value {
    let top6: Vec<&String> = returned.iter().take(6).collect();
    let found = expected.iter().filter(|e| top6.contains(e)).count();
    let denom = expected.len().min(6);
    let score = (denom > 0).then(|| found as f64 / denom as f64);
    json!({
        "found_in_top_6": found,
        "relevant_total": expected.len(),
        "recall_at_6": score,
    })
}

fn hit_refs(parsed: &Value) -> Vec<String> {
    parsed["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h["ref"].as_str().map(str::to_owned))
        .collect()
}

struct ModeCtx<'a> {
    dataset: &'a str,
    db: &'a support::Database,
    owner: &'a Client,
    store: &'a Store,
    seeded: &'a Seeded,
    script_dir: &'a Path,
    options: &'a Options,
}

struct ModeSpec<'a> {
    mode: &'a str,
    served: Option<(&'a str, Option<&'a str>)>,
    configured: &'a str,
    synthetic_delay_ms: u64,
}

async fn run_mode(ctx: &ModeCtx<'_>, spec: ModeSpec<'_>) -> Value {
    let ModeCtx {
        dataset,
        db,
        owner,
        store,
        seeded,
        script_dir,
        options,
    } = *ctx;
    let ModeSpec {
        mode,
        served,
        configured,
        synthetic_delay_ms,
    } = spec;
    let mut errors = Vec::new();
    match served {
        Some((m, m2048)) => set_served(owner, m, m2048).await,
        None => owner
            .batch_execute("DELETE FROM memory.embedding_model")
            .await
            .unwrap(),
    }
    let expected_width = match served {
        Some((_, Some(_))) => Some(2048),
        Some((_, None)) => Some(1024),
        None => None,
    };

    let gw_times = Arc::new(Mutex::new(Vec::<f64>::new()));
    let gw_times_c = Arc::clone(&gw_times);
    let gw_width_errors = Arc::new(Mutex::new(Vec::<String>::new()));
    let gw_width_errors_c = Arc::clone(&gw_width_errors);
    let gw_count = Arc::new(AtomicU64::new(0));
    let gw_count_c = Arc::clone(&gw_count);
    let bg_chat = Arc::new(AtomicU64::new(0));
    let bg_chat_c = Arc::clone(&bg_chat);
    let gw = Magpie::concurrent(move |req| {
        bg_chat_c.fetch_add(1, Ordering::Relaxed);
        let system = req.body["messages"][0]["content"]
            .as_str()
            .unwrap_or_default();
        if system.contains("explicit atomic facts") {
            magpie::Reply::Stream(vec![r#"{"conclusions":[]}"#.into()], None)
        } else {
            magpie::Reply::Stream(vec![r#"{"facts":[]}"#.into()], None)
        }
    });
    if let Some(width) = expected_width {
        gw.embeddings_asked(move |body, text| {
            let started = Instant::now();
            gw_count_c.fetch_add(1, Ordering::Relaxed);
            if synthetic_delay_ms > 0 {
                thread::sleep(Duration::from_millis(synthetic_delay_ms));
            }
            let asked = body["dimensions"].as_u64().unwrap() as usize;
            if asked != width {
                gw_width_errors_c
                    .lock()
                    .unwrap()
                    .push(format!("expected width {width}, gateway asked {asked}"));
            }
            let vec = basis(asked, query_axis(text));
            gw_times_c
                .lock()
                .unwrap()
                .push(started.elapsed().as_secs_f64() * 1000.0);
            Embed::Vector(vec)
        });
    }

    let home = std::env::temp_dir().join(format!("lina-hr-{dataset}-{mode}-{}", process::id()));
    let _ = fs::remove_dir_all(&home);
    let timing_dir = home.join("timing");
    let cmd_dir = home.join("cmds");
    fs::create_dir_all(&timing_dir).unwrap();
    fs::create_dir_all(&cmd_dir).unwrap();
    let script = write_stand_in_script(script_dir, &timing_dir, &cmd_dir);
    let mut core = BenchCore::start(
        db,
        &gw,
        &home,
        &script,
        timing_dir.clone(),
        cmd_dir.clone(),
        configured,
    );

    let call_mark: i64 = owner
        .query_one(
            "SELECT coalesce(max(call_id), 0) FROM public.model_calls",
            &[],
        )
        .await
        .unwrap()
        .get(0);

    // Canonical fixed-dataset checks (recall@6, Korean, tie group, source refs, empty, receipts).
    let src_ref = format!("line:{}", seeded.src_line_id);
    let forgotten_line_ref = format!("line:{}", seeded.forgotten_line_id);
    let mut apple_refs = Vec::new();
    let mut tie_refs = Vec::new();
    let mut ko_refs = Vec::new();
    let mut ko_short_refs = Vec::new();
    let mut empty_len: Option<usize> = None;
    let mut src_receipts = 0i64;
    let mut src_meta_ok = false;
    let receipts_before: i64 = owner
        .query_one(
            "SELECT count(*) FROM memory.reads WHERE via = 'search' AND line_id = $1",
            &[&seeded.src_line_id],
        )
        .await
        .unwrap()
        .get(0);
    match core
        .search_turn(&format!("{dataset}-{mode}-apple"), "사과점검", 10)
        .await
    {
        Ok(rec) => {
            let parsed: Value = serde_json::from_str(&rec.tool_result_text).unwrap_or_default();
            apple_refs = hit_refs(&parsed);
            for forbidden in [
                "msg:alpha:forgotten",
                forgotten_line_ref.as_str(),
                "msg:beta:private",
                "msg:alpha:tool",
            ] {
                if apple_refs.iter().any(|r| r == forbidden) {
                    errors.push(format!("{dataset}/{mode}: leaked forbidden {forbidden}"));
                }
            }
            if let Some(hit) = parsed["hits"]
                .as_array()
                .and_then(|a| a.iter().find(|h| h["ref"] == json!(src_ref)))
            {
                src_meta_ok = hit["page"] == json!("page:apple-check")
                    && hit["whose"] == json!("own")
                    && hit["state"] == json!("current")
                    && hit["spans"] == json!([format!("span:{}", seeded.src_span_id)]);
            }
            if !src_meta_ok {
                errors.push(format!(
                    "{dataset}/{mode}: source ref metadata missing for {src_ref}"
                ));
            }
            let total_receipts: i64 = owner
                .query_one(
                    "SELECT count(*) FROM memory.reads WHERE via = 'search' AND line_id = $1",
                    &[&seeded.src_line_id],
                )
                .await
                .unwrap()
                .get(0);
            src_receipts = total_receipts - receipts_before;
            if src_receipts < 1 {
                errors.push(format!(
                    "{dataset}/{mode}: missing memory.reads receipt for {src_ref}"
                ));
            }
        }
        Err(e) => errors.push(e),
    }

    match core
        .search_turn(&format!("{dataset}-{mode}-ko-p"), "복숭아를", 10)
        .await
    {
        Ok(rec) => {
            let parsed: Value = serde_json::from_str(&rec.tool_result_text).unwrap_or_default();
            ko_refs = hit_refs(&parsed);
            ko_refs.sort();
            if ko_refs
                != [
                    "msg:alpha:ko-compound",
                    "msg:alpha:ko-nfd",
                    "msg:alpha:ko-particle",
                ]
            {
                errors.push(format!(
                    "{dataset}/{mode}: Korean variant mismatch {ko_refs:?}"
                ));
            }
        }
        Err(e) => errors.push(format!("{dataset}/{mode} ko-p: {e}")),
    }
    match core
        .search_turn(&format!("{dataset}-{mode}-ko-plain"), "복숭아", 10)
        .await
    {
        Ok(rec) => {
            let parsed: Value = serde_json::from_str(&rec.tool_result_text).unwrap_or_default();
            if hit_refs(&parsed).contains(&"msg:alpha:ko-spaced".to_owned()) {
                errors.push(format!(
                    "{dataset}/{mode}: spaced Korean control matched contiguous query"
                ));
            }
        }
        Err(e) => errors.push(format!("{dataset}/{mode} ko-plain: {e}")),
    }
    match core
        .search_turn(&format!("{dataset}-{mode}-ko-s"), "귤", 10)
        .await
    {
        Ok(rec) => {
            let parsed: Value = serde_json::from_str(&rec.tool_result_text).unwrap_or_default();
            ko_short_refs = hit_refs(&parsed);
            if ko_short_refs != ["msg:alpha:ko-short"] {
                errors.push(format!(
                    "{dataset}/{mode}: short Korean mismatch {ko_short_refs:?}"
                ));
            }
        }
        Err(e) => errors.push(format!("{dataset}/{mode} ko-s: {e}")),
    }
    match core
        .search_turn(&format!("{dataset}-{mode}-tie"), "결속순서", 10)
        .await
    {
        Ok(rec) => {
            let parsed: Value = serde_json::from_str(&rec.tool_result_text).unwrap_or_default();
            tie_refs = hit_refs(&parsed);
            let expected_tie = if expected_width.is_some() {
                ["msg:alpha:tie-b", "msg:alpha:tiea"]
            } else {
                ["msg:alpha:tiea", "msg:alpha:tie-b"]
            };
            if tie_refs != expected_tie {
                errors.push(format!(
                    "{dataset}/{mode}: tie order mismatch {tie_refs:?} (expected {expected_tie:?})"
                ));
            }
        }
        Err(e) => errors.push(format!("{dataset}/{mode} tie: {e}")),
    }
    match core
        .search_turn(&format!("{dataset}-{mode}-empty"), "없는항목xyz", 10)
        .await
    {
        Ok(rec) => {
            let parsed: Value = serde_json::from_str(&rec.tool_result_text).unwrap_or_default();
            let count = hit_refs(&parsed).len();
            empty_len = Some(count);
            if count != 0 {
                errors.push(format!(
                    "{dataset}/{mode}: empty search returned {count} hits"
                ));
            }
        }
        Err(e) => errors.push(format!("{dataset}/{mode} empty: {e}")),
    }

    // Timed rounds with fresh query per round (zero seen-set interference).
    let mut whole_ms = Vec::new();
    let mut local_overhead_ms = Vec::new();
    let mut next_ms = Vec::new();
    let mut pack_ms = Vec::new();
    let mut store_ms = Vec::new();
    let mut gw_wait_ms = Vec::new();
    let mut gw_wait_local_ms = Vec::new();
    let total_rounds = options.warmup + options.rounds;
    let mut sample_plan = Value::Null;
    for (r, &round_line_id) in seeded.round_lines.iter().enumerate().take(total_rounds) {
        let word = format!("rnd{r:03}");
        let timed = r >= options.warmup;
        let round_call_mark: i64 = owner
            .query_one(
                "SELECT coalesce(max(call_id), 0) FROM public.model_calls",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        match core
            .search_turn(&format!("{dataset}-{mode}-r{r:03}"), &word, 10)
            .await
        {
            Ok(rec) => {
                let parsed: Value = serde_json::from_str(&rec.tool_result_text).unwrap_or_default();
                let refs = hit_refs(&parsed);
                let line_ref = format!("line:{round_line_id}");
                let want_vec = expected_width.is_some();
                let has_vec = refs.contains(&format!("msg:alpha:r{r:03}-vec"));
                if !refs.contains(&format!("msg:alpha:r{r:03}-overlap"))
                    || !refs.contains(&format!("msg:alpha:r{r:03}-term"))
                    || !refs.contains(&line_ref)
                    || has_vec != want_vec
                {
                    errors.push(format!(
                        "{dataset}/{mode} round {r}: unexpected refs {refs:?} (want_vec={want_vec})"
                    ));
                    continue;
                }
                if timed {
                    whole_ms.push(rec.whole_search_ms);
                    local_overhead_ms
                        .push((rec.whole_search_ms - synthetic_delay_ms as f64).max(0.0));
                    next_ms.push(rec.next_request_ms);
                    if expected_width.is_some() {
                        // Client-observed gateway wait recorded by Embedding::sent (HTTP round-trip,
                        // queueing, response serialization, JSON parse, and normalization).
                        let durations: Vec<i32> = owner
                            .query(
                                "SELECT duration_ms FROM public.model_calls
                                 WHERE call_id > $1 AND purpose = 'search' AND NOT failed
                                 ORDER BY call_id",
                                &[&round_call_mark],
                            )
                            .await
                            .unwrap()
                            .into_iter()
                            .map(|row| row.get(0))
                            .collect();
                        if durations.is_empty() {
                            errors.push(format!(
                                "{dataset}/{mode} round {r}: missing purpose='search' model_calls row"
                            ));
                        }
                        for d in durations {
                            let ms = f64::from(d);
                            gw_wait_ms.push(ms);
                            gw_wait_local_ms.push((ms - synthetic_delay_ms as f64).max(0.0));
                        }
                    }
                }
            }
            Err(e) => errors.push(e),
        }
        if timed {
            match explain_hits(store, expected_width, &word).await {
                Ok(p) => {
                    if let Some(w) = p["store_wait_ms"].as_f64() {
                        store_ms.push(w);
                    }
                    if sample_plan.is_null() {
                        sample_plan = p;
                    }
                }
                Err(e) => errors.push(e),
            }
            match time_result_packing(store, expected_width, &word).await {
                Ok(p) => pack_ms.push(p),
                Err(e) => errors.push(e),
            }
        }
    }

    let mock_handler_samples = gw_times.lock().unwrap().clone();
    let mock_handler_local_samples: Vec<f64> = mock_handler_samples
        .iter()
        .map(|v| (*v - synthetic_delay_ms as f64).max(0.0))
        .collect();

    let call_rows = owner
        .query(
            "SELECT purpose, model, failed, count(*)::bigint, coalesce(sum(texts), 0)::bigint,
                    coalesce(avg(duration_ms), 0)::double precision
             FROM public.model_calls
             WHERE call_id > $1
             GROUP BY purpose, model, failed
             ORDER BY purpose, model, failed",
            &[&call_mark],
        )
        .await
        .unwrap();
    let mut by_purpose = Vec::new();
    for row in call_rows {
        by_purpose.push(json!({
            "purpose": row.get::<_, String>(0),
            "model": row.get::<_, String>(1),
            "failed": row.get::<_, bool>(2),
            "calls": row.get::<_, i64>(3),
            "texts": row.get::<_, i64>(4),
            "avg_duration_ms": row.get::<_, f64>(5),
        }));
    }

    let expected_apple = vec![
        "msg:alpha:overlap".to_owned(),
        "msg:alpha:term-only".to_owned(),
        "msg:alpha:vector-only".to_owned(),
        "msg:*:shared".to_owned(),
        src_ref.clone(),
    ];

    errors.extend(gw_width_errors.lock().unwrap().drain(..));
    core.terminate();
    let _ = fs::remove_dir_all(&home);

    json!({
        "dataset": dataset,
        "mode": mode,
        "synthetic_delay_ms": synthetic_delay_ms,
        "permitted_result_ids": apple_refs,
        "tie_group": tie_refs,
        "korean_variant_refs": ko_refs,
        "korean_short_refs": ko_short_refs,
        "empty_hits": empty_len,
        "source_metadata_ok": src_meta_ok,
        "source_receipts": src_receipts,
        "recall_at_6": recall_at_6(&apple_refs, &expected_apple),
        "timings": {
            "gateway_wait": stats_json(&gw_wait_ms),
            "gateway_local_overhead": stats_json(&gw_wait_local_ms),
            "mock_embed_handler": stats_json(&mock_handler_samples),
            "mock_embed_handler_local_overhead": stats_json(&mock_handler_local_samples),
            "store_wait": stats_json(&store_ms),
            "result_packing": stats_json(&pack_ms),
            "whole_search": stats_json(&whole_ms),
            "whole_search_local_overhead": stats_json(&local_overhead_ms),
            "next_request_stand_in_followup": stats_json(&next_ms),
        },
        "sample_plan": sample_plan,
        "gateway_embedding_requests": gw_count.load(Ordering::Relaxed),
        "gateway_background_chat_requests": bg_chat.load(Ordering::Relaxed),
        "model_calls_by_purpose": by_purpose,
        "errors": errors,
    })
}

async fn run_cutover_and_refusal(script_dir: &Path) -> Value {
    let mut errors = Vec::new();
    let db = support::database("hr_bench_cutover");
    let owner = owner_client(&db).await;
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    for (uid, text, old_axis, new_axis) in [
        ("alpha:old-1", "cutover note one", 0, 1),
        ("alpha:old-2", "cutover note two", 0, 1),
        ("alpha:new-1", "cutover note three", 1, 0),
        ("alpha:new-2", "cutover note four", 1, 0),
    ] {
        insert_msg(
            &owner,
            uid,
            "alpha",
            "user",
            "agent",
            text,
            "2026-02-01T00:00:00Z",
            false,
        )
        .await;
        put_msg_vector(&owner, uid, "previous", &basis(1024, old_axis)).await;
        put_msg_vector(&owner, uid, "next", &basis(2048, new_axis)).await;
    }
    set_served(&owner, "previous", None).await;

    let (began_tx, began_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let held_once = AtomicBool::new(false);
    let gw =
        Magpie::concurrent(|_| magpie::Reply::Stream(vec![r#"{"conclusions":[]}"#.into()], None));
    gw.embeddings_asked(move |body, text| {
        let model = body["model"].as_str().unwrap().to_owned();
        let width = body["dimensions"].as_u64().unwrap() as usize;
        // Hold only the search query, never the startup probe.
        if model == "previous" && text == "unrelatedword" && !held_once.swap(true, Ordering::SeqCst)
        {
            let _ = began_tx.send(());
            let _ = release_rx.recv_timeout(WAIT_LIMIT);
        }
        Embed::Vector(basis(width, 0))
    });

    let home = std::env::temp_dir().join(format!("lina-hr-cutover-{}", process::id()));
    let _ = fs::remove_dir_all(&home);
    let timing_dir = home.join("timing");
    let cmd_dir = home.join("cmds");
    fs::create_dir_all(&timing_dir).unwrap();
    fs::create_dir_all(&cmd_dir).unwrap();
    let script = write_stand_in_script(script_dir, &timing_dir, &cmd_dir);
    let mut core = BenchCore::start(
        &db,
        &gw,
        &home,
        &script,
        timing_dir.clone(),
        cmd_dir.clone(),
        "next",
    );
    let agents = core.agents.clone();
    let cmd_file = cmd_dir.join("cut-1.json");
    fs::write(
        &cmd_file,
        serde_json::to_vec(&StandInCmd {
            query: "unrelatedword".into(),
            limit: 10,
        })
        .unwrap(),
    )
    .unwrap();
    let talk_task = tokio::spawn(async move {
        let client = lina_core::http_client::builder()
            .no_proxy()
            .default_headers(support::client_headers("web"))
            .build()
            .unwrap();
        client
            .post(format!("{agents}/alpha/talk"))
            .header("x-lina-token", server::TOKEN)
            .json(&json!({"parts":[{"type":"text","text":"[bench:cut-1] cutover"}]}))
            .timeout(WAIT_LIMIT)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap()
    });
    if began_rx.recv_timeout(WAIT_LIMIT).is_err() {
        errors.push("cutover: first embedding request was not observed".into());
    }
    let out = Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .arg("reembed")
        .env("LINA_STORE_OWNER_DSN", db.owner_dsn())
        .env("LINA_STORE_DSN", db.app_dsn())
        .env("MAGPIE_BASE_URL", gw.base_url())
        .env("MAGPIE_API_KEY", "synthetic")
        .env("LINA_EMBEDDING_MODEL", "next")
        .output()
        .unwrap();
    if !out.status.success() {
        errors.push(format!(
            "cutover: reembed failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let _ = release_tx.send(());
    let _ = talk_task.await;
    let mut cut_refs = Vec::new();
    match wait_for_stand_in_record(&timing_dir, "cut-1").await {
        Ok(rec) => {
            let parsed: Value = serde_json::from_str(&rec.tool_result_text).unwrap_or_default();
            cut_refs = hit_refs(&parsed);
            cut_refs.sort();
            if cut_refs != ["msg:alpha:new-1", "msg:alpha:new-2"] {
                errors.push(format!(
                    "cutover: expected new index hits, got {cut_refs:?}"
                ));
            }
        }
        Err(e) => errors.push(format!("cutover: {e}")),
    }
    let search_reqs: Vec<Request> = gw
        .embedding_requests()
        .into_iter()
        .filter(|r| r.body["input"] == json!(["unrelatedword"]))
        .collect();
    let no_mix = search_reqs.iter().all(|r| {
        (r.body["model"] == json!("previous")
            && r.body["dimensions"] == json!(1024)
            && r.body["extra"]["input_type"].is_null())
            || (r.body["model"] == json!("next")
                && r.body["dimensions"] == json!(2048)
                && r.body["extra"]["input_type"] == json!("query"))
    });
    if search_reqs.len() != 2 || !no_mix {
        errors.push(format!(
            "cutover: attempts={} no_mix={no_mix}",
            search_reqs.len()
        ));
    }
    core.terminate();
    let _ = fs::remove_dir_all(&home);

    // Refused embedding fallback under active 2,048-d index.
    let ref_gw =
        Magpie::concurrent(|_| magpie::Reply::Stream(vec![r#"{"conclusions":[]}"#.into()], None));
    ref_gw.embeddings_each(|_| Embed::Unknown);
    let ref_home = std::env::temp_dir().join(format!("lina-hr-refused-{}", process::id()));
    let _ = fs::remove_dir_all(&ref_home);
    let rt = ref_home.join("timing");
    let rc = ref_home.join("cmds");
    fs::create_dir_all(&rt).unwrap();
    fs::create_dir_all(&rc).unwrap();
    let rscript = write_stand_in_script(script_dir, &rt, &rc);
    let mut rcore = BenchCore::start(&db, &ref_gw, &ref_home, &rscript, rt, rc, "next");
    let (notice, fallback_refs) = match rcore.search_turn("ref-1", "cutover note", 10).await {
        Ok(rec) => {
            let p: Value = serde_json::from_str(&rec.tool_result_text).unwrap_or_default();
            let notice = p["vector_leg"].as_str().unwrap_or_default().to_owned();
            if !notice.starts_with("missing: ") {
                errors.push(format!("refusal: missing vector_leg notice in {p}"));
            }
            (notice, hit_refs(&p))
        }
        Err(e) => {
            errors.push(e);
            (String::new(), Vec::new())
        }
    };
    rcore.terminate();
    let _ = fs::remove_dir_all(&ref_home);

    json!({
        "attempts": search_reqs.len(),
        "no_mixed_model_or_width": no_mix,
        "result_ids_after_switch": cut_refs,
        "refused_notice": notice,
        "refused_fallback_hits": fallback_refs.len(),
        "errors": errors,
    })
}

async fn offline_correction_comparison(owner: &Client) -> Value {
    owner
        .batch_execute("SET lina.agent_id = 'alpha'")
        .await
        .unwrap();
    let mut rows_out = BTreeMap::new();
    for (mode, width, model) in [
        ("lexical_only", None, None),
        ("hybrid_1024", Some(1024usize), Some(M1024)),
        ("hybrid_2048", Some(2048usize), Some(M2048)),
    ] {
        let mut lost_corrections = 0u64;
        let mut false_certainty = 0u64;
        let mut unnecessary_abstentions = 0u64;

        let run_q = |term: &'static str, axis: usize| async move {
            let (table, col) = match width {
                Some(2048) => ("memory.embeddings_2048", "halfvec"),
                _ => ("memory.embeddings", "vector"),
            };
            let sql = HITS_SQL.replace("{table}", table).replace("{column}", col);
            let vec_opt = width.map(|w| vec_text(&basis(w, axis)));
            let terms = [term];
            owner
                .query(&sql, &[&terms.as_slice(), &vec_opt, &model, &6_i32])
                .await
                .unwrap()
                .into_iter()
                .map(|r| r.get::<_, String>(0))
                .collect::<Vec<_>>()
        };

        // Case 1: correction buried past lexical top-50 stale decoys.
        let buried = run_q("선석배정", 3).await;
        let has_corr = buried.contains(&"msg:alpha:correction".to_owned());
        let leaked_forbidden = buried.contains(&"msg:alpha:gone-top".to_owned())
            || buried.contains(&"msg:beta:secret-top".to_owned());
        if !has_corr {
            lost_corrections += 1;
            if !buried.is_empty() {
                false_certainty += 1;
            }
        }
        if leaked_forbidden {
            false_certainty += 1;
        }

        // Case 2: paraphrase-only correction (zero lexical overlap).
        let para = run_q("하역변경", 6).await;
        if !para.contains(&"msg:alpha:paraphrase-correction".to_owned()) {
            lost_corrections += 1;
            if para.is_empty() {
                unnecessary_abstentions += 1;
            }
        }

        // Case 3: unanswerable query (must abstain cleanly).
        let absent = run_q("미등록항목zzz", 60).await;
        if !absent.is_empty() {
            false_certainty += 1;
        }

        let distance_filtered_nearest: Option<String> = if let (Some(w), Some(m)) = (width, model) {
            let (table, cast) = if w == 2048 {
                ("memory.embeddings_2048", "halfvec(2048)")
            } else {
                ("memory.embeddings", "vector")
            };
            let vec = vec_text(&basis(w, 3));
            owner
                .query_opt(
                    &format!(
                        "SELECT 'msg:' || m.uid FROM {table} AS e
                         JOIN talk.messages AS m ON e.kind = 'msg' AND m.message_id = e.item_id
                         WHERE e.model = $2 AND m.forgotten_at IS NULL
                           AND (m.agent_id = 'alpha' OR m.scope = 'agents')
                           AND (e.embedding <=> $1::text::vector::{cast}) < 1
                         ORDER BY e.embedding <=> $1::text::vector::{cast}
                         LIMIT 1"
                    ),
                    &[&vec, &m],
                )
                .await
                .unwrap()
                .map(|r| r.get(0))
        } else {
            None
        };

        rows_out.insert(
            mode.to_owned(),
            json!({
                "lost_corrections": lost_corrections,
                "false_certainty": false_certainty,
                "unnecessary_abstentions": unnecessary_abstentions,
                "buried_correction_hits": buried,
                "distance_filtered_buried_nearest": distance_filtered_nearest,
                "paraphrase_correction_hits": para,
                "absent_query_hits": absent,
                "forbidden_leaked": leaked_forbidden,
            }),
        );
    }
    owner.batch_execute("RESET lina.agent_id").await.unwrap();
    json!({
        "offline_comparison_only": true,
        "note": "High lexical scores must never justify skipping a correction or an access check. Current memory.search (0312) filters distance < 1 outside near_1024/near_2048 (in search.rs), so orthogonal distance=1.0 stale decoys can outrank a buried distance=0.0 correction in top-6.",
        "modes": rows_out,
    })
}

fn compare(before: &Value, after: &Value) -> String {
    let mut out = String::new();
    writeln!(
        out,
        "\ncompared with the earlier report (change = after / before - 1)"
    )
    .unwrap();
    writeln!(
        out,
        "{:<18} {:<28} {:>10} {:>10} {:>8} {:>10} {:>10} {:>8}",
        "run", "stage", "p50 before", "p50 after", "change", "p95 before", "p95 after", "change"
    )
    .unwrap();
    let pct = |b: &Value, a: &Value| match (b.as_f64(), a.as_f64()) {
        (Some(b), Some(a)) if b > 0.0 => format!("{:+.1}%", (a / b - 1.0) * 100.0),
        _ => "-".into(),
    };
    let ms = |v: &Value| v.as_f64().map_or_else(|| "-".into(), |v| format!("{v:.2}"));
    for (run, data) in after["runs"].as_object().into_iter().flatten() {
        let Some(prev) = before["runs"][run]["timings"].as_object() else {
            writeln!(out, "{run:<18} not in the earlier report").unwrap();
            continue;
        };
        for (stage, val) in data["timings"].as_object().into_iter().flatten() {
            let Some(b) = prev.get(stage) else {
                continue;
            };
            writeln!(
                out,
                "{:<18} {:<28} {:>10} {:>10} {:>8} {:>10} {:>10} {:>8}",
                run,
                stage,
                ms(&b["p50_ms"]),
                ms(&val["p50_ms"]),
                pct(&b["p50_ms"], &val["p50_ms"]),
                ms(&b["p95_ms"]),
                ms(&val["p95_ms"]),
                pct(&b["p95_ms"], &val["p95_ms"]),
            )
            .unwrap();
        }
    }
    out
}

async fn run(o: Options) -> Value {
    let script_dir = std::env::temp_dir().join(format!("lina-hr-scripts-{}", process::id()));
    let _ = fs::remove_dir_all(&script_dir);
    fs::create_dir_all(&script_dir).unwrap();

    let total_rounds = o.warmup + o.rounds;
    let mut runs = serde_json::Map::new();
    let mut total_errors = 0usize;
    let mut pg_version = String::from("unknown");
    let mut pg_version_num = 0i32;
    let mut pgvector_version = String::from("unknown");
    let mut offline_cmp = Value::Null;

    for (dataset, filler) in [("small", o.small_corpus), ("large", o.large_corpus)] {
        let db = support::database(&format!("hr_bench_{dataset}"));
        let owner = owner_client(&db).await;
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        if dataset == "small" {
            pg_version = owner
                .query_one("SELECT version()", &[])
                .await
                .unwrap()
                .get(0);
            pg_version_num = owner
                .query_one("SELECT current_setting('server_version_num')::int", &[])
                .await
                .unwrap()
                .get(0);
            pgvector_version = owner
                .query_one(
                    "SELECT extversion FROM pg_extension WHERE extname = 'vector'",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
        }
        let seeded = seed_dataset(&db, &owner, filler, total_rounds).await;
        // Separate vectorless DB for text_only so reembed::serving stays off instead of adopting stored 1,024-d rows.
        let text_db = support::database(&format!("hr_bench_{dataset}_text"));
        let text_owner = owner_client(&text_db).await;
        let text_store = Store::connect(&text_db.app_dsn(), 4).await.unwrap();
        let text_seeded = seed_dataset(&text_db, &text_owner, filler, total_rounds).await;
        text_owner
            .batch_execute(
                "DELETE FROM memory.embeddings; DELETE FROM memory.embeddings_2048; DELETE FROM memory.embedding_model;",
            )
            .await
            .unwrap();
        let text_ctx = ModeCtx {
            dataset,
            db: &text_db,
            owner: &text_owner,
            store: &text_store,
            seeded: &text_seeded,
            script_dir: &script_dir,
            options: &o,
        };
        let text_res = run_mode(
            &text_ctx,
            ModeSpec {
                mode: "text_only",
                served: None,
                configured: "",
                synthetic_delay_ms: 0,
            },
        )
        .await;
        total_errors += text_res["errors"].as_array().map_or(0, Vec::len);
        runs.insert(format!("{dataset}_text_only"), text_res);

        if dataset == "large" {
            offline_cmp = offline_correction_comparison(&owner).await;
        }
        // Separate DB for vec_1024 so messages written by vec_1024's embed refiner do not trigger vec_2048's rollback guard.
        let db_1024 = support::database(&format!("hr_bench_{dataset}_1024"));
        let owner_1024 = owner_client(&db_1024).await;
        let store_1024 = Store::connect(&db_1024.app_dsn(), 4).await.unwrap();
        let seeded_1024 = seed_dataset(&db_1024, &owner_1024, filler, total_rounds).await;
        let ctx_1024 = ModeCtx {
            dataset,
            db: &db_1024,
            owner: &owner_1024,
            store: &store_1024,
            seeded: &seeded_1024,
            script_dir: &script_dir,
            options: &o,
        };
        let res_1024 = run_mode(
            &ctx_1024,
            ModeSpec {
                mode: "vec_1024",
                served: Some((M1024, None)),
                configured: M1024,
                synthetic_delay_ms: 0,
            },
        )
        .await;
        total_errors += res_1024["errors"].as_array().map_or(0, Vec::len);
        runs.insert(format!("{dataset}_vec_1024"), res_1024);

        let ctx = ModeCtx {
            dataset,
            db: &db,
            owner: &owner,
            store: &store,
            seeded: &seeded,
            script_dir: &script_dir,
            options: &o,
        };
        for (mode, served, configured, delay) in
            [("vec_2048", Some((M1024, Some(M2048))), M2048, 0u64)]
        {
            let res = run_mode(
                &ctx,
                ModeSpec {
                    mode,
                    served,
                    configured,
                    synthetic_delay_ms: delay,
                },
            )
            .await;
            total_errors += res["errors"].as_array().map_or(0, Vec::len);
            runs.insert(format!("{dataset}_{mode}"), res);
        }
        if dataset == "large" && o.delay_ms > 0 {
            let res = run_mode(
                &ctx,
                ModeSpec {
                    mode: "vec_2048_delayed",
                    served: Some((M1024, Some(M2048))),
                    configured: M2048,
                    synthetic_delay_ms: o.delay_ms,
                },
            )
            .await;
            total_errors += res["errors"].as_array().map_or(0, Vec::len);
            runs.insert("large_vec_2048_delayed".into(), res);
        }
    }

    let cutover = run_cutover_and_refusal(&script_dir).await;
    total_errors += cutover["errors"].as_array().map_or(0, Vec::len);
    let _ = fs::remove_dir_all(&script_dir);

    let pg_major = pg_version_num / 10_000;
    let pg15_ran = pg_major == 15;
    let pg18_ran = pg_major == 18;
    let mut withheld_reasons = Vec::new();
    if total_errors > 0 {
        withheld_reasons.push(format!("{total_errors} errors recorded"));
    }
    if !pg15_ran {
        withheld_reasons.push(format!(
            "PostgreSQL 15 probe NOT RUN locally (ran PG {pg_major})"
        ));
    }
    if !pg18_ran {
        withheld_reasons.push(format!(
            "PostgreSQL 18 probe NOT RUN locally (ran PG {pg_major})"
        ));
    }
    withheld_reasons.push(
        "stand-in engine mode used (lina-agent-runtime JS/Bun startup and next-request serialization not included)".into(),
    );
    let valid_for_speed_claim = total_errors == 0 && pg15_ran && pg18_ran;
    let probe_status = |ran: bool| {
        if !ran {
            format!("NOT_RUN (local PG {pg_major})")
        } else if total_errors == 0 {
            "PASS".into()
        } else {
            format!("RAN_WITH_ERRORS ({total_errors})")
        }
    };

    json!({
        "benchmark": "hybrid_recall",
        "format": 1,
        "versions": {
            "git_sha": cmd_line("git", &["rev-parse", "HEAD"]),
            "core_version": lina_core::VERSION,
            "rustc_version": cmd_line("rustc", &["--version"]),
            "postgres_version": pg_version,
            "postgres_server_version_num": pg_version_num,
            "pgvector_version": pgvector_version,
            "os_arch": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        },
        "coverage": {
            "pg15_probe": probe_status(pg15_ran),
            "pg18_probe": probe_status(pg18_ran),
            "engine_mode": "stand-in",
        },
        "valid_for_speed_claim": valid_for_speed_claim,
        "speed_claim_status": if valid_for_speed_claim { "ALLOWED" } else { "WITHHELD" },
        "withheld_reasons": withheld_reasons,
        "config": {
            "small_corpus": o.small_corpus,
            "large_corpus": o.large_corpus,
            "rounds": o.rounds,
            "warmup": o.warmup,
            "synthetic_delay_ms": o.delay_ms,
        },
        "errors": total_errors,
        "cutover_and_refusal": cutover,
        "offline_correction_comparison": offline_cmp,
        "runs": runs,
    })
}

fn main() {
    let mut raw_args = std::env::args().skip(1);
    let first = raw_args.next();
    if first.as_deref() == Some("--stand-in-engine") {
        run_stand_in_mode(raw_args);
    }
    let all_args: Vec<String> = first.into_iter().chain(raw_args).collect();
    let options = Options::parse(all_args.into_iter());
    let run_options = options.clone();
    let report = thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(run(run_options))
    })
    .join()
    .unwrap();

    println!("{report:#}");
    if let Some(path) = &options.compare {
        let before = fs::read_to_string(path)
            .unwrap_or_else(|e| usage(&format!("reading {}: {e}", path.display())));
        let before: Value = serde_json::from_str(&before)
            .unwrap_or_else(|e| usage(&format!("{} is not a report: {e}", path.display())));
        print!("{}", compare(&before, &report));
    }
    if let Some(path) = &options.json {
        fs::write(path, format!("{report:#}\n")).unwrap();
        println!("hybrid_recall: report written to {}", path.display());
    }
    if report["errors"].as_u64().unwrap_or(0) > 0 {
        eprintln!(
            "hybrid_recall: {} errors; speed claim WITHHELD",
            report["errors"]
        );
        process::exit(1);
    }
}
