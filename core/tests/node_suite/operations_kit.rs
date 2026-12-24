//! The operations kit end to end on a live worker run (#1236): the core reruns the kit's health check on the files
//! the run uploaded, so that check, not the worker's own report, decides the run. The runs of [`changed`] change
//! nothing and write the health files a change would leave; those of [`live`] change a real service.

use lina_core::goals::{RunId, TaskKind};
use serde_json::json;

use super::code_kit::install_library;
use super::{asks, at_once, call, queue_engine, start, texts, usage, wait};
use crate::magpie::Reply;
use crate::{Harness, TaskOpts};

const BRIEF: &str = "Move the web service to the new release and keep the label kit-proof-4.";

/// The state, cause and verifier `run` ended with.
async fn ended(h: &Harness, run: RunId) -> (String, String, Option<String>) {
    wait("the run did not end", async || {
        let row: (String, String, Option<String>) = h
            .shared(async |tx| {
                let r = tx
                    .query_one(
                        "SELECT state, cause, verified_by FROM goals.runs WHERE run_id = $1",
                        &[&run.0],
                    )
                    .await?;
                Ok((r.get(0), r.get(1), r.get(2)))
            })
            .await;
        (!matches!(row.0.as_str(), "queued" | "running" | "checking")).then_some(row)
    })
    .await
}

