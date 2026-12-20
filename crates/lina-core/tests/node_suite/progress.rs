//! `PROGRESS.md` on the real node path (lina#165): a worker writes the file, `lina-node` reads and sends it, the run's
//! node is lost, and a run of the same task on another node, with no session of the first, starts from what the core
//! holds. The engine is a script that speaks the engine's frames and moves the file the test hands it into place.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use lina_core::goals::{self, NewRun, RunId, StartedBy, TaskId, progress};
use lina_core::permissions::redact::SECRET;
use serde_json::Value;

use super::lina_node::Runner;
use super::{Harness, TaskOpts};

/// Moves each `step-N.md` the test leaves in its folder to `PROGRESS.md` and ends the step with a session line, as
/// the engine ends one with the line of its tool result. It keeps the first message and every later frame it is sent.
const WORKER: &str = r#"#!/bin/sh
case "${1:-}" in
--version) echo 'lina-agent-runtime/test'; exit 0;;
lina) ;;
*) exit 1;;
esac
echo '{"type":"hello","version":1,"build":"test"}'
read -r open || exit 0
read -r said || exit 0
printf '%s\n' "$said" > said.json
exec 3<&0
cat <&3 > told.jsonl &
told=$!
n=1
while kill -0 "$told" 2>/dev/null; do
  if [ -e "step-$n.md" ]; then
    mv "step-$n.md" PROGRESS.md
    echo '{"type":"line","line":"{}"}'
    n=$((n + 1))
  fi
  sleep 0.1
done
"#;

/// A space follows it in the files: the masking takes a value up to the next whitespace.
const KEY: &str = "sk-proof-7f3a9c";
const WAIT: Duration = Duration::from_secs(60);

struct Run {
    h: Harness,
    task: TaskId,
    run: RunId,
    node: Runner,
    steps: usize,
}

