//! The tools the core runs itself: one table from a tool's name to what the round needs of it.

mod file_policy;
mod read_file;

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

use futures_util::future::{self, BoxFuture};
use serde_json::{Value, json};

/// The body of a tool: the parsed argument object to the result object. It never fails: a refusal is an object with
/// an "error" string.
pub type Body = Box<dyn Fn(Value) -> BoxFuture<'static, Value> + Send + Sync>;

/// How a call may share a round with the other calls of its reply.
pub enum Sharing {
    /// It runs by itself, after every call before it and before every call after it.
    #[expect(dead_code, reason = "every tool so far may share")]
    Alone,
    /// It may run beside other calls, unless one of them writes a path it touches or it writes one they touch.
    Together { paths: Vec<PathBuf>, writes: bool },
}

/// One tool of the table.
pub struct Entry {
    pub description: String,
    /// The JSON schema of the argument object.
    pub parameters: Value,
    /// The one short line for the talk frame.
    pub preview: Box<dyn Fn(&Value) -> String + Send + Sync>,
    pub sharing: Box<dyn Fn(&Value) -> Sharing + Send + Sync>,
    pub body: Body,
}

/// Where a call of a reply is.
pub enum Progress {
    Started,
    /// `failed` when its result has a top-level "error".
    Ended {
        failed: bool,
    },
}

/// The tools of one turn.
pub struct Tools {
    /// Ordered by name, so the definitions are the same on every request of a conversation.
    entries: BTreeMap<String, Entry>,
}

impl Tools {
    pub fn new(workdir: Option<PathBuf>, home: PathBuf) -> Self {
        let mut tools = Self {
            entries: BTreeMap::new(),
        };
        tools.register("read_file", read_file::entry(workdir, home));
        tools
    }

    pub fn register(&mut self, name: impl Into<String>, entry: Entry) {
        self.entries.insert(name.into(), entry);
    }

    /// The function definitions offered on every request, `{name, description, parameters}` in name order.
    pub fn definitions(&self) -> Vec<Value> {
        self.entries
            .iter()
            .map(|(name, entry)| {
                json!({"name": name, "description": entry.description, "parameters": entry.parameters})
            })
            .collect()
    }

    /// One short line for the talk frame; empty for a tool the table does not hold.
    pub fn preview(&self, name: &str, arguments: &Value) -> String {
        self.entries
            .get(name)
            .map(|entry| (entry.preview)(arguments))
            .unwrap_or_default()
    }

    /// Runs the calls of one reply and returns their results in reply order. Calls that may share run together;
    /// `progress` hears when the call at an index starts and ends.
    pub async fn run(
        &self,
        calls: &[(&str, &Value)],
        progress: impl Fn(usize, Progress),
    ) -> Vec<Value> {
        let checked: Vec<Result<&Entry, Value>> = calls
            .iter()
            .map(|(name, arguments)| self.check(name, arguments))
            .collect();
        let sharing: Vec<Sharing> = checked
            .iter()
            .zip(calls)
            .map(|(checked, (_, arguments))| match checked {
                Ok(entry) => (entry.sharing)(arguments),
                Err(_) => Sharing::Together {
                    paths: Vec::new(),
                    writes: false,
                },
            })
            .collect();
        let progress = &progress;
        let mut results = Vec::with_capacity(calls.len());
        for run in plan(&sharing) {
            let started = run.clone().map(|index| {
                let call: BoxFuture<'static, Value> = match &checked[index] {
                    Ok(entry) => (entry.body)(calls[index].1.clone()),
                    Err(refusal) => Box::pin(future::ready(refusal.clone())),
                };
                async move {
                    progress(index, Progress::Started);
                    let result = call.await;
                    let failed = result.get("error").is_some();
                    progress(index, Progress::Ended { failed });
                    result
                }
            });
            results.extend(future::join_all(started).await);
        }
        results
    }

    /// The call's entry, or the refusal the model reads instead of a result.
    fn check(&self, name: &str, arguments: &Value) -> Result<&Entry, Value> {
        let Some(entry) = self.entries.get(name) else {
            let names: Vec<&str> = self.entries.keys().map(String::as_str).collect();
            return Err(json!({"error": format!(
                "Tool '{name}' does not exist. Available tools: {}",
                names.join(", ")
            )}));
        };
        if !arguments.is_object() {
            return Err(json!({"error": format!("{name} arguments must be a JSON object")}));
        }
        Ok(entry)
    }
}

