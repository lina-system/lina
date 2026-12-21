//! Opt-in concurrent admission and first-token latency benchmark (lina#1629): keeps `turn_path` unchanged and measures
//! queueing delay, runtime readiness, context handoff, first model request, first visible text, and completion under
//! competing conversations at the default engine limit of 4. How to run it: docs/core/bench.md.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::process::{self, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use lina_core::scheduler::{RoutineChange, cron};
use lina_mock_magpie as magpie;

#[allow(dead_code, reason = "the benchmark uses a few of the test helpers")]
#[allow(
    unused_imports,
    reason = "the benchmark uses a few of the test helpers"
)]
#[allow(unused_macros, reason = "the benchmark uses a few of the test helpers")]
#[path = "../tests/talk/harness.rs"]
mod harness;
#[allow(dead_code, reason = "the benchmark uses a few of the test helpers")]
#[path = "../tests/server/mod.rs"]
mod server;
#[allow(dead_code, reason = "the benchmark uses a few of the test helpers")]
#[path = "../tests/support/mod.rs"]
mod support;

use harness::{
    AgentId, Database, Duration, Frame, Instant, Magpie, Path, PathBuf, Reply, Request, Store,
    Value, database, db_batch, ev_s, fs, json, more, results, text_of, tmp, typed, typed_after,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Barrier;

const GROUP: usize = 10;
const RECALL_RECORDS: usize = 6;
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const WAIT_LIMIT: Duration = Duration::from_secs(90);
const BACKGROUND_CONNECTIONS: usize = 12;
const MESSAGE_ADMISSION: usize = 1;
const MOCK_PROMPT_TOKENS: u64 = 100;
const MOCK_COMPLETION_TOKENS: u64 = 20;

const BURST_AGENTS: [&str; 8] = [
    "person-0", "person-1", "person-2", "person-3", "person-4", "person-5", "person-6", "person-7",
];
const ROUTINE_AGENTS: [&str; 5] = [
    "routine-0",
    "routine-1",
    "routine-2",
    "routine-3",
    "routine-4",
];
const MIXED_PERSON: &str = "person-mixed";
const SERIAL_AGENT: &str = "serial-a";

#[derive(Clone)]
struct Options {
    cold_waves: usize,
    warm_waves: usize,
    corpus: usize,
    engine_limit: usize,
    hold_ms: u64,
    skip_invariants: bool,
    json: Option<PathBuf>,
    compare: Option<PathBuf>,
    rounds_reserved: usize,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = String>) -> Self {
        let mut o = Self {
            cold_waves: 1,
            warm_waves: 3,
            corpus: 5000,
            engine_limit: usize::from(lina_core::serve::DEFAULT_ENGINE_LIMIT.get()),
            hold_ms: 50,
            skip_invariants: false,
            json: None,
            compare: None,
            rounds_reserved: 0,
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
                "--cold-waves" => o.cold_waves = count(value()),
                "--warm-waves" => o.warm_waves = count(value()),
                "--corpus" => o.corpus = count(value()),
                "--engine-limit" => o.engine_limit = count(value()),
                "--hold-ms" => o.hold_ms = millis(value()),
                "--skip-invariants" => o.skip_invariants = true,
                "--json" => o.json = Some(value().into()),
                "--compare" => o.compare = Some(value().into()),
                other => usage(&format!("unknown argument {other:?}")),
            }
        }
        let default_limit = usize::from(lina_core::serve::DEFAULT_ENGINE_LIMIT.get());
        if o.engine_limit != default_limit {
            usage(&format!(
                "--engine-limit only supports the default {default_limit} for this workload's mixed and cancellation fixtures"
            ));
        }
        if o.cold_waves == 0 && o.warm_waves == 0 {
            usage("--cold-waves and --warm-waves cannot both be 0");
        }
        let max_turns_per_agent = o
            .cold_waves
            .saturating_add(o.warm_waves)
            .saturating_mul(4)
            .saturating_add(4);
        o.rounds_reserved = max_turns_per_agent;
        if o.corpus > i32::MAX as usize {
            usage("--corpus may be at most 2147483647");
        }
        if o.corpus < GROUP * o.rounds_reserved {
            usage(&format!(
                "--corpus needs at least {} lines per agent ({GROUP} for each of {max_turns_per_agent} reserved rounds)",
                GROUP * o.rounds_reserved
            ));
        }
        o
    }

    fn store_pool(&self) -> usize {
        self.engine_limit + BACKGROUND_CONNECTIONS + MESSAGE_ADMISSION
    }
}

