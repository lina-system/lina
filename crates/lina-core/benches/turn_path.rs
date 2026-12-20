//! The fixed turn-path benchmark (lina#1146): `lina-core serve` on the real engine against a throwaway test store and
//! a scripted mock gateway, timing what a turn costs apart from the model. Nothing reaches a live service or a paid
//! model. How to run it and what each number covers: docs/core/bench.md.

use std::fmt::Write as _;
use std::io::{BufRead as _, BufReader};
use std::process::{self, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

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
    Core, Database, Duration, Frame, Instant, Magpie, Path, PathBuf, Reply, Request, Value, alpha,
    database, db_batch, ev_s, fs, json, more, results, says, settled, source_facts, talk, text_of,
    tmp, typed,
};

/// Agent whose own memory holds the seeded corpus: its turns time a whole tool turn and a search that finds hits.
const SEEDED: &str = "alpha";
/// Agent with nothing in memory: its search finds nothing, so its tool round is the boundary with almost no work.
const EMPTY: &str = "beta";
/// Agent whose turns call no tool: the first streamed text of the turn.
const PLAIN: &str = "gamma";
const PLAIN_ASK: &str = "Say hello.";
const TOOL_ASK: &str = "Look up the survey notes.";
/// Corpus lines that hold one round's search word. A search keeps from its results the memory records it already
/// returned in the conversation, so each round searches a word of its own (`plot0000`, `plot0001`, ...) that no
/// message the benchmark sends holds.
const GROUP: usize = 10;
/// The most memory records one search returns (`memory::recall`'s `RECORDS`): a round's group holds more.
const RECALL_RECORDS: usize = 6;
/// The core gives an engine this long to say `hello` (`wire::pump::HELLO_LIMIT`).
const HELLO_LIMIT: Duration = Duration::from_secs(60);
/// What the core passes on to an engine of a turn from its own environment.
const INHERITED: [&str; 5] = ["PATH", "HOME", "USER", "LANG", "LC_ALL"];

#[derive(Clone)]
struct Options {
    turns: usize,
    warmup: usize,
    cold: usize,
    warm: usize,
    corpus: usize,
    /// Warmup and timed rounds together.
    rounds: usize,
    json: Option<PathBuf>,
    compare: Option<PathBuf>,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = String>) -> Self {
        let mut o = Self {
            turns: 30,
            warmup: 3,
            cold: 5,
            warm: 20,
            corpus: 5000,
            rounds: 0,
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
            match arg.as_str() {
                // cargo bench passes it to every bench binary.
                "--bench" => {}
                "--turns" => o.turns = count(value()),
                "--warmup" => o.warmup = count(value()),
                "--cold" => o.cold = count(value()),
                "--warm" => o.warm = count(value()),
                "--corpus" => o.corpus = count(value()),
                "--json" => o.json = Some(value().into()),
                "--compare" => o.compare = Some(value().into()),
                other => usage(&format!("unknown argument {other:?}")),
            }
        }
        if o.turns == 0 || o.cold == 0 || o.warm == 0 {
            usage("--turns, --cold and --warm need at least 1");
        }
        o.rounds = o
            .warmup
            .checked_add(o.turns)
            .filter(|r| *r <= 9999)
            .unwrap_or_else(|| usage("--warmup and --turns together may be at most 9999"));
        if o.corpus > i32::MAX as usize {
            usage("--corpus may be at most 2147483647");
        }
        if o.corpus < GROUP * o.rounds {
            usage(&format!(
                "--corpus needs at least {} lines: {GROUP} for each of the {} rounds",
                GROUP * o.rounds,
                o.rounds
            ));
        }
        o
    }
}

fn usage(problem: &str) -> ! {
    eprintln!(
        "turn_path: {problem}\nusage: turn_path [--turns N] [--warmup N] [--cold N] [--warm N] [--corpus N] [--json PATH] [--compare PATH]"
    );
    process::exit(2);
}

/// One metric's timings in milliseconds, the work its samples did, and the samples that failed and were not timed.
struct Metric {
    name: &'static str,
    what: &'static str,
    samples: Vec<f64>,
    work: u64,
    work_unit: &'static str,
    errors: u64,
    failures: Vec<String>,
}