/// The runs of a reply, in order: the calls of a run start together, and a run starts when the one before it ended.
fn plan(sharing: &[Sharing]) -> Vec<Range<usize>> {
    let mut runs = Vec::new();
    let mut start = 0;
    let mut held: Vec<(&Path, bool)> = Vec::new();
    for (index, call) in sharing.iter().enumerate() {
        match call {
            Sharing::Alone => {
                if start < index {
                    runs.push(start..index);
                }
                runs.push(index..index + 1);
                start = index + 1;
                held.clear();
            }
            Sharing::Together { paths, writes } => {
                let conflict = paths.iter().any(|path| {
                    held.iter()
                        .any(|(other, wrote)| (*writes || *wrote) && overlap(path, other))
                });
                if conflict {
                    runs.push(start..index);
                    start = index;
                    held.clear();
                }
                held.extend(paths.iter().map(|path| (path.as_path(), *writes)));
            }
        }
    }
    if start < sharing.len() {
        runs.push(start..sharing.len());
    }
    runs
}

/// Two paths overlap when one holds the other, component by component.
fn overlap(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use tokio::sync::Barrier;

    use super::*;

    fn home() -> PathBuf {
        std::env::temp_dir().join(format!("lina-core-tools-{}", uuid::Uuid::new_v4().simple()))
    }

    /// A tool that touches the path its arguments name.
    fn entry(writes: bool, body: Body) -> Entry {
        Entry {
            description: String::new(),
            parameters: json!({"type": "object"}),
            preview: Box::new(|_| String::new()),
            sharing: Box::new(move |args| Sharing::Together {
                paths: vec![PathBuf::from(args["path"].as_str().unwrap())],
                writes,
            }),
            body,
        }
    }

    #[tokio::test]
    async fn calls_on_different_paths_run_together_and_answer_in_order() {
        let barrier = Arc::new(Barrier::new(2));
        let mut tools = Tools::new(None, home());
        let body: Body = Box::new(move |args| {
            let barrier = barrier.clone();
            Box::pin(async move {
                barrier.wait().await;
                args
            })
        });
        tools.register("wait", entry(false, body));
        let (a, b) = (json!({"path": "/srv/a"}), json!({"path": "/srv/b"}));

        let calls = [("wait", &a), ("wait", &b)];
        let results = tokio::time::timeout(Duration::from_secs(5), tools.run(&calls, |_, _| {}))
            .await
            .expect("each call waits for the other, so both were in flight");

        assert_eq!(results, [a, b]);
    }

    #[tokio::test]
    async fn a_call_that_writes_a_path_another_touches_runs_after_it() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut tools = Tools::new(None, home());
        for (name, writes) in [("write", true), ("read", false)] {
            let log = log.clone();
            let body: Body = Box::new(move |args| {
                let log = log.clone();
                Box::pin(async move {
                    log.lock().unwrap().push(format!("start {name}"));
                    tokio::task::yield_now().await;
                    log.lock().unwrap().push(format!("end {name}"));
                    args
                })
            });
            tools.register(name, entry(writes, body));
        }
        let (dir, file) = (json!({"path": "/srv/a"}), json!({"path": "/srv/a/b.txt"}));

        tools
            .run(&[("write", &dir), ("read", &file)], |_, _| {})
            .await;

        assert_eq!(
            *log.lock().unwrap(),
            ["start write", "end write", "start read", "end read"]
        );
    }
}