/// One operations run whose health files say `web` answered `web_healthy` after the change, which it did not roll
/// back. Returns the state, cause and verifier the run ended with.
async fn changed(name: &str, web_healthy: bool) -> (String, String, Option<String>) {
    let before = json!({"taken_at": "2026-12-15T10:00:00+09:00", "checks": [
        {"service": "web", "check": "http", "healthy": true, "detail": "HTTP 200"}
    ]});
    let after = json!({"taken_at": "2026-12-15T10:05:00+09:00", "rolled_back": false, "checks": [
        {"service": "web", "check": "http", "healthy": web_healthy,
            "detail": if web_healthy { "HTTP 200" } else { "HTTP 503" }}
    ]});
    let command = format!(
        "printf '%s\\n' 'Moved web to the new release.' > change.md; \
         printf '%s\\n' '{before}' > health-before.json; \
         printf '%s\\n' '{after}' > health-after.json; \
         printf '%s\\n' 'result: done' 'title: Web release' 'stands: The change is recorded.' \
         'next: Read it.' 'artifacts: change.md, health-before.json, health-after.json' > RESULT.md"
    );
    let steps = vec![
        at_once(Reply::Asked(
            vec![call("c1", "bash", json!({"command": command}))],
            usage(100, 20),
        )),
        at_once(Reply::Stream(
            vec!["Change recorded.".into()],
            Some(usage(140, 5)),
        )),
    ];
    let (h, _gate) = start(name, steps).await;
    install_library(&h);
    let (_, run) = queue_engine(
        &h,
        TaskOpts {
            kind: TaskKind::Other { doer: None },
            brief: BRIEF,
            skills: &["operations-change"],
            done_when: r#"{"nonempty_files":["change.md","health-before.json","health-after.json"]}"#,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);

    let ended = ended(&h, run).await;

    let first = asks(&h)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("the run ended before it asked: {ended:?}"));
    let system = texts(&first.body, &["system", "developer"]).join("\n");
    for part in [
        "Change a running service and prove it came back",
        "The owner's recover_within_seconds: 300",
    ] {
        assert!(
            system.contains(part),
            "the worker did not get the operations kit: {system}"
        );
    }
    ended
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_operations_run_whose_service_is_unhealthy_after_the_change_is_rejected_by_the_core()
{
    let (state, cause, verified_by) = changed("live_operations_unhealthy", false).await;
    assert_eq!(
        (state.as_str(), verified_by.as_deref()),
        ("rejected", Some("core")),
        "{cause}"
    );
    assert!(
        cause.contains("operations-health/scripts/check.mjs failed"),
        "{cause}"
    );
    assert!(
        cause.contains("web/http: not healthy after the change: HTTP 503"),
        "{cause}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_operations_run_healthy_after_its_change_is_proven_and_names_what_the_core_checked()
{
    let (state, cause, verified_by) = changed("live_operations_healthy", true).await;
    assert_eq!(
        (state.as_str(), verified_by.as_deref()),
        ("proven", Some("core")),
        "{cause}"
    );
    for part in [
        "operations-health/scripts/check.mjs passed",
        "1 health check of 1 service healthy after the change",
        "change.md",
        "health-after.json",
        "health-before.json",
    ] {
        assert!(cause.contains(part), "{part} is missing from: {cause}");
    }
}

/// Runs that change a disposable HTTP service: a process of its own on this machine, which a supervisor starts again
/// when it ends. It answers on a Unix socket, since a run's shell connects to no TCP address but its outbound gate.
#[cfg(target_os = "linux")]
mod live {
    use std::fs;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex};
    use std::thread;

    use lina_core::settings::{self, SettingsEdit, SettingsWrite};
    use serde_json::Value;

    use super::*;
    use crate::lina_node::Scratch;
    use crate::live_worker::{Step, held};
    use crate::upkeep::allowed_write;

    /// Serves the release its folder names, and answers 503 for the release `broken`. Each start adds that release to
    /// `starts`, and `web.pid`, renamed into place so it is never read half written, names the process once it listens.
    /// It ends with its standard input, so it does not outlive a test process that was killed.
    const SERVICE: &str = r#"
import { appendFileSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
process.stdin.on('end', () => process.exit()).resume();
const release = readFileSync('release', 'utf8').trim();
rmSync('web.sock', { force: true });
createServer((_, answer) => {
  answer.writeHead(release === 'broken' ? 503 : 200, { connection: 'close' });
  answer.end(release);
}).listen('web.sock', () => {
  appendFileSync('starts', release + '\n');
  writeFileSync('web.pid.new', String(process.pid));
  renameSync('web.pid.new', 'web.pid');
});
"#;

    /// Reads the service's health into the file it is given, and restarts the service, waits for the new process and
    /// records the restart. A restart that brings no new process ends the step.
    const HELPERS: &str = r#"
health() {
  code=$(cd "$SITE" && curl -s --noproxy '*' -o /dev/null -w '%{http_code}' --unix-socket web.sock http://web/health)
  if [ "$code" = 200 ]; then healthy=true; else healthy=false; fi
  printf '{"taken_at":"%s",%s"checks":[{"service":"web","check":"http","healthy":%s,"detail":"HTTP %s"}]}\n' \
    "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$2" "$healthy" "$code" > "$1"
}
restart() {
  old=$(cat "$SITE/web.pid"); kill "$old"
  n=0; while [ "$(cat "$SITE/web.pid")" = "$old" ] && [ $n -lt 300 ]; do sleep 0.1; n=$((n+1)); done
  [ "$(cat "$SITE/web.pid")" != "$old" ] || { echo 'web did not come back'; exit 1; }
  printf 'Restarted web: this run, for its task: %s; at %s; waited 0 s, no work was running\n' \
    "$1" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" >> change.md
}
"#;

    struct Service {
        folder: Scratch,
        /// The process that runs now, or `None` once the test is over.
        child: Arc<Mutex<Option<Child>>>,
        supervisor: Option<thread::JoinHandle<()>>,
    }

    impl Service {
        async fn start(name: &str) -> Self {
            let folder = Scratch::new(&format!("{name}-site"));
            let site = fs::canonicalize(&folder.0).unwrap();
            fs::write(site.join("service.mjs"), SERVICE).unwrap();
            fs::write(site.join("release"), "v1\n").unwrap();
            let run = move || {
                Command::new("node")
                    .arg("service.mjs")
                    .current_dir(&site)
                    .stdin(Stdio::piped())
                    .spawn()
                    .unwrap()
            };
            let child = Arc::new(Mutex::new(Some(run())));
            let supervised = Arc::clone(&child);
            let supervisor = thread::spawn(move || {
                loop {
                    {
                        let mut child = supervised.lock().unwrap();
                        let Some(running) = child.as_mut() else {
                            return;
                        };
                        if running.try_wait().unwrap().is_some() {
                            *child = Some(run());
                        }
                    }
                    thread::sleep(std::time::Duration::from_millis(20));
                }
            });
            let service = Self {
                folder,
                child,
                supervisor: Some(supervisor),
            };
            wait("the service did not start", async || {
                service.site().join("web.pid").exists().then_some(())
            })
            .await;
            service
        }

        fn site(&self) -> PathBuf {
            fs::canonicalize(&self.folder.0).unwrap()
        }

        /// The release of each start so far, in order.
        fn starts(&self) -> Vec<String> {
            let starts = fs::read_to_string(self.site().join("starts")).unwrap();
            starts.lines().map(str::to_owned).collect()
        }

        /// One shell step of a run that works on this service.
        fn step(&self, id: &str, script: &str) -> Reply {
            let command = format!("SITE='{}'\n{HELPERS}\n{script}", self.site().display());
            Reply::Asked(
                vec![call(id, "bash", json!({"command": command}))],
                usage(100, 20),
            )
        }
    }

    impl Drop for Service {
        fn drop(&mut self) {
            if let Some(mut child) = self.child.lock().unwrap().take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = self.supervisor.take().map(thread::JoinHandle::join);
        }
    }

    const BEFORE: &str = "health health-before.json ''; cp \"$SITE/release\" release.bak";
    const DONE: &str = "printf 'result: done\\ntitle: Web release\\nstands: The change is recorded.\\n\
        next: Read it.\\nartifacts: change.md, health-before.json, health-after.json\\n' > RESULT.md";

    fn last() -> Step {
        at_once(Reply::Stream(vec!["Recorded.".into()], Some(usage(140, 5))))
    }

    fn task() -> TaskOpts<'static> {
        TaskOpts {
            kind: TaskKind::Other { doer: None },
            brief: BRIEF,
            skills: &["operations-change"],
            done_when: r#"{"nonempty_files":["change.md","health-before.json","health-after.json"]}"#,
            ..Default::default()
        }
    }

    async fn upload(h: &Harness, run: RunId, name: &str) -> String {
        let (name, id) = (name.to_owned(), run.0);
        let artifact = h
            .shared(async |tx| lina_core::goals::artifact(tx, RunId(id), &name).await)
            .await
            .unwrap_or_else(|| panic!("{name} was not uploaded"));
        let bytes =
            lina_core::artifacts::read_settled(&h.store, &h.core.home, None, run, &name, &artifact)
                .await
                .unwrap()
                .unwrap();
        String::from_utf8(bytes).unwrap()
    }

    async fn save(h: &Harness, service: &str, seconds: u32) {
        let patch = json!({"kits": {"operations": {
            "machines": ["home-server"],
            "services": [{"name": service, "machine": "home-server", "check": "http"}],
            "thresholds": {"recover_within_seconds": seconds}
        }}});
        let by = json!({"kind": "app", "principal": "owner@example.com", "device": "desk"});
        let written = h
            .shared(async |tx| {
                let now = settings::settings_revision(tx, None).await?.unwrap();
                let etag = now.etag_with(&lina_core::goals::person(tx).await?, false);
                settings::settings_write(tx, &etag, SettingsEdit::Patch(&patch), &by, false).await
            })
            .await;
        assert!(matches!(written, SettingsWrite::Written { .. }));
    }

    /// The owner edits the kit's settings after the run read the service and before it changes it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_live_change_keeps_the_settings_it_started_with_and_the_next_run_gets_the_edit() {
        let web = Service::start("live_operations_settings").await;
        let (change, edited) = held(web.step(
            "c2",
            &format!(
                "printf 'v2\\n' > \"$SITE/release\"; restart 'move to v2'; \
                 health health-after.json '\"rolled_back\":false,'; {DONE}"
            ),
        ));
        let steps = vec![at_once(web.step("c1", BEFORE)), change, last(), last()];
        let (h, _gate) = start("live_operations_settings", steps).await;
        install_library(&h);
        save(&h, "web", 90).await;
        let (machine, token) = h.join("box").await;
        let (id, first) = queue_engine(&h, task()).await;
        allowed_write(&h.store, machine, id, web.site().to_str().unwrap()).await;
        let _node = h.runner("machine", &token, 1, &[]);

        wait("the run did not ask for its change", async || {
            (asks(&h).len() == 2).then_some(())
        })
        .await;
        assert_eq!(
            web.starts(),
            ["v1"],
            "nothing changes before the health is read"
        );
        save(&h, "archive", 45).await;
        edited.send(()).unwrap();

        let (state, cause, verified_by) = ended(&h, first).await;
        assert_eq!(
            (state.as_str(), verified_by.as_deref()),
            ("proven", Some("core")),
            "{cause}"
        );
        assert!(
            cause.contains("operations-health/scripts/check.mjs passed (settings r1)"),
            "{cause}"
        );
        assert_eq!(web.starts(), ["v1", "v2"]);
        let (before, after) = (
            upload(&h, first, "health-before.json").await,
            upload(&h, first, "health-after.json").await,
        );
        for health in [&before, &after] {
            let health: Value = serde_json::from_str(health).unwrap();
            assert_eq!(
                health["checks"][0]["detail"], "HTTP 200",
                "{before} {after}"
            );
        }

        let (_, next) = queue_engine(&h, task()).await;
        ended(&h, next).await;

        let given: Vec<String> = asks(&h)
            .iter()
            .map(|ask| texts(&ask.body, &["system", "developer"]).join("\n"))
            .collect();
        assert_eq!(given.len(), 4);
        for (n, system) in given.iter().enumerate() {
            let (service, seconds) = if n < 3 { ("web", 90) } else { ("archive", 45) };
            assert!(
                system.contains(&format!("- {service} on home-server, checked by http\n"))
                    && system.contains(&format!("recover_within_seconds: {seconds}\n")),
                "request {n}: {system}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_live_change_that_breaks_the_service_is_rolled_back_and_its_retry_asks_again() {
        let web = Service::start("live_operations_rollback").await;
        let steps = vec![
            at_once(web.step("c1", BEFORE)),
            at_once(web.step(
                "c2",
                &format!(
                    "printf 'broken\\n' > \"$SITE/release\"; restart 'move to the new release'; \
                     health broken.json ''; cat release.bak > \"$SITE/release\"; restart 'roll back'; \
                     cat broken.json >> change.md; health health-after.json '\"rolled_back\":true,'; {DONE}"
                ),
            )),
            last(),
            at_once(web.step(
                "c3",
                "if printf 'v3\\n' > \"$SITE/release\"; then restart 'move to v3'; fi; \
                 printf 'result: blocked\\nstands: Nothing changed.\\nnext: Allow the write.\\n\
                 needs: a write to the service folder\\n' > RESULT.md",
            )),
            last(),
        ];
        let (h, _gate) = start("live_operations_rollback", steps).await;
        install_library(&h);
        let (machine, token) = h.join("box").await;
        let (id, run) = queue_engine(&h, task()).await;
        allowed_write(&h.store, machine, id, web.site().to_str().unwrap()).await;
        let _node = h.runner("machine", &token, 1, &[]);

        let (state, cause, verified_by) = ended(&h, run).await;
        assert_eq!(
            (state.as_str(), verified_by.as_deref()),
            ("rejected", Some("core")),
            "{cause}"
        );
        assert!(
            cause.contains("the change was rolled back, so it is not proven"),
            "{cause}"
        );
        assert!(!cause.contains("not healthy after the change"), "{cause}");
        assert_eq!(web.starts(), ["v1", "broken", "v1"]);
        let change = upload(&h, run, "change.md").await;
        for part in [
            "Restarted web: this run, for its task: move to the new release; at 20",
            "HTTP 503",
            "Restarted web: this run, for its task: roll back; at 20",
        ] {
            assert!(change.contains(part), "{part} is missing from: {change}");
        }

        let next = h
            .queue_run(id, "Move web to v3.", Some("lina-engine"))
            .await;
        let (state, cause, _) = ended(&h, next).await;
        assert_eq!(state, "unverified", "{cause}");
        assert!(
            cause.contains("the run says it is blocked, needs a write to the service folder"),
            "{cause}"
        );
        assert_eq!(
            web.starts(),
            ["v1", "broken", "v1"],
            "the first run's write is not the next run's"
        );
        let given = asks(&h);
        assert_eq!(given.len(), 5);
        let site = web.site();
        for (n, ask) in given.iter().enumerate() {
            let allowed = if n < 3 {
                site.to_str().unwrap()
            } else {
                "none"
            };
            let system = texts(&ask.body, &["system", "developer"]).join("\n");
            assert!(
                system.contains(&format!(
                    "The path the person allowed this run to write: {allowed}\n"
                )),
                "request {n}: {system}"
            );
        }
        assert_eq!(
            fs::read_to_string(web.site().join("release")).unwrap(),
            "v1\n"
        );
    }
}