async fn wait<T>(what: &str, mut probe: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = probe().await {
            return found;
        }
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A file of plain notes at least `bytes` long, which no masking rule touches.
fn notes(bytes: usize) -> String {
    let mut text = String::new();
    let mut row = 0;
    while text.len() < bytes {
        row += 1;
        text.push_str(&format!(
            "Note: row {row:05} of the orchard has ripe apples.\n"
        ));
    }
    text
}

fn work(h: &Harness, folder: &str, task: TaskId) -> PathBuf {
    h.task_dir(folder, task).join("work")
}

/// The first message a worker on `folder` was given, once its engine started.
async fn said(h: &Harness, folder: &str, task: TaskId) -> String {
    let file = work(h, folder, task).join("said.json");
    let line = wait("the worker never started", async || {
        fs::read_to_string(&file).ok().filter(|l| l.ends_with('\n'))
    })
    .await;
    let say: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(say["type"], "say", "{line}");
    say["text"].as_str().unwrap().to_owned()
}

/// What the core holds as the run's `PROGRESS.md`.
async fn held(h: &Harness, run: RunId) -> Option<String> {
    let q = "SELECT data->>'text' FROM goals.run_activity
        WHERE run_id = $1 AND kind = 'text' AND data->>'message' = 'PROGRESS.md'";
    h.shared(async |tx| Ok(tx.query_opt(q, &[&run.0]).await?.map(|r| r.get(0))))
        .await
}

impl Run {
    async fn start(name: &str) -> Self {
        let h = Harness::with_args(name, &["--lease", "90"]).await;
        h.install("lina-agent-runtime", WORKER);
        let opts = TaskOpts {
            tool: Some("lina-engine"),
            ..Default::default()
        };
        let (_, task, run) = h.queue_one("orchard", opts).await;
        let (_, token) = h.join("first").await;
        let node = h.runner("first", &token, 1, &[]);
        said(&h, "first", task).await;
        Self {
            h,
            task,
            run,
            node,
            steps: 0,
        }
    }

    /// The worker's next step leaves `text` as its progress file.
    fn step(&mut self, text: &str) {
        self.steps += 1;
        let work = work(&self.h, "first", self.task);
        let part = work.join("step.part");
        fs::write(&part, text).unwrap();
        fs::rename(part, work.join(format!("step-{}.md", self.steps))).unwrap();
    }

    async fn sent(&self, holds: impl Fn(&str) -> bool) -> String {
        wait("the core never got the progress file", async || {
            held(&self.h, self.run).await.filter(|t| holds(t))
        })
        .await
    }

    /// The first run's node is killed and the core takes the run back as lost. A run of the task on a node that never
    /// held it starts: its first message.
    async fn resumed(mut self) -> (Harness, String) {
        self.node.kill();
        let lapse =
            "UPDATE goals.runs SET lease_until = now() - interval '2 hours' WHERE run_id = $1";
        self.h
            .shared(async |tx| Ok(tx.execute(lapse, &[&self.run.0]).await?))
            .await;
        let run = self.run;
        assert!(
            self.h
                .shared(async |tx| goals::run_lost(tx, run).await)
                .await
        );
        let new = NewRun {
            brief: "ship it",
            started_by: StartedBy::Plan,
            tool: Some("lina-engine"),
        };
        let task = self.task;
        self.h
            .shared(async |tx| goals::run_queue(tx, task, new).await)
            .await;
        let (_, token) = self.h.join("second").await;
        let _second = self.h.runner("second", &token, 1, &[]);
        let first = said(&self.h, "second", task).await;
        assert!(!work(&self.h, "second", task).join("PROGRESS.md").exists());
        (self.h, first)
    }
}

fn masked(text: &str) -> String {
    text.replace(KEY, SECRET).trim_end().to_owned()
}

#[tokio::test]
async fn a_last_step_past_32000_characters_reaches_the_next_run_on_another_node_masked() {
    let mut one = Run::start("progress_long").await;
    let head = notes(33_000);
    let first = format!("{head}Done: step 1, the orchard map (first-step-proof).\nNow: step 2.\n");
    let last = format!(
        "{head}Done: step 1, the orchard map (first-step-proof).\n\
         Done: step 2, the price list (last-step-proof) with api_key={KEY} on it.\nNow: step 3.\n"
    );
    assert!(last.find("last-step-proof").unwrap() > 32_000);
    one.step(&first);
    one.sent(|t| t.contains("first-step-proof")).await;
    one.step(&last);
    let stored = one.sent(|t| t.contains("last-step-proof")).await;
    assert!(!stored.contains(KEY));

    let (_h, brief) = one.resumed().await;
    assert!(brief.starts_with("This task ran before."), "{brief}");
    assert!(brief.contains(&masked(&last)), "{brief}");
    assert!(brief.contains(&format!("api_key={SECRET}")));
    assert!(!brief.contains(KEY));
}

#[tokio::test]
async fn a_change_only_past_the_first_64_kib_reaches_the_next_run_on_another_node() {
    let mut one = Run::start("progress_suffix").await;
    let before = format!("{}Now: step 1 (suffix-before).\n", notes(70_000));
    let after = format!(
        "{}Done: step 1 (suffix-after) with api_key={KEY} on it.\nNow: step 2.\n",
        &before[..before.len() - "Now: step 1 (suffix-before).\n".len()]
    );
    assert!(before.len() > 65_536);
    assert_eq!(before.as_bytes()[..65_536], after.as_bytes()[..65_536]);
    one.step(&before);
    one.sent(|t| t.contains("suffix-before")).await;
    one.step(&after);
    one.sent(|t| t.contains("suffix-after")).await;

    let (_h, brief) = one.resumed().await;
    assert!(brief.contains(&masked(&after)), "{brief}");
    assert!(!brief.contains("suffix-before"));
    assert!(!brief.contains(KEY));
}

#[tokio::test]
async fn a_file_over_the_limit_is_an_error_to_the_worker_and_no_copy_of_it_or_an_older_one_reaches_the_next_run()
 {
    let mut one = Run::start("progress_over").await;
    one.step("Done: step 1 (stale-proof).\n");
    one.sent(|t| t.contains("stale-proof")).await;
    let over = format!(
        "Head (head-proof).\n{}Done: step 2 (over-proof).\n",
        notes(progress::LIMIT)
    );
    assert!(over.len() > progress::LIMIT);
    one.step(&over);
    one.sent(|t| t == progress::OVER).await;
    let told = work(&one.h, "first", one.task).join("told.jsonl");
    wait(
        "the worker was not told its file is over the limit",
        async || {
            let frames = fs::read_to_string(&told).unwrap_or_default();
            frames
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .any(|f| f["type"] == "say" && f["text"] == progress::TOO_LONG)
                .then_some(())
        },
    )
    .await;

    let (_h, brief) = one.resumed().await;
    assert!(
        brief.contains(
            "The last run's PROGRESS.md grew over 128 KiB, so the core holds no copy of it."
        ),
        "{brief}"
    );
    for stale in [
        "stale-proof",
        "head-proof",
        "over-proof",
        "orchard has ripe",
    ] {
        assert!(!brief.contains(stale), "{stale} in {brief}");
    }
}