impl Metric {
    fn new(name: &'static str, what: &'static str, work_unit: &'static str) -> Self {
        Self {
            name,
            what,
            samples: Vec::new(),
            work: 0,
            work_unit,
            errors: 0,
            failures: Vec::new(),
        }
    }

    fn took(&mut self, took: Duration, work: u64) {
        self.samples.push(took.as_secs_f64() * 1000.0);
        self.work += work;
    }

    fn failed(&mut self, why: String) {
        self.errors += 1;
        self.failures.push(why);
    }

    fn json(&self) -> Value {
        let mut sorted = self.samples.clone();
        sorted.sort_by(f64::total_cmp);
        let at = |q: f64| nearest_rank(&sorted, q);
        let mean = (!sorted.is_empty()).then(|| sorted.iter().sum::<f64>() / sorted.len() as f64);
        json!({
            "name": self.name,
            "what": self.what,
            "n": sorted.len(),
            "work": self.work,
            "work_unit": self.work_unit,
            "errors": self.errors,
            "failures": self.failures,
            "min_ms": sorted.first(),
            "p50_ms": at(0.50),
            "p95_ms": at(0.95),
            "max_ms": sorted.last(),
            "mean_ms": mean,
            "samples_ms": self.samples,
        })
    }
}

/// The nearest-rank percentile: a sample that was measured, never a value between two.
fn nearest_rank(sorted: &[f64], q: f64) -> Option<f64> {
    let rank = (q * sorted.len() as f64).ceil() as usize;
    sorted.get(rank.max(1) - 1).copied()
}

struct Metrics {
    turn_full: Metric,
    ttft: Metric,
    tool_overhead: Metric,
    memory_search: Metric,
    engine_cold: Metric,
    engine_warm: Metric,
}

impl Metrics {
    fn new() -> Self {
        Self {
            turn_full: Metric::new(
                "turn_full",
                "message sent to the reply's done frame, through one search call and the final reply",
                "model requests",
            ),
            ttft: Metric::new(
                "ttft",
                "message sent to the first assistant.delta frame of a turn with no tool call",
                "turns",
            ),
            tool_overhead: Metric::new(
                "tool_overhead",
                "gateway receives the request it answers with a search call to gateway receives the request with the result, empty memory",
                "tool results checked",
            ),
            memory_search: Metric::new(
                "memory_search",
                "gateway receives the request it answers with a search call to gateway receives the request with the result, seeded memory",
                "hits returned",
            ),
            engine_cold: Metric::new(
                "engine_start_cold",
                "engine spawned on an empty engine home to its hello frame",
                "engines started and ended",
            ),
            engine_warm: Metric::new(
                "engine_start_warm",
                "engine spawned on an engine home an engine already used to its hello frame",
                "engines started and ended",
            ),
        }
    }

    fn all(&self) -> [&Metric; 6] {
        [
            &self.turn_full,
            &self.ttft,
            &self.tool_overhead,
            &self.memory_search,
            &self.engine_cold,
            &self.engine_warm,
        ]
    }

    fn errors(&self) -> u64 {
        self.all().iter().map(|m| m.errors).sum()
    }
}