fn usage(problem: &str) -> ! {
    eprintln!(
        "concurrent_admission: {problem}\n\
         usage: concurrent_admission [--cold-waves N] [--warm-waves N] [--corpus N] [--engine-limit N] \
         [--hold-ms N] [--skip-invariants] [--json PATH] [--compare PATH]"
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

fn delta_ms(start_ns: Option<u64>, end_ns: Option<u64>) -> Option<f64> {
    let (s, e) = (start_ns?, end_ns?);
    (e >= s).then(|| (e - s) as f64 / 1_000_000.0)
}

/// Extracts `[bench:<tag>]` correlation token from a prompt or `say` frame text.
fn extract_tag(text: &str) -> Option<String> {
    let start = text.find("[bench:")?;
    let rest = &text[start + 7..];
    let end = rest.find(']')?;
    Some(rest[..end].to_owned())
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct ProxyRecord {
    pid: u32,
    tag: Option<String>,
    spawn_unix_ns: u64,
    hello_unix_ns: Option<u64>,
    open_unix_ns: Option<u64>,
    say_unix_ns: Option<u64>,
    first_tool_call_unix_ns: Option<u64>,
    first_tool_result_unix_ns: Option<u64>,
    usage_unix_ns: Option<u64>,
    settled_unix_ns: Option<u64>,
    stdin_eof_unix_ns: Option<u64>,
    exit_unix_ns: Option<u64>,
    spawn_to_hello_ms: Option<f64>,
    hello_to_open_ms: Option<f64>,
    open_to_say_ms: Option<f64>,
    say_to_settled_ms: Option<f64>,
    stdin_eof_to_exit_ms: Option<f64>,
    exit_code: Option<i32>,
}

/// Transparent runtime proxy executed via `--proxy-runtime <timing_dir> <real_runtime> [args...]`.
/// Forwards stdin/stdout bytes verbatim and writes monotonic + unix_ns stage stamps to `<timing_dir>/<pid>.json`.
fn run_proxy_mode(mut args: impl Iterator<Item = String>) -> ! {
    let timing_dir = PathBuf::from(args.next().unwrap_or_else(|| process::exit(2)));
    let real_runtime = PathBuf::from(args.next().unwrap_or_else(|| process::exit(2)));
    let forward_args: Vec<String> = args.collect();
    let _ = fs::create_dir_all(&timing_dir);

    let pid = process::id();
    let origin = Instant::now();
    let spawn_unix_ns = unix_ns();

    let mut child = Command::new(&real_runtime)
        .args(&forward_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| {
            eprintln!(
                "bench-proxy: failed to spawn {}: {e}",
                real_runtime.display()
            );
            process::exit(127);
        });

    let child_stdin = child.stdin.take().unwrap();
    let child_stdout = child.stdout.take().unwrap();

    let rec = Arc::new(Mutex::new(ProxyRecord {
        pid,
        spawn_unix_ns,
        ..ProxyRecord::default()
    }));
    let stamps = Arc::new(Mutex::new(HashMap::<&'static str, Instant>::new()));

    let rec_in = Arc::clone(&rec);
    let stamps_in = Arc::clone(&stamps);
    let in_thread = thread::spawn(move || {
        let mut reader = BufReader::new(std::io::stdin().lock());
        let mut writer = child_stdin;
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let read = match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let now_i = Instant::now();
            let now_u = unix_ns();
            if buf.windows(6).any(|w| w == b"\"type\"")
                && let Ok(frame) = serde_json::from_slice::<Value>(&buf[..read])
            {
                let mut r = rec_in.lock().unwrap();
                let mut s = stamps_in.lock().unwrap();
                match frame["type"].as_str() {
                    Some("open") if r.open_unix_ns.is_none() => {
                        r.open_unix_ns = Some(now_u);
                        s.insert("open", now_i);
                    }
                    Some("say") if r.say_unix_ns.is_none() => {
                        r.say_unix_ns = Some(now_u);
                        s.insert("say", now_i);
                        if r.tag.is_none() {
                            r.tag = frame["text"].as_str().and_then(extract_tag);
                        }
                    }
                    Some("tool_result") if r.first_tool_result_unix_ns.is_none() => {
                        r.first_tool_result_unix_ns = Some(now_u);
                        s.insert("tool_result", now_i);
                    }
                    _ => {}
                }
            }
            if writer.write_all(&buf[..read]).is_err() || writer.flush().is_err() {
                break;
            }
        }
        rec_in.lock().unwrap().stdin_eof_unix_ns = Some(unix_ns());
        stamps_in
            .lock()
            .unwrap()
            .insert("stdin_eof", Instant::now());
        drop(writer);
    });

    let rec_out = Arc::clone(&rec);
    let stamps_out = Arc::clone(&stamps);
    let out_thread = thread::spawn(move || {
        let mut reader = BufReader::new(child_stdout);
        let mut writer = std::io::stdout().lock();
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let read = match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let now_i = Instant::now();
            let now_u = unix_ns();
            if buf.windows(6).any(|w| w == b"\"type\"")
                && let Ok(frame) = serde_json::from_slice::<Value>(&buf[..read])
            {
                let mut r = rec_out.lock().unwrap();
                let mut s = stamps_out.lock().unwrap();
                match frame["type"].as_str() {
                    Some("hello") if r.hello_unix_ns.is_none() => {
                        r.hello_unix_ns = Some(now_u);
                        s.insert("hello", now_i);
                    }
                    Some("tool_call") if r.first_tool_call_unix_ns.is_none() => {
                        r.first_tool_call_unix_ns = Some(now_u);
                        s.insert("tool_call", now_i);
                    }
                    Some("usage") if r.usage_unix_ns.is_none() => {
                        r.usage_unix_ns = Some(now_u);
                        s.insert("usage", now_i);
                    }
                    Some("settled") if r.settled_unix_ns.is_none() => {
                        r.settled_unix_ns = Some(now_u);
                        s.insert("settled", now_i);
                    }
                    _ => {}
                }
            }
            if writer.write_all(&buf[..read]).is_err() || writer.flush().is_err() {
                break;
            }
        }
    });

    let status = child.wait().ok();
    let exit_i = Instant::now();
    let exit_u = unix_ns();
    let _ = in_thread.join();
    let _ = out_thread.join();

    let mut r = rec.lock().unwrap().clone();
    let s = stamps.lock().unwrap();
    let span = |a: Option<&Instant>, b: Option<&Instant>| match (a, b) {
        (Some(a), Some(b)) => Some(b.saturating_duration_since(*a).as_secs_f64() * 1000.0),
        _ => None,
    };
    r.exit_unix_ns = Some(exit_u);
    r.exit_code = status.and_then(|st| st.code());
    r.spawn_to_hello_ms = span(Some(&origin), s.get("hello"));
    r.hello_to_open_ms = span(s.get("hello"), s.get("open"));
    r.open_to_say_ms = span(s.get("open"), s.get("say"));
    r.say_to_settled_ms = span(s.get("say"), s.get("settled"));
    r.stdin_eof_to_exit_ms = span(s.get("stdin_eof"), Some(&exit_i));

    let tmp_path = timing_dir.join(format!("{pid}.json.tmp"));
    let final_path = timing_dir.join(format!("{pid}.json"));
    if let Ok(payload) = serde_json::to_vec(&r)
        && fs::write(&tmp_path, payload).is_ok()
    {
        let _ = fs::rename(&tmp_path, &final_path);
    }
    process::exit(r.exit_code.unwrap_or(1));
}

/// Core handle launched with an optional unshared `engine/natives` directory so cold starts stay genuinely cold.
struct BenchCore {
    child: process::Child,
    agents: String,
    api: String,
    timing_dir: PathBuf,
    _stderr: Arc<Mutex<Vec<String>>>,
}

impl BenchCore {
    fn start(
        db: &Database,
        gw: &Magpie,
        home: PathBuf,
        engine_path: &Path,
        engine_limit: usize,
        cold_natives: bool,
    ) -> Self {
        let timing_dir = home.join("engine/bench-timing");
        let _ = fs::remove_dir_all(&timing_dir);
        fs::create_dir_all(&timing_dir).unwrap();
        let natives = home.join("engine/natives");
        if cold_natives {
            let _ = fs::remove_dir_all(&natives);
            let _ = fs::remove_file(&natives);
            fs::create_dir_all(&natives).unwrap();
        }
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_lina-core"));
        cmd.args([
            "serve",
            "--listen",
            "127.0.0.1:0",
            "--goal-driver",
            "off",
            "--engine",
            engine_path.to_str().unwrap(),
            "--engine-limit",
            &engine_limit.to_string(),
        ])
        .env("LINA_HOME", &home)
        .env("LINA_STORE_DSN", db.app_dsn())
        .env("LINA_STORE_OWNER_DSN", db.owner_dsn())
        .env("LINA_APP_TOKEN", server::TOKEN)
        .env("MAGPIE_API_KEY", server::KEY)
        .env("MAGPIE_BASE_URL", gw.base_url())
        .env("LINA_EMBEDDING_MODEL", server::EMBEDDING)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&stderr);
        let pipe = child.stderr.take().unwrap();
        thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                sink.lock().unwrap().push(line);
            }
        });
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
            api: format!("http://{address}/api/lina"),
            timing_dir,
            _stderr: stderr,
        }
    }

    fn read_proxy_records(&self) -> HashMap<String, ProxyRecord> {
        let mut out = HashMap::new();
        let Ok(entries) = fs::read_dir(&self.timing_dir) else {
            return out;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&path)
                && let Ok(rec) = serde_json::from_str::<ProxyRecord>(&raw)
                && let Some(tag) = rec.tag.clone()
            {
                out.insert(tag, rec);
            }
        }
        out
    }

    fn clear_proxy_records(&self) {
        if let Ok(entries) = fs::read_dir(&self.timing_dir) {
            for entry in entries.flatten() {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    fn terminate(&mut self) {
        let pid = self.child.id().to_string();
        let _ = Command::new("kill").args(["-TERM", &pid]).status();
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.child.try_wait().unwrap().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for BenchCore {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_proxy_script(dir: &Path, real_runtime: &Path, timing_dir: &Path) -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let script = dir.join("proxy-engine.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nexec '{}' --proxy-runtime '{}' '{}' \"$@\"\n",
            exe.display(),
            timing_dir.display(),
            real_runtime.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn file_count(dir: &Path) -> usize {
    fs::read_dir(dir).map_or(0, |entries| entries.count())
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
        "samples_ms": samples,
    })
}

#[derive(Clone, Debug, Serialize)]
struct RequestEvent {
    purpose: &'static str,
    tag: Option<String>,
    at_unix_ns: u64,
}

#[derive(Default)]
struct GatewayState {
    events: Vec<RequestEvent>,
    first_arrival_order: Vec<String>,
    call_seq: u64,
    gates: HashMap<String, mpsc::Receiver<()>>,
    release_all: bool,
    word_by_tag: HashMap<String, String>,
    plain_tags: HashMap<String, ()>,
    gate_txs: HashMap<String, mpsc::Sender<()>>,
}

impl GatewayState {
    fn arm_gate(&mut self, tag: &str) -> mpsc::Sender<()> {
        let (tx, rx) = mpsc::channel();
        self.gates.insert(tag.to_owned(), rx);
        self.gate_txs.insert(tag.to_owned(), tx.clone());
        tx
    }

    fn release_one(&mut self, tag: &str) -> bool {
        if let Some(tx) = self.gate_txs.remove(tag) {
            let _ = tx.send(());
            true
        } else {
            false
        }
    }

    fn release_everything(&mut self) {
        self.release_all = true;
        for (_, tx) in self.gate_txs.drain() {
            let _ = tx.send(());
        }
    }

    fn reset_wave(&mut self) {
        self.gates.clear();
        self.gate_txs.clear();
        self.release_all = false;
        self.first_arrival_order.clear();
        self.word_by_tag.clear();
        self.plain_tags.clear();
    }
}

fn mock_usage() -> Value {
    json!({
        "prompt_tokens": MOCK_PROMPT_TOKENS,
        "completion_tokens": MOCK_COMPLETION_TOKENS,
        "total_tokens": MOCK_PROMPT_TOKENS + MOCK_COMPLETION_TOKENS,
    })
}

fn classify_request(req: &Request) -> (&'static str, Option<String>) {
    let msgs = req.body["messages"].as_array();
    let system = msgs
        .and_then(|m| m.first())
        .and_then(|m| m["content"].as_str())
        .unwrap_or_default();
    if system.contains("explicit atomic facts") {
        return ("refiner_person", None);
    }
    let tag = msgs.and_then(|m| m.iter().rev().find_map(|msg| extract_tag(&text_of(msg))));
    let last_role = msgs.and_then(|m| m.last()).and_then(|m| m["role"].as_str());
    match (tag, last_role) {
        (Some(t), Some("tool")) => ("turn_tool_followup", Some(t)),
        (Some(t), _) => ("turn_first", Some(t)),
        (None, _) => ("other_background", None),
    }
}

fn make_gateway(state: Arc<Mutex<GatewayState>>) -> Magpie {
    Magpie::concurrent(move |req: &Request| {
        if let Some(reply) = harness::source_facts(req) {
            state.lock().unwrap().events.push(RequestEvent {
                purpose: "refiner_extract",
                tag: None,
                at_unix_ns: unix_ns(),
            });
            return reply;
        }
        let (purpose, tag) = classify_request(req);
        let at_unix_ns = unix_ns();
        if purpose == "refiner_person" {
            state.lock().unwrap().events.push(RequestEvent {
                purpose,
                tag: None,
                at_unix_ns,
            });
            return harness::says(r#"{"conclusions":[]}"#);
        }
        let mut st = state.lock().unwrap();
        st.events.push(RequestEvent {
            purpose,
            tag: tag.clone(),
            at_unix_ns,
        });
        if purpose == "turn_tool_followup" {
            return Reply::Stream(
                vec!["One ".into(), "found them.".into()],
                Some(mock_usage()),
            );
        }
        let Some(tag) = tag else {
            return Reply::Stream(vec!["Background ok.".into()], Some(mock_usage()));
        };
        st.first_arrival_order.push(tag.clone());
        if st.plain_tags.contains_key(&tag) {
            return Reply::Stream(vec!["One ".into(), "hello.".into()], Some(mock_usage()));
        }
        st.call_seq += 1;
        let call_id = format!("call_bench_{}", st.call_seq);
        let query = st
            .word_by_tag
            .get(&tag)
            .cloned()
            .unwrap_or_else(|| "plot0000".into());
        let calls = vec![(call_id, "search".into(), json!({ "query": query }))];
        if !st.release_all
            && let Some(rx) = st.gates.remove(&tag)
        {
            Reply::GatedCalls(calls, rx)
        } else {
            Reply::Asked(calls, mock_usage())
        }
    })
}

async fn seed_agents(db: &Database, agents: &[&str], lines: usize, rounds: usize) {
    let grouped = GROUP * rounds;
    for agent in agents {
        db.lina_core(&["agent", "set", agent, "--model", "test-model"]);
        db_batch(
            db,
            &format!(
                "INSERT INTO memory.lines (agent_id, who, at, grade, text)
                 SELECT '{agent}', 'survey', DATE '2026-01-01' + (i % 300), 'agent',
                        'Survey note ' || i || ': a ' || (ARRAY['marmot', 'heron', 'otter', 'lynx', 'ibex'])[1 + i % 5]
                        || CASE WHEN i <= {grouped} THEN ' was seen on plot' || lpad(((i - 1) / {GROUP})::text, 4, '0')
                                ELSE ' was seen near the ridge' END || '.'
                 FROM generate_series(1, {lines}) AS i"
            ),
        )
        .await;
    }
}

async fn engine_counts(api: &str) -> Result<(usize, usize), String> {
    let url = format!("{api}/status/checks");
    let val: Value = harness::client()
        .get(&url)
        .header("x-lina-token", server::TOKEN)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let running = val["engines"]["running"].as_u64().unwrap_or(0) as usize;
    let waiting = val["engines"]["waiting"].as_u64().unwrap_or(0) as usize;
    Ok((running, waiting))
}

async fn wait_counts(api: &str, want_running: usize, want_waiting: usize) -> Result<(), String> {
    let deadline = Instant::now() + WAIT_LIMIT;
    loop {
        if let Ok((r, w)) = engine_counts(api).await
            && r == want_running
            && w == want_waiting
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            let last = engine_counts(api).await;
            return Err(format!(
                "timed out waiting for running={want_running}, waiting={want_waiting}; last={last:?}"
            ));
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

#[derive(Default, Clone, Serialize)]
struct PoolSampleStats {
    samples: usize,
    peak_running: usize,
    peak_waiting: usize,
    peak_db_backends: usize,
    peak_active_db_backends: usize,
    peak_waiting_db_backends: usize,
    wait_event_types: BTreeMap<String, usize>,
}

struct SamplerHandle {
    stop: Arc<AtomicBool>,
    join: tokio::task::JoinHandle<PoolSampleStats>,
}

fn start_sampler(api: String, owner_dsn: String) -> SamplerHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let join = tokio::spawn(async move {
        let mut stats = PoolSampleStats::default();
        let owner = tokio_postgres::connect(&owner_dsn, tokio_postgres::NoTls)
            .await
            .ok();
        let client = owner.map(|(c, conn)| {
            tokio::spawn(conn);
            c
        });
        while !stop_flag.load(Ordering::Relaxed) {
            stats.samples += 1;
            if let Ok((r, w)) = engine_counts(&api).await {
                stats.peak_running = stats.peak_running.max(r);
                stats.peak_waiting = stats.peak_waiting.max(w);
            }
            if let Some(c) = &client
                && let Ok(rows) = c
                    .query(
                        "SELECT state, wait_event_type FROM pg_stat_activity \
                         WHERE datname = current_database() AND usename = 'lina_app'",
                        &[],
                    )
                    .await
            {
                let total = rows.len();
                let active = rows
                    .iter()
                    .filter(|r| r.get::<_, Option<&str>>(0) == Some("active"))
                    .count();
                let mut waiting = 0usize;
                for row in &rows {
                    if let Some(wt) = row.get::<_, Option<String>>(1)
                        && row.get::<_, Option<&str>>(0) == Some("active")
                    {
                        waiting += 1;
                        *stats.wait_event_types.entry(wt).or_default() += 1;
                    }
                }
                stats.peak_db_backends = stats.peak_db_backends.max(total);
                stats.peak_active_db_backends = stats.peak_active_db_backends.max(active);
                stats.peak_waiting_db_backends = stats.peak_waiting_db_backends.max(waiting);
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
        stats
    });
    SamplerHandle { stop, join }
}

impl SamplerHandle {
    async fn finish(self) -> PoolSampleStats {
        self.stop.store(true, Ordering::Relaxed);
        self.join.await.unwrap_or_default()
    }
}

struct TurnOutcome {
    tag: String,
    sent_unix_ns: u64,
    first_text_ms: Option<f64>,
    done_ms: Option<f64>,
    frames: Vec<Frame>,
    cancelled: bool,
    error: Option<String>,
}

fn arrived(body: &str, event: &str) -> bool {
    body.find(event)
        .is_some_and(|at| body[at..].contains("\n\n"))
}

async fn run_talk(agents_url: &str, agent: &str, tag: String, body_json: Value) -> TurnOutcome {
    let sent_i = Instant::now();
    let sent_unix_ns = unix_ns();
    let resp = harness::client()
        .post(format!("{agents_url}/{agent}/talk"))
        .header("x-lina-token", server::TOKEN)
        .json(&body_json)
        .send()
        .await;
    let mut resp = match resp {
        Ok(r) if r.status() == 200 => r,
        Ok(r) => {
            return TurnOutcome {
                tag,
                sent_unix_ns,
                first_text_ms: None,
                done_ms: None,
                frames: Vec::new(),
                cancelled: false,
                error: Some(format!("HTTP {}", r.status())),
            };
        }
        Err(e) => {
            return TurnOutcome {
                tag,
                sent_unix_ns,
                first_text_ms: None,
                done_ms: None,
                frames: Vec::new(),
                cancelled: false,
                error: Some(e.to_string()),
            };
        }
    };
    let mut raw = String::new();
    let mut first_text_ms = None;
    let mut done_ms = None;
    let deadline = sent_i + WAIT_LIMIT;
    while more(&mut resp, &mut raw, deadline, "the end of the turn").await {
        if first_text_ms.is_none() && arrived(&raw, "event: assistant.delta\n") {
            first_text_ms = Some(sent_i.elapsed().as_secs_f64() * 1000.0);
        }
        if done_ms.is_none() && arrived(&raw, "event: done\n") {
            done_ms = Some(sent_i.elapsed().as_secs_f64() * 1000.0);
        }
    }
    let frames = harness::frames(&raw);
    let events = ev_s(&frames);
    let cancelled = events.contains("run.cancelled");
    let error = if cancelled {
        None
    } else if done_ms.is_none() || events.contains("error") {
        Some(format!("unexpected event stream: {events}"))
    } else {
        None
    };
    TurnOutcome {
        tag,
        sent_unix_ns,
        first_text_ms,
        done_ms,
        frames,
        cancelled,
        error,
    }
}

#[derive(Default)]
struct StageSamples {
    send_to_spawn: Vec<f64>,
    spawn_to_hello: Vec<f64>,
    hello_to_open: Vec<f64>,
    open_to_say: Vec<f64>,
    say_to_first_model_req: Vec<f64>,
    send_to_first_model_req: Vec<f64>,
    send_to_first_text: Vec<f64>,
    send_to_done: Vec<f64>,
    clock_anomalies: u64,
    cancellations: u64,
    errors: Vec<String>,
    completed_turns: u64,
    wall_secs: f64,
    model_requests_total: u64,
    embedding_requests_total: u64,
    requests_by_purpose: BTreeMap<String, u64>,
}

impl StageSamples {
    fn json(&self) -> Value {
        let turns_per_sec =
            (self.wall_secs > 0.0).then(|| self.completed_turns as f64 / self.wall_secs);
        let reqs_per_sec =
            (self.wall_secs > 0.0).then(|| self.model_requests_total as f64 / self.wall_secs);
        json!({
            "completed_turns": self.completed_turns,
            "wall_secs": self.wall_secs,
            "throughput_turns_per_sec": turns_per_sec,
            "throughput_model_reqs_per_sec": reqs_per_sec,
            "cancellations": self.cancellations,
            "error_count": self.errors.len(),
            "errors": self.errors,
            "clock_anomalies": self.clock_anomalies,
            "model_requests_total": self.model_requests_total,
            "embedding_requests_total": self.embedding_requests_total,
            "requests_by_purpose": self.requests_by_purpose,
            "stages": {
                "send_to_spawn": stats_json(&self.send_to_spawn),
                "spawn_to_hello": stats_json(&self.spawn_to_hello),
                "hello_to_open": stats_json(&self.hello_to_open),
                "open_to_say": stats_json(&self.open_to_say),
                "say_to_first_model_req": stats_json(&self.say_to_first_model_req),
                "send_to_first_model_req": stats_json(&self.send_to_first_model_req),
                "send_to_first_text": stats_json(&self.send_to_first_text),
                "send_to_done": stats_json(&self.send_to_done),
            }
        })
    }
}

fn push_delta(vec: &mut Vec<f64>, anomalies: &mut u64, start: Option<u64>, end: Option<u64>) {
    if let (Some(s), Some(e)) = (start, end) {
        if let Some(d) = delta_ms(Some(s), Some(e)) {
            vec.push(d);
        } else {
            *anomalies += 1;
        }
    }
}

fn record_outcome(
    bucket: &mut StageSamples,
    outcome: &TurnOutcome,
    proxy: Option<&ProxyRecord>,
    first_model_ns: Option<u64>,
    expect_tool: bool,
    word: Option<&str>,
    gw_requests: &[Request],
) {
    if outcome.cancelled {
        bucket.cancellations += 1;
        return;
    }
    if let Some(err) = &outcome.error {
        bucket.errors.push(format!("{}: {err}", outcome.tag));
        return;
    }
    let events = ev_s(&outcome.frames);
    let has_tool = events.contains("tool.started") && events.contains("tool.completed");
    if has_tool != expect_tool {
        bucket.errors.push(format!(
            "{}: tool events {has_tool}, expected {expect_tool} ({events})",
            outcome.tag
        ));
        return;
    }
    if expect_tool && let Some(word) = word {
        let matched = gw_requests.iter().find(|r| {
            r.body["messages"].as_array().is_some_and(|msgs| {
                msgs.iter()
                    .any(|m| text_of(m).contains(&format!("[bench:{}]", outcome.tag)))
                    && msgs.last().is_some_and(|m| m["role"] == "tool")
            })
        });
        match matched.and_then(|r| results(&r.body).pop()) {
            Some((_, raw)) => {
                let ok = serde_json::from_str::<Value>(&raw).ok().is_some_and(|v| {
                    v["hits"].as_array().is_some_and(|hits| {
                        hits.len() == RECALL_RECORDS
                            && hits
                                .iter()
                                .all(|h| h["excerpt"].as_str().is_some_and(|e| e.contains(word)))
                    })
                });
                if !ok {
                    bucket.errors.push(format!(
                        "{}: expected {RECALL_RECORDS} hits containing {word}, got {raw}",
                        outcome.tag
                    ));
                    return;
                }
            }
            None => {
                bucket
                    .errors
                    .push(format!("{}: missing tool result request", outcome.tag));
                return;
            }
        }
    }
    let expected_reply = if expect_tool {
        "One found them."
    } else {
        "One hello."
    };
    let reply_ok = outcome
        .frames
        .iter()
        .find(|f| f.event == "assistant.completed")
        .and_then(|f| f.data["content"].as_str())
        .is_some_and(|c| c == expected_reply);
    if !reply_ok {
        bucket.errors.push(format!(
            "{}: expected reply {expected_reply:?} in assistant.completed",
            outcome.tag
        ));
        return;
    }
    bucket.completed_turns += 1;
    if let Some(t) = outcome.first_text_ms {
        bucket.send_to_first_text.push(t);
    }
    if let Some(d) = outcome.done_ms {
        bucket.send_to_done.push(d);
    }
    push_delta(
        &mut bucket.send_to_first_model_req,
        &mut bucket.clock_anomalies,
        Some(outcome.sent_unix_ns),
        first_model_ns,
    );
    if let Some(p) = proxy {
        push_delta(
            &mut bucket.send_to_spawn,
            &mut bucket.clock_anomalies,
            Some(outcome.sent_unix_ns),
            Some(p.spawn_unix_ns),
        );
        if let Some(v) = p.spawn_to_hello_ms {
            bucket.spawn_to_hello.push(v);
        }
        if let Some(v) = p.hello_to_open_ms {
            bucket.hello_to_open.push(v);
        }
        if let Some(v) = p.open_to_say_ms {
            bucket.open_to_say.push(v);
        }
        push_delta(
            &mut bucket.say_to_first_model_req,
            &mut bucket.clock_anomalies,
            p.say_unix_ns,
            first_model_ns,
        );
    }
}

fn attribute_requests(bucket: &mut StageSamples, events: &[RequestEvent], embed_delta: usize) {
    bucket.embedding_requests_total += embed_delta as u64;
    for ev in events {
        bucket.model_requests_total += 1;
        *bucket
            .requests_by_purpose
            .entry(ev.purpose.to_owned())
            .or_default() += 1;
    }
}

fn first_model_by_tag(events: &[RequestEvent]) -> HashMap<String, u64> {
    let mut map = HashMap::new();
    for ev in events {
        if ev.purpose == "turn_first"
            && let Some(tag) = &ev.tag
        {
            map.entry(tag.clone()).or_insert(ev.at_unix_ns);
        }
    }
    map
}

fn merge_pool(dst: &mut PoolSampleStats, src: PoolSampleStats) {
    dst.samples += src.samples;
    dst.peak_running = dst.peak_running.max(src.peak_running);
    dst.peak_waiting = dst.peak_waiting.max(src.peak_waiting);
    dst.peak_db_backends = dst.peak_db_backends.max(src.peak_db_backends);
    dst.peak_active_db_backends = dst.peak_active_db_backends.max(src.peak_active_db_backends);
    dst.peak_waiting_db_backends = dst
        .peak_waiting_db_backends
        .max(src.peak_waiting_db_backends);
    for (k, v) in src.wait_event_types {
        *dst.wait_event_types.entry(k).or_default() += v;
    }
}

#[derive(Default)]
struct RoundCounter(Mutex<HashMap<String, usize>>);

impl RoundCounter {
    fn next(&self, agent: &str) -> usize {
        let mut map = self.0.lock().unwrap();
        let slot = map.entry(agent.to_owned()).or_insert(0);
        let value = *slot;
        *slot += 1;
        value
    }
}

async fn wait_for_first_arrivals(
    gw_state: &Arc<Mutex<GatewayState>>,
    want: usize,
    prefix: Option<&str>,
) -> Result<(), String> {
    let deadline = Instant::now() + WAIT_LIMIT;
    loop {
        let count = {
            let st = gw_state.lock().unwrap();
            match prefix {
                Some(p) => st
                    .first_arrival_order
                    .iter()
                    .filter(|t| t.starts_with(p))
                    .count(),
                None => st.first_arrival_order.len(),
            }
        };
        if count >= want {
            return Ok(());
        }
        if Instant::now() >= deadline {
            let seen = gw_state.lock().unwrap().first_arrival_order.clone();
            return Err(format!(
                "timed out waiting for {want} gated model arrivals (prefix={prefix:?}); seen={seen:?}"
            ));
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

struct BurstCtx<'a> {
    core: &'a BenchCore,
    store: &'a Store,
    gw: &'a Magpie,
    gw_state: &'a Arc<Mutex<GatewayState>>,
    owner_dsn: &'a str,
    rounds: &'a RoundCounter,
    options: &'a Options,
}

struct BurstSpec<'a> {
    label: &'a str,
    agents: &'a [&'a str],
    plain: bool,
    timed: bool,
}

async fn run_burst_wave(
    ctx: &BurstCtx<'_>,
    spec: BurstSpec<'_>,
) -> (StageSamples, PoolSampleStats) {
    let BurstCtx {
        core,
        store,
        gw,
        gw_state,
        owner_dsn,
        rounds,
        options,
    } = ctx;
    let engine_limit = options.engine_limit;
    let hold_ms = options.hold_ms;
    let BurstSpec {
        label,
        agents,
        plain,
        timed,
    } = spec;
    core.clear_proxy_records();
    let (ev_before, req_before, emb_before) = {
        let mut st = gw_state.lock().unwrap();
        st.reset_wave();
        (
            st.events.len(),
            gw.requests().len(),
            gw.embedding_requests().len(),
        )
    };
    let n = agents.len();
    let mut specs = Vec::with_capacity(n);
    {
        let mut st = gw_state.lock().unwrap();
        for &agent in agents {
            let r = rounds.next(agent);
            assert!(
                r < options.rounds_reserved,
                "agent {agent} exceeded reserved rounds ({})",
                options.rounds_reserved
            );
            let word = format!("plot{r:04}");
            let tag = format!("{label}:{agent}:{r}");
            if plain {
                st.plain_tags.insert(tag.clone(), ());
            } else {
                st.word_by_tag.insert(tag.clone(), word.clone());
                if n >= engine_limit {
                    st.arm_gate(&tag);
                }
            }
            specs.push((agent, tag, word));
        }
    }

    let sampler = start_sampler(core.api.clone(), (*owner_dsn).to_owned());
    let wall_start = Instant::now();
    let barrier = Arc::new(Barrier::new(n));
    let mut handles = Vec::with_capacity(n);
    for (agent, tag, _) in &specs {
        let agents_url = core.agents.clone();
        let barrier = Arc::clone(&barrier);
        let tag = tag.clone();
        let agent = (*agent).to_owned();
        let msg = if plain {
            format!("[bench:{tag}] Say hello.")
        } else {
            format!("[bench:{tag}] Look up the survey notes.")
        };
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            run_talk(&agents_url, &agent, tag, typed(&msg)).await
        }));
    }

    let gate_err = if !plain && n >= engine_limit {
        let want_run = engine_limit.min(n);
        let want_wait = n.saturating_sub(engine_limit);
        let res = match wait_counts(&core.api, want_run, want_wait).await {
            Ok(()) => wait_for_first_arrivals(gw_state, want_run, None).await,
            Err(err) => Err(err),
        };
        if hold_ms > 0 {
            tokio::time::sleep(Duration::from_millis(hold_ms)).await;
        }
        gw_state.lock().unwrap().release_everything();
        res.err()
    } else {
        None
    };

    let mut outcomes = Vec::with_capacity(n);
    for h in handles {
        outcomes.push(h.await.unwrap());
    }
    let _ = wait_counts(&core.api, 0, 0).await;
    let wall_secs = wall_start.elapsed().as_secs_f64();
    let pool_stats = sampler.finish().await;

    let mut samples = StageSamples {
        wall_secs,
        ..StageSamples::default()
    };
    if let Some(err) = gate_err {
        samples.errors.push(format!("{label}: {err}"));
    }
    if timed {
        let proxy_records = core.read_proxy_records();
        let events = gw_state.lock().unwrap().events[ev_before..].to_vec();
        let gw_reqs = gw.requests()[req_before..].to_vec();
        let emb_delta = gw.embedding_requests().len() - emb_before;
        let first_by_tag = first_model_by_tag(&events);
        attribute_requests(&mut samples, &events, emb_delta);
        for (i, outcome) in outcomes.iter().enumerate() {
            record_outcome(
                &mut samples,
                outcome,
                proxy_records.get(&outcome.tag),
                first_by_tag.get(&outcome.tag).copied(),
                !plain,
                (!plain).then_some(specs[i].2.as_str()),
                &gw_reqs,
            );
            if outcome.error.is_none()
                && !outcome.cancelled
                && let Err(why) = verify_turn_usage(store, specs[i].0).await
            {
                samples.errors.push(why);
            }
        }
    }
    (samples, pool_stats)
}

async fn verify_turn_usage(store: &Store, agent: &str) -> Result<(), String> {
    let deadline = Instant::now() + WAIT_LIMIT;
    let row = loop {
        let row = store
            .scoped(&AgentId::new(agent), async |tx| {
                Ok(tx
                    .query_opt(
                        "SELECT state, usage FROM talk.turns ORDER BY seq DESC LIMIT 1",
                        &[],
                    )
                    .await?)
            })
            .await
            .map_err(|e| format!("{agent}: store error reading turn: {e}"))?;
        let terminal = row
            .as_ref()
            .is_some_and(|r| !matches!(r.get::<_, String>(0).as_str(), "queued" | "running"));
        if terminal || Instant::now() >= deadline {
            break row;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    };
    let Some(row) = row else {
        return Err(format!("{agent}: no turn row"));
    };
    let state: String = row.get(0);
    let usage: Option<Value> = row.get(1);
    if state != "complete" {
        return Err(format!("{agent}: final state {state}"));
    }
    let Some(usage) = usage else {
        return Err(format!("{agent}: missing persisted usage"));
    };
    if usage["prompt_tokens"] != json!(MOCK_PROMPT_TOKENS)
        || usage["completion_tokens"] != json!(MOCK_COMPLETION_TOKENS)
        || usage["total_tokens"] != json!(MOCK_PROMPT_TOKENS + MOCK_COMPLETION_TOKENS)
    {
        return Err(format!(
            "{agent}: expected usage prompt_tokens={MOCK_PROMPT_TOKENS}, completion_tokens={MOCK_COMPLETION_TOKENS}, got {usage}"
        ));
    }
    Ok(())
}

struct PhaseEnv<'a> {
    script_dir: &'a Path,
    real_runtime: &'a Path,
    options: &'a Options,
}

async fn verify_turn_reply(store: &Store, agent: &str, expected: &str) -> Result<(), String> {
    let content: Option<String> = store
        .scoped(&AgentId::new(agent), async |tx| {
            Ok(tx
                .query_opt(
                    "SELECT content FROM talk.messages WHERE role = 'assistant' AND content <> '' ORDER BY message_id DESC LIMIT 1",
                    &[],
                )
                .await?
                .map(|r| r.get(0)))
        })
        .await
        .map_err(|e| format!("{agent}: store error reading reply: {e}"))?;
    if content.as_deref() != Some(expected) {
        return Err(format!(
            "{agent}: expected reply {expected:?}, got {content:?}"
        ));
    }
    Ok(())
}

async fn run_mixed_phase(
    db: &Database,
    env: &PhaseEnv<'_>,
) -> (StageSamples, StageSamples, PoolSampleStats, bool, bool) {
    let all_agents: Vec<&str> = ROUTINE_AGENTS
        .iter()
        .copied()
        .chain(std::iter::once(MIXED_PERSON))
        .collect();
    seed_agents(
        db,
        &all_agents,
        env.options.corpus,
        env.options.rounds_reserved,
    )
    .await;
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let past =
        chrono::DateTime::<chrono::Utc>::from(SystemTime::now()) - chrono::TimeDelta::days(800);

    let gw_state = Arc::new(Mutex::new(GatewayState::default()));
    let gw = make_gateway(Arc::clone(&gw_state));

    let rounds = RoundCounter::default();
    let mut routine_specs = Vec::new();
    {
        let mut st = gw_state.lock().unwrap();
        for &agent in &ROUTINE_AGENTS {
            let r = rounds.next(agent);
            let word = format!("plot{r:04}");
            let tag = format!("mixed:routine:{agent}:{r}");
            st.word_by_tag.insert(tag.clone(), word.clone());
            st.arm_gate(&tag);
            routine_specs.push((agent, tag, word));
        }
    }
    for (agent, tag, _) in &routine_specs {
        let prompt = format!("[bench:{tag}] Look up the survey notes.");
        let routine = RoutineChange {
            cron: Some("0 0 1 1 *"),
            zone: Some("UTC"),
            prompt: Some(&prompt),
            check_script: None,
            condition: None,
            on: None,
            ..Default::default()
        };
        cron::set(&store, &AgentId::new(*agent), "bench", routine, past)
            .await
            .unwrap()
            .unwrap();
    }

    let home = tmp().join(format!("concurrent-bench-mixed-{}", process::id()));
    let _ = fs::remove_dir_all(&home);
    let timing_dir = home.join("engine/bench-timing");
    fs::create_dir_all(&timing_dir).unwrap();
    let proxy = write_proxy_script(env.script_dir, env.real_runtime, &timing_dir);
    let mut core = BenchCore::start(
        db,
        &gw,
        home.clone(),
        &proxy,
        env.options.engine_limit,
        false,
    );
    let sampler = start_sampler(core.api.clone(), db.owner_dsn());
    let wall_start = Instant::now();

    let mut person_samples = StageSamples::default();
    let mut routine_samples = StageSamples::default();
    let mut person_won_next = false;
    let mut queued_routine_completed = false;

    let occupying_ready = match wait_counts(&core.api, env.options.engine_limit, 1).await {
        Ok(()) => {
            wait_for_first_arrivals(&gw_state, env.options.engine_limit, Some("mixed:routine:"))
                .await
        }
        Err(err) => Err(err),
    };
    if let Err(err) = occupying_ready {
        person_samples.errors.push(err);
        gw_state.lock().unwrap().release_everything();
    } else {
        let pr = rounds.next(MIXED_PERSON);
        let pword = format!("plot{pr:04}");
        let ptag = format!("mixed:person:{MIXED_PERSON}:{pr}");
        {
            let mut st = gw_state.lock().unwrap();
            st.word_by_tag.insert(ptag.clone(), pword.clone());
            st.arm_gate(&ptag);
        }
        let agents_url = core.agents.clone();
        let ptag_c = ptag.clone();
        let person_task = tokio::spawn(async move {
            let msg = format!("[bench:{ptag_c}] Look up the survey notes.");
            run_talk(&agents_url, MIXED_PERSON, ptag_c, typed(&msg)).await
        });
        if let Err(err) = wait_counts(&core.api, env.options.engine_limit, 2).await {
            person_samples.errors.push(err);
            gw_state.lock().unwrap().release_everything();
            let _ = person_task.await;
        } else {
            if env.options.hold_ms > 0 {
                tokio::time::sleep(Duration::from_millis(env.options.hold_ms)).await;
            }
            let (first_arrived, before_release) = {
                let st = gw_state.lock().unwrap();
                (
                    st.first_arrival_order.first().cloned(),
                    st.first_arrival_order.len(),
                )
            };
            if let Some(tag) = first_arrived {
                gw_state.lock().unwrap().release_one(&tag);
            }
            let deadline = Instant::now() + WAIT_LIMIT;
            let next_tag = loop {
                let maybe = gw_state
                    .lock()
                    .unwrap()
                    .first_arrival_order
                    .get(before_release)
                    .cloned();
                if maybe.is_some() || Instant::now() >= deadline {
                    break maybe;
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            };
            person_won_next = next_tag.as_deref() == Some(ptag.as_str());
            if !person_won_next {
                person_samples.errors.push(format!(
                    "expected person {ptag} next after release, got {next_tag:?}"
                ));
            }
            gw_state.lock().unwrap().release_everything();
            let person_out = person_task.await.unwrap();
            let _ = wait_counts(&core.api, 0, 0).await;

            let proxy_records = core.read_proxy_records();
            let events = gw_state.lock().unwrap().events.clone();
            let gw_reqs = gw.requests();
            let (routine_events, person_events): (Vec<_>, Vec<_>) =
                events.into_iter().partition(|ev| {
                    ev.tag
                        .as_deref()
                        .is_some_and(|t| t.starts_with("mixed:routine:"))
                });
            let first_by_tag = first_model_by_tag(&person_events);
            let routine_first_by_tag = first_model_by_tag(&routine_events);
            attribute_requests(
                &mut person_samples,
                &person_events,
                gw.embedding_requests().len(),
            );
            attribute_requests(&mut routine_samples, &routine_events, 0);
            record_outcome(
                &mut person_samples,
                &person_out,
                proxy_records.get(&ptag),
                first_by_tag.get(&ptag).copied(),
                true,
                Some(&pword),
                &gw_reqs,
            );
            let mut routines_ok = 0usize;
            for (agent, rtag, rword) in &routine_specs {
                match verify_turn_usage(&store, agent).await {
                    Ok(()) => match verify_turn_reply(&store, agent, "One found them.").await {
                        Ok(()) => {
                            routines_ok += 1;
                            routine_samples.completed_turns += 1;
                        }
                        Err(why) => routine_samples.errors.push(why),
                    },
                    Err(why) => routine_samples.errors.push(why),
                }
                let matched = gw_reqs.iter().find(|r| {
                    r.body["messages"].as_array().is_some_and(|msgs| {
                        msgs.iter()
                            .any(|m| text_of(m).contains(&format!("[bench:{rtag}]")))
                            && msgs.last().is_some_and(|m| m["role"] == "tool")
                    })
                });
                let hits_ok = matched
                    .and_then(|r| results(&r.body).pop())
                    .and_then(|(_, raw)| serde_json::from_str::<Value>(&raw).ok())
                    .is_some_and(|v| {
                        v["hits"].as_array().is_some_and(|hits| {
                            hits.len() == RECALL_RECORDS
                                && hits.iter().all(|h| {
                                    h["excerpt"].as_str().is_some_and(|e| e.contains(rword))
                                })
                        })
                    });
                if !hits_ok {
                    routine_samples.errors.push(format!(
                        "{rtag}: expected {RECALL_RECORDS} search hits for {rword}"
                    ));
                    routines_ok = routines_ok.saturating_sub(1);
                }
                if let Some(p) = proxy_records.get(rtag) {
                    if let Some(v) = p.spawn_to_hello_ms {
                        routine_samples.spawn_to_hello.push(v);
                    }
                    if let Some(v) = p.hello_to_open_ms {
                        routine_samples.hello_to_open.push(v);
                    }
                    if let Some(v) = p.open_to_say_ms {
                        routine_samples.open_to_say.push(v);
                    }
                    push_delta(
                        &mut routine_samples.say_to_first_model_req,
                        &mut routine_samples.clock_anomalies,
                        p.say_unix_ns,
                        routine_first_by_tag.get(rtag).copied(),
                    );
                }
            }
            if let Err(why) = verify_turn_usage(&store, MIXED_PERSON).await {
                person_samples.errors.push(why);
            }
            let elapsed = wall_start.elapsed().as_secs_f64();
            person_samples.wall_secs = elapsed;
            routine_samples.wall_secs = elapsed;
            queued_routine_completed = routines_ok == ROUTINE_AGENTS.len();
        }
    }

    let pool_stats = sampler.finish().await;
    core.terminate();
    let _ = fs::remove_dir_all(&home);
    (
        person_samples,
        routine_samples,
        pool_stats,
        person_won_next,
        queued_routine_completed,
    )
}

async fn verify_invariants(
    db: &Database,
    script_dir: &Path,
    real_runtime: &Path,
    engine_limit: usize,
    corpus: usize,
    rounds_reserved: usize,
) -> Value {
    let rounds = RoundCounter::default();
    let mut errors = Vec::new();
    let agents: Vec<&str> = BURST_AGENTS
        .iter()
        .copied()
        .take(engine_limit + 1)
        .chain(std::iter::once(SERIAL_AGENT))
        .collect();
    seed_agents(db, &agents, corpus, rounds_reserved).await;
    let gw_state = Arc::new(Mutex::new(GatewayState::default()));
    let gw = make_gateway(Arc::clone(&gw_state));
    let home = tmp().join(format!("concurrent-bench-inv-{}", process::id()));
    let _ = fs::remove_dir_all(&home);
    let timing_dir = home.join("engine/bench-timing");
    fs::create_dir_all(&timing_dir).unwrap();
    let proxy = write_proxy_script(script_dir, real_runtime, &timing_dir);
    let mut core = BenchCore::start(db, &gw, home.clone(), &proxy, engine_limit, false);

    // 1. One conversation still runs one turn (after_this: true).
    let (r1, r2) = (rounds.next(SERIAL_AGENT), rounds.next(SERIAL_AGENT));
    let (t1, t2) = (format!("inv:serial:1:{r1}"), format!("inv:serial:2:{r2}"));
    {
        let mut st = gw_state.lock().unwrap();
        st.reset_wave();
        st.word_by_tag.insert(t1.clone(), format!("plot{r1:04}"));
        st.word_by_tag.insert(t2.clone(), format!("plot{r2:04}"));
        st.arm_gate(&t1);
    }
    let a1 = core.agents.clone();
    let t1c = t1.clone();
    let h1 = tokio::spawn(async move {
        run_talk(
            &a1,
            SERIAL_AGENT,
            t1c.clone(),
            typed_after(&format!("[bench:{t1c}] Look up the survey notes.")),
        )
        .await
    });
    let _ = wait_counts(&core.api, 1, 0).await;
    let _ = wait_for_first_arrivals(&gw_state, 1, None).await;
    let a2 = core.agents.clone();
    let t2c = t2.clone();
    let h2 = tokio::spawn(async move {
        run_talk(
            &a2,
            SERIAL_AGENT,
            t2c.clone(),
            typed_after(&format!("[bench:{t2c}] Look up the survey notes.")),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let second_started_early = gw_state
        .lock()
        .unwrap()
        .first_arrival_order
        .iter()
        .any(|t| t == &t2);
    gw_state.lock().unwrap().release_everything();
    let (o1, o2) = (h1.await.unwrap(), h2.await.unwrap());
    let _ = wait_counts(&core.api, 0, 0).await;
    let recs = core.read_proxy_records();
    let non_overlapping = match (recs.get(&t1), recs.get(&t2)) {
        (Some(p1), Some(p2)) => match (p1.exit_unix_ns, p2.spawn_unix_ns) {
            (Some(e1), s2) => e1 <= s2,
            _ => false,
        },
        _ => false,
    };
    let single_conv_ok =
        !second_started_early && o1.error.is_none() && o2.error.is_none() && non_overlapping;
    if !single_conv_ok {
        errors.push(format!(
            "single_conversation_serialized failed: early={second_started_early}, non_overlap={non_overlapping}, o1={:?}, o2={:?}",
            o1.error, o2.error
        ));
    }

    // 2. Released place returns after cancellation.
    gw_state.lock().unwrap().reset_wave();
    let mut fill_handles = Vec::new();
    for (i, &agent) in BURST_AGENTS.iter().enumerate().take(engine_limit) {
        let r = rounds.next(agent);
        let tag = format!("inv:cancel:fill:{i}:{r}");
        {
            let mut st = gw_state.lock().unwrap();
            st.word_by_tag.insert(tag.clone(), format!("plot{r:04}"));
            st.arm_gate(&tag);
        }
        let agents_url = core.agents.clone();
        fill_handles.push(tokio::spawn(async move {
            run_talk(
                &agents_url,
                agent,
                tag.clone(),
                typed(&format!("[bench:{tag}] Look up the survey notes.")),
            )
            .await
        }));
    }
    let cancel_agent = BURST_AGENTS[engine_limit];
    let rc = rounds.next(cancel_agent);
    let ctag = format!("inv:cancel:wait:{rc}");
    let holders_ready = match wait_counts(&core.api, engine_limit, 0).await {
        Ok(()) => wait_for_first_arrivals(&gw_state, engine_limit, None).await,
        Err(err) => Err(err),
    };
    let c_ok = if holders_ready.is_ok() {
        let a_url = core.agents.clone();
        let ctag_c = ctag.clone();
        let ca = cancel_agent.to_owned();
        let waiting_h = tokio::spawn(async move {
            run_talk(
                &a_url,
                &ca,
                ctag_c.clone(),
                typed(&format!("[bench:{ctag_c}] Look up the survey notes.")),
            )
            .await
        });
        let queued = wait_counts(&core.api, engine_limit, 1).await.is_ok();
        let stop = harness::client()
            .post(format!("{}/{cancel_agent}/talk/stop", core.agents))
            .header("x-lina-token", server::TOKEN)
            .send()
            .await;
        let stop_ok = stop.is_ok_and(|r| r.status() == 204);
        let cancelled = waiting_h.await.unwrap().cancelled;
        let returned_while_full = wait_counts(&core.api, engine_limit, 0).await.is_ok();
        gw_state.lock().unwrap().release_everything();
        for h in fill_handles {
            let _ = h.await;
        }
        let drained = wait_counts(&core.api, 0, 0).await.is_ok();
        queued && stop_ok && cancelled && returned_while_full && drained
    } else {
        gw_state.lock().unwrap().release_everything();
        for h in fill_handles {
            let _ = h.await;
        }
        false
    };
    if !c_ok {
        errors.push("cancel_returns_place failed".into());
    }
    core.terminate();

    // 3. Released place returns after failed start (invalid script + missing binary).
    let bad = home.join("bad-engine.sh");
    fs::write(&bad, "#!/bin/sh\necho invalid\n").unwrap();
    fs::set_permissions(&bad, fs::Permissions::from_mode(0o755)).unwrap();
    let mut bad_core = BenchCore::start(db, &gw, home.clone(), &bad, engine_limit, false);
    let fail1 = run_talk(
        &bad_core.agents,
        SERIAL_AGENT,
        "inv:fail:1".into(),
        typed("[bench:inv:fail:1] Hi"),
    )
    .await;
    let drained1 = wait_counts(&bad_core.api, 0, 0).await.is_ok();
    fs::remove_file(&bad).unwrap();
    let fail2 = run_talk(
        &bad_core.agents,
        SERIAL_AGENT,
        "inv:fail:2".into(),
        typed("[bench:inv:fail:2] Hi"),
    )
    .await;
    let drained2 = wait_counts(&bad_core.api, 0, 0).await.is_ok();
    bad_core.terminate();

    let mut rec_core = BenchCore::start(db, &gw, home.clone(), &proxy, engine_limit, false);
    let rr = rounds.next(SERIAL_AGENT);
    let rtag = format!("inv:recover:{rr}");
    gw_state.lock().unwrap().reset_wave();
    gw_state
        .lock()
        .unwrap()
        .word_by_tag
        .insert(rtag.clone(), format!("plot{rr:04}"));
    let recover = run_talk(
        &rec_core.agents,
        SERIAL_AGENT,
        rtag.clone(),
        typed(&format!("[bench:{rtag}] Look up the survey notes.")),
    )
    .await;
    let drained3 = wait_counts(&rec_core.api, 0, 0).await.is_ok();
    rec_core.terminate();
    let _ = fs::remove_dir_all(&home);
    let failed_start_ok = fail1.error.is_some()
        && fail2.error.is_some()
        && drained1
        && drained2
        && recover.error.is_none()
        && drained3;
    if !failed_start_ok {
        errors.push("failed_start_returns_place failed".into());
    }

    json!({
        "single_conversation_serialized": single_conv_ok,
        "cancel_returns_place": c_ok,
        "failed_start_returns_place": failed_start_ok,
        "errors": errors,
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

async fn pg_version(owner_dsn: &str) -> String {
    let Ok((client, conn)) = tokio_postgres::connect(owner_dsn, tokio_postgres::NoTls).await else {
        return "unknown".into();
    };
    tokio::spawn(conn);
    client
        .query_one("SELECT version()", &[])
        .await
        .ok()
        .map(|r| r.get::<_, String>(0))
        .unwrap_or_else(|| "unknown".into())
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
        "{:<24} {:<24} {:>10} {:>10} {:>8} {:>10} {:>10} {:>8}",
        "class", "stage", "p50 before", "p50 after", "change", "p95 before", "p95 after", "change"
    )
    .unwrap();
    let pct = |b: &Value, a: &Value| match (b.as_f64(), a.as_f64()) {
        (Some(b), Some(a)) if b > 0.0 => format!("{:+.1}%", (a / b - 1.0) * 100.0),
        _ => "-".into(),
    };
    let ms = |v: &Value| v.as_f64().map_or_else(|| "-".into(), |v| format!("{v:.1}"));
    for (class, data) in after["classes"].as_object().into_iter().flatten() {
        let Some(prev) = before["classes"][class]["stages"].as_object() else {
            writeln!(out, "{class:<24} not in the earlier report").unwrap();
            continue;
        };
        for (stage, val) in data["stages"].as_object().into_iter().flatten() {
            let Some(b) = prev.get(stage) else {
                continue;
            };
            writeln!(
                out,
                "{:<24} {:<24} {:>10} {:>10} {:>8} {:>10} {:>10} {:>8}",
                class,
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

async fn run(o: Options, real_runtime: PathBuf) -> Value {
    let rounds = RoundCounter::default();
    let mut classes: BTreeMap<String, StageSamples> = BTreeMap::new();
    let mut pool_by_class: BTreeMap<String, PoolSampleStats> = BTreeMap::new();
    let mut natives_after_cold: BTreeMap<String, usize> = BTreeMap::new();

    let db_main = database("concurrent_admission");
    let main_store = Store::connect(&db_main.app_dsn(), 2).await.unwrap();
    let pg_ver = pg_version(&db_main.owner_dsn()).await;
    seed_agents(&db_main, &BURST_AGENTS, o.corpus, o.rounds_reserved).await;
    let gw_state = Arc::new(Mutex::new(GatewayState::default()));
    let gw = make_gateway(Arc::clone(&gw_state));

    let script_dir = tmp().join(format!("concurrent-bench-scripts-{}", process::id()));
    let _ = fs::remove_dir_all(&script_dir);
    fs::create_dir_all(&script_dir).unwrap();

    let scenarios: Vec<(&str, usize, bool)> = vec![
        ("c1_plain", 1, true),
        ("c1", 1, false),
        ("c4", o.engine_limit.min(BURST_AGENTS.len()), false),
        ("c8", BURST_AGENTS.len(), false),
    ];

    for wave in 0..o.cold_waves {
        for &(name, count, plain) in &scenarios {
            let class = format!("cold_{name}");
            let home = tmp().join(format!(
                "concurrent-bench-cold-{name}-{}-{wave}",
                process::id()
            ));
            let _ = fs::remove_dir_all(&home);
            let timing_dir = home.join("engine/bench-timing");
            fs::create_dir_all(&timing_dir).unwrap();
            let proxy = write_proxy_script(&script_dir, &real_runtime, &timing_dir);
            let mut core =
                BenchCore::start(&db_main, &gw, home.clone(), &proxy, o.engine_limit, true);
            let owner_dsn = db_main.owner_dsn();
            let ctx = BurstCtx {
                core: &core,
                store: &main_store,
                gw: &gw,
                gw_state: &gw_state,
                owner_dsn: &owner_dsn,
                rounds: &rounds,
                options: &o,
            };
            let (s, p) = run_burst_wave(
                &ctx,
                BurstSpec {
                    label: &class,
                    agents: &BURST_AGENTS[..count],
                    plain,
                    timed: true,
                },
            )
            .await;
            merge_stage(classes.entry(class.clone()).or_default(), s);
            merge_pool(pool_by_class.entry(class.clone()).or_default(), p);
            natives_after_cold.insert(class, file_count(&home.join("engine/natives")));
            core.terminate();
            let _ = fs::remove_dir_all(&home);
        }
    }

    let warm_home = tmp().join(format!("concurrent-bench-warm-{}", process::id()));
    let _ = fs::remove_dir_all(&warm_home);
    let warm_timing = warm_home.join("engine/bench-timing");
    fs::create_dir_all(&warm_timing).unwrap();
    let warm_proxy = write_proxy_script(&script_dir, &real_runtime, &warm_timing);
    if o.warm_waves > 0 {
        let mut core = BenchCore::start(
            &db_main,
            &gw,
            warm_home.clone(),
            &warm_proxy,
            o.engine_limit,
            false,
        );
        let owner_dsn = db_main.owner_dsn();
        let ctx = BurstCtx {
            core: &core,
            store: &main_store,
            gw: &gw,
            gw_state: &gw_state,
            owner_dsn: &owner_dsn,
            rounds: &rounds,
            options: &o,
        };
        // Untimed warmup wave fills engine/natives and caches.
        let _ = run_burst_wave(
            &ctx,
            BurstSpec {
                label: "warmup",
                agents: &BURST_AGENTS[..1],
                plain: false,
                timed: false,
            },
        )
        .await;
        for _wave in 0..o.warm_waves {
            for &(name, count, plain) in &scenarios {
                let class = format!("warm_{name}");
                let (s, p) = run_burst_wave(
                    &ctx,
                    BurstSpec {
                        label: &class,
                        agents: &BURST_AGENTS[..count],
                        plain,
                        timed: true,
                    },
                )
                .await;
                merge_stage(classes.entry(class.clone()).or_default(), s);
                merge_pool(pool_by_class.entry(class).or_default(), p);
            }
        }
        core.terminate();
    }

    let db_mixed = database("concurrent_admission_mixed");
    let phase_env = PhaseEnv {
        script_dir: &script_dir,
        real_runtime: &real_runtime,
        options: &o,
    };
    let (mixed_p, mixed_r, mixed_pool, person_won_next, queued_routine_completed) =
        run_mixed_phase(&db_mixed, &phase_env).await;
    classes.insert("mixed_person".into(), mixed_p);
    classes.insert("mixed_routine".into(), mixed_r);
    pool_by_class.insert("mixed_person".into(), mixed_pool.clone());
    pool_by_class.insert("mixed_routine".into(), mixed_pool);

    let invariants = if o.skip_invariants {
        json!({"skipped": true})
    } else {
        let db_inv = database("concurrent_admission_inv");
        let mut inv = verify_invariants(
            &db_inv,
            &script_dir,
            &real_runtime,
            o.engine_limit,
            o.corpus,
            o.rounds_reserved,
        )
        .await;
        inv["person_took_next_place"] = json!(person_won_next);
        inv["queued_routine_completed"] = json!(queued_routine_completed);
        inv
    };

    let _ = fs::remove_dir_all(&warm_home);
    let _ = fs::remove_dir_all(&script_dir);

    let mut total_errors = 0usize;
    let mut classes_json = serde_json::Map::new();
    for (name, bucket) in &classes {
        total_errors += bucket.errors.len();
        let mut obj = bucket.json();
        if let Some(pool) = pool_by_class.get(name) {
            obj["pool"] = json!(pool);
        }
        classes_json.insert(name.clone(), obj);
    }
    if let Some(arr) = invariants["errors"].as_array() {
        total_errors += arr.len();
    }

    json!({
        "benchmark": "concurrent_admission",
        "format": 1,
        "versions": {
            "git_sha": cmd_line("git", &["rev-parse", "HEAD"]),
            "core_version": lina_core::VERSION,
            "rustc_version": cmd_line("rustc", &["--version"]),
            "postgres_version": pg_ver,
            "runtime_version": cmd_line(real_runtime.to_str().unwrap(), &["--version"]),
            "os_arch": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        },
        "config": {
            "engine_limit": o.engine_limit,
            "store_pool": o.store_pool(),
            "cold_waves": o.cold_waves,
            "warm_waves": o.warm_waves,
            "corpus_lines_per_agent": o.corpus,
            "lines_per_round_word": GROUP,
            "hits_per_search": RECALL_RECORDS,
            "hold_ms": o.hold_ms,
            "natives_files_after_cold_start": natives_after_cold,
        },
        "notes": {
            "enqueue_to_place": "core/src/talk/run.rs acquires Place immediately before pre-spawn prompt setup and spawn; send_to_spawn covers admission + enqueue_to_place + pre-spawn setup",
            "clock": "within-process spans use monotonic Instant; cross-process spans (send_to_spawn, say_to_first_model_req) use UNIX_EPOCH ns",
            "pool_wait": "pg_stat_activity samples backend wait_event_type and active lina_app connections; deadpool-postgres client-side checkout wait is not instrumented without storage changes",
        },
        "errors": total_errors,
        "invariants": invariants,
        "classes": classes_json,
    })
}

fn merge_stage(dst: &mut StageSamples, src: StageSamples) {
    dst.send_to_spawn.extend(src.send_to_spawn);
    dst.spawn_to_hello.extend(src.spawn_to_hello);
    dst.hello_to_open.extend(src.hello_to_open);
    dst.open_to_say.extend(src.open_to_say);
    dst.say_to_first_model_req
        .extend(src.say_to_first_model_req);
    dst.send_to_first_model_req
        .extend(src.send_to_first_model_req);
    dst.send_to_first_text.extend(src.send_to_first_text);
    dst.send_to_done.extend(src.send_to_done);
    dst.clock_anomalies += src.clock_anomalies;
    dst.cancellations += src.cancellations;
    dst.errors.extend(src.errors);
    dst.completed_turns += src.completed_turns;
    dst.wall_secs += src.wall_secs;
    dst.model_requests_total += src.model_requests_total;
    dst.embedding_requests_total += src.embedding_requests_total;
    for (k, v) in src.requests_by_purpose {
        *dst.requests_by_purpose.entry(k).or_default() += v;
    }
}

fn main() {
    let mut raw_args = std::env::args().skip(1);
    let first = raw_args.next();
    if first.as_deref() == Some("--proxy-runtime") {
        run_proxy_mode(raw_args);
    }
    let all_args: Vec<String> = first.into_iter().chain(raw_args).collect();
    let options = Options::parse(all_args.into_iter());
    let engine = std::env::var_os("LINA_AGENT_RUNTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| usage("LINA_AGENT_RUNTIME must name a built lina-agent-runtime"));
    if !engine.is_absolute() || !engine.is_file() {
        usage(&format!(
            "LINA_AGENT_RUNTIME must be the absolute path of a built lina-agent-runtime, not {}",
            engine.display()
        ));
    }

    let run_options = options.clone();
    let report = thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(run(run_options, engine))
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
        println!("concurrent_admission: report written to {}", path.display());
    }
    if report["errors"].as_u64().unwrap_or(0) > 0 {
        eprintln!(
            "concurrent_admission: {} errors; inspect report before interpreting timings",
            report["errors"]
        );
        process::exit(1);
    }
}