fn main() {
    let options = Options::parse(std::env::args().skip(1));
    // The core and this benchmark each start the engine from a folder of their own.
    let engine = std::env::var_os("LINA_AGENT_RUNTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| usage("LINA_AGENT_RUNTIME must name a built lina-agent-runtime"));
    if !engine.is_absolute() || !engine.is_file() {
        usage(&format!(
            "LINA_AGENT_RUNTIME must be the absolute path of a built lina-agent-runtime, not {}",
            engine.display()
        ));
    }
    let run = options.clone();
    // The cores' homes are thread-local and removed when their thread ends, which the main thread's never do.
    let (metrics, natives) = thread::spawn(move || {
        let mut metrics = Metrics::new();
        let natives = engine_starts(&run, &mut metrics);
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(turns(&run, &mut metrics));
        (metrics, natives)
    })
    .join()
    .unwrap();

    let report = json!({
        "benchmark": "turn_path",
        "format": 1,
        "config": {
            "turns": options.turns,
            "warmup_turns": options.warmup,
            "cold_engines": options.cold,
            "warm_engines": options.warm,
            "corpus_lines": options.corpus,
            "lines_per_round_word": GROUP,
            "hits_per_search": RECALL_RECORDS,
            "natives_files_after_cold_start": natives,
        },
        "errors": metrics.errors(),
        "metrics": metrics.all().map(Metric::json),
    });
    print!("{}", table(&report));
    if let Some(path) = &options.compare {
        let before = fs::read_to_string(path)
            .unwrap_or_else(|e| usage(&format!("reading {}: {e}", path.display())));
        let before: Value = serde_json::from_str(&before)
            .unwrap_or_else(|e| usage(&format!("{} is not a report: {e}", path.display())));
        print!("{}", compare(&before, &report));
    }
    if let Some(path) = &options.json {
        fs::write(path, format!("{report:#}\n")).unwrap();
        println!("turn_path: report written to {}", path.display());
    }
    if metrics.errors() > 0 {
        eprintln!(
            "turn_path: {} errors; these timings are not valid",
            metrics.errors()
        );
        process::exit(1);
    }
}

fn ms(v: &Value) -> String {
    v.as_f64().map_or_else(|| "-".into(), |v| format!("{v:.1}"))
}

fn table(report: &Value) -> String {
    let mut out = String::new();
    let c = &report["config"];
    writeln!(
        out,
        "\nturn_path: {} timed turns per scenario after {} warmup, {} cold and {} warm engine starts, {} corpus lines",
        c["turns"], c["warmup_turns"], c["cold_engines"], c["warm_engines"], c["corpus_lines"]
    )
    .unwrap();
    writeln!(
        out,
        "{:<18} {:>4} {:>7} {:>6} {:>9} {:>9} {:>9} {:>9} {:>9}  work unit",
        "metric", "n", "work", "errors", "min ms", "p50 ms", "p95 ms", "max ms", "mean ms"
    )
    .unwrap();
    for m in report["metrics"].as_array().unwrap() {
        writeln!(
            out,
            "{:<18} {:>4} {:>7} {:>6} {:>9} {:>9} {:>9} {:>9} {:>9}  {}",
            m["name"].as_str().unwrap(),
            m["n"].to_string(),
            m["work"].to_string(),
            m["errors"].to_string(),
            ms(&m["min_ms"]),
            ms(&m["p50_ms"]),
            ms(&m["p95_ms"]),
            ms(&m["max_ms"]),
            ms(&m["mean_ms"]),
            m["work_unit"].as_str().unwrap(),
        )
        .unwrap();
        for failure in m["failures"].as_array().unwrap() {
            writeln!(out, "  failed: {}", failure.as_str().unwrap()).unwrap();
        }
    }
    out
}

/// Each metric's p50 and p95 beside the same metric of an earlier report, with the change in percent.
fn compare(before: &Value, after: &Value) -> String {
    let mut out = String::new();
    writeln!(
        out,
        "\ncompared with the earlier report (change = after / before - 1)"
    )
    .unwrap();
    writeln!(
        out,
        "{:<18} {:>10} {:>10} {:>8} {:>10} {:>10} {:>8}",
        "metric", "p50 before", "p50 after", "change", "p95 before", "p95 after", "change"
    )
    .unwrap();
    let earlier = |name: &Value| {
        before["metrics"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|m| m["name"] == *name)
    };
    let change = |b: &Value, a: &Value| match (b.as_f64(), a.as_f64()) {
        (Some(b), Some(a)) if b > 0.0 => format!("{:+.1}%", (a / b - 1.0) * 100.0),
        _ => "-".into(),
    };
    for m in after["metrics"].as_array().unwrap() {
        let Some(b) = earlier(&m["name"]) else {
            writeln!(
                out,
                "{:<18} not in the earlier report",
                m["name"].as_str().unwrap()
            )
            .unwrap();
            continue;
        };
        writeln!(
            out,
            "{:<18} {:>10} {:>10} {:>8} {:>10} {:>10} {:>8}",
            m["name"].as_str().unwrap(),
            ms(&b["p50_ms"]),
            ms(&m["p50_ms"]),
            change(&b["p50_ms"], &m["p50_ms"]),
            ms(&b["p95_ms"]),
            ms(&m["p95_ms"]),
            change(&b["p95_ms"], &m["p95_ms"]),
        )
        .unwrap();
    }
    out
}

/// Times `lina-agent-runtime lina` from its spawn to its `hello` frame, launched as the core launches the engine of a turn,
/// then closes its input so it ends. Returns the time and whether it said hello and ended cleanly.
fn engine_start(home: &Path) -> Result<Duration, String> {
    let scratch = home.join("tmp");
    fs::create_dir_all(&scratch).map_err(|e| format!("making {}: {e}", scratch.display()))?;
    let natives = home.join("natives");
    let mut command = Command::new(server::engine());
    command
        .arg("lina")
        .current_dir(home)
        .env_clear()
        .envs(lina_core::wire::pump::runtime_env(home, &natives))
        .envs(
            INHERITED
                .iter()
                .filter_map(|k| Some((*k, std::env::var_os(k)?))),
        )
        .env("TMPDIR", &scratch)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let started = Instant::now();
    let mut child = command
        .spawn()
        .map_err(|e| format!("spawning the engine: {e}"))?;
    let stdout = child.stdout.take().unwrap();
    let (said, heard) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let read = BufReader::new(stdout).read_line(&mut line);
        let _ = said.send((started.elapsed(), read.map(|_| line)));
    });
    let first = heard.recv_timeout(HELLO_LIMIT);
    // End of input: the engine leaves its frame loop and exits.
    drop(child.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let (took, line) = match first {
        Ok((took, Ok(line))) => (took, line),
        Ok((_, Err(e))) => return Err(format!("reading the engine's first frame: {e}")),
        Err(_) => return Err(format!("no frame within {}s", HELLO_LIMIT.as_secs())),
    };
    let frame: Value = serde_json::from_str(&line).unwrap_or_default();
    if frame["type"] != "hello" {
        return Err(format!("the first frame was {line:?}, not hello"));
    }
    match status {
        Some(s) if s.success() => Ok(took),
        Some(s) => Err(format!("the engine ended with {s} after its input closed")),
        None => Err("the engine did not end within 30s of its input closing".into()),
    }
}

fn file_count(dir: &Path) -> usize {
    fs::read_dir(dir).map_or(0, |entries| entries.count())
}

/// Cold: each start on an engine home of its own that no engine has used. Warm: every start on one home, after one
/// untimed start has prepared it. Returns how many files the cold starts left in their natives folder, so the report
/// shows whether a cold start included unpacking the native add-on.
fn engine_starts(o: &Options, m: &mut Metrics) -> usize {
    let root = tmp().join(format!("turn-bench-engines-{}", process::id()));
    let _ = fs::remove_dir_all(&root);
    let mut natives = 0;
    for i in 0..o.cold {
        let home = root.join(format!("cold-{i}"));
        match engine_start(&home) {
            Ok(took) => m.engine_cold.took(took, 1),
            Err(why) => m.engine_cold.failed(format!("cold start {i}: {why}")),
        }
        natives = file_count(&home.join("natives"));
        let _ = fs::remove_dir_all(&home);
    }
    let home = root.join("warm");
    if let Err(why) = engine_start(&home) {
        m.engine_warm
            .failed(format!("preparing the warm home: {why}"));
    }
    for i in 0..o.warm {
        match engine_start(&home) {
            Ok(took) => m.engine_warm.took(took, 1),
            Err(why) => m.engine_warm.failed(format!("warm start {i}: {why}")),
        }
    }
    let _ = fs::remove_dir_all(&root);
    natives
}

/// The mock gateway's script, the same for every run: a tool turn asks for one `search` of the round's word, then
/// answers; a plain turn answers at once. Each scripted request's arrival is stamped, in the order the mock logs the
/// requests.
fn gateway(stamps: Arc<Mutex<Vec<Instant>>>, word: Arc<Mutex<String>>) -> Magpie {
    let mut calls = 0u64;
    Magpie::answering_with_background(refiners, move |req: &Request| {
        stamps.lock().unwrap().push(Instant::now());
        let last = req.body["messages"].as_array().and_then(|m| m.last());
        let said = |text: &str| Reply::Stream(vec!["One ".into(), text.into()], None);
        match last {
            Some(m) if m["role"] == "tool" => said("found them."),
            Some(m) if m["role"] == "user" && text_of(m).contains(PLAIN_ASK) => said("hello."),
            _ => {
                calls += 1;
                let query = word.lock().unwrap().clone();
                Reply::Calls(vec![(
                    format!("call_bench_{calls}"),
                    "search".into(),
                    json!({ "query": query }),
                )])
            }
        }
    })
}

/// Requests no turn makes, kept out of the turn script and its stamps: the extract refiner's for a read source, and
/// the person refiner's once a conversation holds enough of the person's words (`memory::refine::person`'s `DUE`).
/// Both are told there is nothing to keep, so the refiner moves its mark on and does not ask again for that text.
fn refiners(req: &Request) -> Option<Reply> {
    source_facts(req).or_else(|| {
        let system = req.body["messages"][0]["content"].as_str()?;
        system
            .contains("explicit atomic facts")
            .then(|| says(r#"{"conclusions":[]}"#))
    })
}

fn round_word(round: usize) -> String {
    format!("plot{round:04}")
}

/// Lines in the seeded agent's own memory: the first `GROUP` lines of each round hold its word, the rest only fill
/// the memory the search runs over.
async fn seed(db: &Database, lines: usize, rounds: usize) {
    let grouped = GROUP * rounds;
    db_batch(db, &format!(
        "INSERT INTO memory.lines (agent_id, who, at, grade, text)
         SELECT '{SEEDED}', 'survey', DATE '2026-01-01' + (i % 300), 'agent',
                'Survey note ' || i || ': a ' || (ARRAY['marmot', 'heron', 'otter', 'lynx', 'ibex'])[1 + i % 5]
                || CASE WHEN i <= {grouped} THEN ' was seen on plot' || lpad(((i - 1) / {GROUP})::text, 4, '0')
                        ELSE ' was seen near the ridge' END || '.'
         FROM generate_series(1, {lines}) AS i"
    ))
    .await;
}

/// A turn as the person's client sees it: when the first streamed text and the `done` frame had fully arrived.
struct Turn {
    first_text: Option<Duration>,
    done: Option<Duration>,
    frames: Vec<Frame>,
}

/// Whether the body holds the whole of an `event` frame: a frame ends with a blank line.
fn arrived(body: &str, event: &str) -> bool {
    body.find(event)
        .is_some_and(|at| body[at..].contains("\n\n"))
}

async fn turn(core: &Core, agent: &str, msg: &str) -> Turn {
    let sent = Instant::now();
    let mut resp = talk(core, agent, typed(msg)).await;
    let (mut body, mut first_text, mut done) = (String::new(), None, None);
    let deadline = sent + harness::WAIT;
    while more(&mut resp, &mut body, deadline, "the end of the turn").await {
        if first_text.is_none() && arrived(&body, "event: assistant.delta\n") {
            first_text = Some(sent.elapsed());
        }
        if done.is_none() && arrived(&body, "event: done\n") {
            done = Some(sent.elapsed());
        }
    }
    Turn {
        first_text,
        done,
        frames: harness::frames(&body),
    }
}

/// What one turn of a scenario left: its timings, and the scripted requests it made with their arrival stamps.
struct Ran {
    turn: Turn,
    requests: Vec<Request>,
    stamps: Vec<Instant>,
}

impl Ran {
    /// Why the turn is not the one the script plays, if it is not.
    fn wrong(&self, requests: usize, tool: bool) -> Option<String> {
        let events = ev_s(&self.turn.frames);
        let tools = events.contains("tool.started") && events.contains("tool.completed");
        if self.turn.done.is_none() || !events.ends_with("done") || events.contains("error") {
            Some(format!("the turn did not end with done: {events}"))
        } else if self.requests.len() != requests || self.stamps.len() != requests {
            Some(format!(
                "{} model requests, not {requests}",
                self.requests.len()
            ))
        } else if tools != tool {
            Some(format!("tool events {tools}, expected {tool}: {events}"))
        } else {
            None
        }
    }

    /// The hits of the one `search` result the turn's second request carried, each holding the searched word.
    fn hits(&self, word: &str) -> Result<usize, String> {
        let result = results(&self.requests[1].body)
            .pop()
            .ok_or("the second request carried no tool result")?
            .1;
        let parsed: Value = serde_json::from_str(&result)
            .map_err(|_| format!("the search result is not JSON: {result}"))?;
        let hits = parsed["hits"]
            .as_array()
            .ok_or_else(|| format!("the search result has no hits: {result}"))?;
        if hits
            .iter()
            .any(|h| !h["excerpt"].as_str().is_some_and(|e| e.contains(word)))
        {
            return Err(format!("a hit does not hold {word}: {result}"));
        }
        Ok(hits.len())
    }

    /// From the gateway receiving the request it answers with the call to the gateway receiving the request that
    /// carries the result. The mock's reply is written at once, so no model time is in it.
    fn round(&self) -> Duration {
        self.stamps[1] - self.stamps[0]
    }
}

async fn ran(
    db: &Database,
    core: &Core,
    m: &Magpie,
    stamps: &Mutex<Vec<Instant>>,
    agent: &str,
    msg: &str,
) -> Ran {
    let before = m.requests().len();
    let turn = turn(core, agent, msg).await;
    // Not timed: the next turn starts only after this one's rows are written.
    settled(db, m, before).await;
    Ran {
        turn,
        requests: m.requests()[before..].to_vec(),
        stamps: stamps.lock().unwrap()[before..].to_vec(),
    }
}

/// Each round runs the three scenarios in turn, so drift over the run reaches all of them alike. The first
/// `warmup` rounds are not timed: they start the core's own engines and fill its caches.
async fn turns(o: &Options, m: &mut Metrics) {
    let db = database("turn_bench");
    alpha(&db);
    for agent in [EMPTY, PLAIN] {
        db.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    seed(&db, o.corpus, o.rounds).await;
    let stamps = Arc::new(Mutex::new(Vec::new()));
    let word = Arc::new(Mutex::new(String::new()));
    let gw = gateway(Arc::clone(&stamps), Arc::clone(&word));
    let core = Core::start(&db, &gw);
    for round in 0..o.rounds {
        let timed = round >= o.warmup;
        let searched = round_word(round);
        word.lock().unwrap().clone_from(&searched);

        let plain = ran(&db, &core, &gw, &stamps, PLAIN, PLAIN_ASK).await;
        match (plain.wrong(1, false), plain.turn.first_text) {
            (Some(why), _) => m.ttft.failed(format!("round {round}: {why}")),
            (None, None) => m.ttft.failed(format!("round {round}: no assistant.delta")),
            (None, Some(t)) if timed => m.ttft.took(t, 1),
            (None, Some(_)) => {}
        }

        let seeded = ran(&db, &core, &gw, &stamps, SEEDED, TOOL_ASK).await;
        match seeded
            .wrong(2, true)
            .map_or_else(|| seeded.hits(&searched), Err)
        {
            Err(why) => {
                m.turn_full.failed(format!("round {round}: {why}"));
                m.memory_search.failed(format!("round {round}: {why}"));
            }
            Ok(hits) if hits != RECALL_RECORDS => {
                let why = format!("round {round}: {hits} hits, not {RECALL_RECORDS}");
                m.turn_full.failed(why.clone());
                m.memory_search.failed(why);
            }
            Ok(hits) if timed => {
                m.turn_full.took(seeded.turn.done.unwrap(), 2);
                m.memory_search.took(seeded.round(), hits as u64);
            }
            Ok(_) => {}
        }

        let empty = ran(&db, &core, &gw, &stamps, EMPTY, TOOL_ASK).await;
        match empty
            .wrong(2, true)
            .map_or_else(|| empty.hits(&searched), Err)
        {
            Err(why) => m.tool_overhead.failed(format!("round {round}: {why}")),
            Ok(0) if timed => m.tool_overhead.took(empty.round(), 1),
            Ok(0) => {}
            Ok(hits) => m
                .tool_overhead
                .failed(format!("round {round}: {hits} hits in an empty memory")),
        }
    }
}
