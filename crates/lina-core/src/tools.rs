//! The tools the core runs itself: one table from a tool's name to what the round needs of it.

mod budget;
mod checklist;
mod checkpoint;
mod clarify;
mod fuzzy;
mod goal_open;
mod goal_set;
mod goal_tell;
pub mod guard;
mod notice;
mod open;
mod patch;
mod plan;
#[cfg(feature = "test-tools")]
mod probe;
mod read_file;
mod remember;
mod report;
mod routine_set;
mod run_note;
mod search;
mod search_files;
pub(crate) mod secrets;
mod skill_view;
mod skills_list;
pub(crate) mod terminal;
mod todo_close;
mod todo_open;
mod v4a;
mod verify;
mod work_list;
mod write_file;

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::future::{self, BoxFuture};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

pub use terminal::{end_recorded, end_terminals};

use crate::ask::Question;
use crate::frames::{Frame, Step};
use crate::store::AgentId;
use crate::talk::{Kind, Turn};
use crate::turn::{AppTools, Services};
use checkpoint::Checkpoint;

/// The body of a tool: the parsed argument object, the person's answer when the call asked a Clarify question,
/// where it leaves what it has so far, and the call's id, to the result object. It never fails: a refusal is an
/// object with an "error" string. A result's `images` member, a list of data URLs, is not part of its text: the
/// round stores each as an image part.
pub type Body =
    Box<dyn Fn(Value, Option<String>, Sofar, String) -> BoxFuture<'static, Value> + Send + Sync>;

/// What a call has when the round ends it at the limit: a body with something to keep leaves here how to read it, and
/// the timed-out result carries that object's members.
pub type Sofar = Arc<Mutex<Option<Box<dyn FnOnce() -> Value + Send>>>>;

/// The result of a call that was not started because the person steered the turn.
const NOT_RUN: &str = "Not run: the person sent a message while this reply's calls were running, so this call was not \
                       started. Read their message first, then call the tool again if it is still needed.";

/// The sentence read_file and search_files end their descriptions with when the core has a forge. The folder is fixed
/// for a core, so the definitions stay the same on every request of a conversation.
fn desk_inbox(services: &Services) -> String {
    services.forge.as_ref().map_or_else(String::new, |forge| {
        format!(
            " The Desk's inbox, where the person leaves files for the agents, is the folder {}.",
            forge.inbox.display()
        )
    })
}

/// The question a call puts to the person before it runs, from its parsed argument object.
pub type Ask = Box<dyn Fn(&Value) -> Option<Question> + Send + Sync>;

/// What a call touches. It runs beside the other calls of its reply, unless one of them writes a path it touches or
/// it writes one they touch.
pub struct Sharing {
    pub paths: Vec<PathBuf>,
    pub writes: bool,
}

/// One tool of the table.
pub struct Entry {
    pub description: String,
    /// The JSON schema of the argument object.
    pub parameters: Value,
    /// What the tool is. The talk frame copies it, and a call's arguments never choose it.
    pub step: Step,
    /// The one short line for the talk frame.
    pub preview: Box<dyn Fn(&Value) -> String + Send + Sync>,
    pub sharing: Box<dyn Fn(&Value) -> Sharing + Send + Sync>,
    /// The longest result in characters the model reads whole, or None for a tool that pages itself.
    pub budget: Option<usize>,
    /// The question a call puts to the person before it runs; None for a call that asks nothing.
    pub ask: Ask,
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

/// What a turn's tools are made from. The fields are in name order; a tool that needs more of the turn adds a field.
pub struct Needs<'a> {
    pub agent: &'a AgentId,
    /// The conversation the turn is in, whose MCP tools stay as it was first offered them.
    pub conversation: Uuid,
    /// The turn's frames, where an MCP call asks the person a server's questions.
    pub frames: &'a UnboundedSender<Frame>,
    /// The kind of the turn's conversation, which decides the table.
    pub kind: Kind,
    /// The agent's stored role, which decides the skills it is offered.
    pub role: &'a str,
    pub services: &'a Services,
    pub turn: &'a Turn,
    pub workdir: Option<PathBuf>,
}

/// The tools of one turn.
pub struct Tools {
    /// The LINA home, where a result too large to read whole is saved.
    home: PathBuf,
    /// The longest a call may run. A question to the person is asked before the call runs, so its wait is not in it;
    /// the wait for a form an MCP server sends during its call is.
    limit: Duration,
    /// Ordered by name, so the definitions are the same on every request of a conversation.
    entries: BTreeMap<String, Entry>,
}

impl Tools {
    /// The empty table.
    pub fn new(home: PathBuf, limit: Duration) -> Self {
        Self {
            entries: BTreeMap::new(),
            home,
            limit,
        }
    }

    /// The table a turn offers, by the kind of its conversation. Each tool registers from its own file; a new tool adds
    /// its file and one line here, in name order. A goal session never does the work itself, so it gets no file,
    /// terminal, routine or server tool, and no `skill_view`. It does get `search` and `open`, over the same rows a
    /// conversation turn of its agent may read, `skills_list`, the library skills a worker of its role is given, by
    /// folder name, `secrets`, whose writes become the goal's decisions, and `notice`, a line to the person that is no
    /// to-do; an app conversation has none, since its reply is the agent's word to the person.
    pub async fn offered(needs: &Needs<'_>) -> Self {
        let mut tools = Self::new(needs.services.home.clone(), needs.services.tool_limit);
        match needs.kind {
            Kind::App => match needs.services.app_tools {
                // A voice check scores a persona on this machine. It offers the question card, the tools that open a
                // goal or a to-do and its card, and the tools that search the store and open a hit. No terminal,
                // file write, or MCP server. It offers secrets only when the check was given a vault and its token,
                // since `--secrets <vault>` is the switch that names one for it to write to.
                AppTools::Cards => tools.cards(needs),
                AppTools::All => {
                    // patch and write_file share one checkpoint: it is taken before the first write of the turn, by either.
                    let checkpoint = Arc::new(Checkpoint::new(
                        needs.workdir.clone(),
                        needs.services.home.clone(),
                    ));
                    checklist::register(&mut tools);
                    clarify::register(&mut tools);
                    goal_open::register(&mut tools, needs);
                    goal_tell::register(&mut tools, needs);
                    open::register(&mut tools, needs);
                    patch::register(&mut tools, needs, &checkpoint);
                    #[cfg(feature = "test-tools")]
                    probe::register(&mut tools);
                    read_file::register(&mut tools, needs);
                    remember::register(&mut tools, needs);
                    report::register(&mut tools, needs);
                    routine_set::register(&mut tools, needs);
                    search::register(&mut tools, needs);
                    search_files::register(&mut tools, needs);
                    secrets::register(&mut tools, needs);
                    skill_view::register(&mut tools, needs);
                    skills_list::register(&mut tools, needs);
                    terminal::register(&mut tools, needs);
                    todo_close::register(&mut tools, needs);
                    todo_open::register(&mut tools, needs);
                    work_list::register(&mut tools, needs);
                    write_file::register(&mut tools, needs, checkpoint);
                    // The servers' tools go in after the core's own.
                    needs.services.servers.register(&mut tools, needs).await;
                }
            },
            Kind::Goal => {
                tools.goal(needs);
                skills_list::register(&mut tools, needs);
            }
        }
        tools
    }

    /// The voice check's table, on either loop (see [`Tools::offered`]).
    fn cards(&mut self, needs: &Needs<'_>) {
        clarify::register(self);
        goal_open::register(self, needs);
        open::register(self, needs);
        remember::register(self, needs);
        search::register(self, needs);
        if needs.services.secrets.is_some() {
            secrets::register(self, needs);
        }
        todo_open::register(self, needs);
    }

    /// A goal turn's table on either loop; the core's own adds `skills_list`.
    fn goal(&mut self, needs: &Needs<'_>) {
        goal_set::register(self, needs);
        notice::register(self, needs);
        open::register(self, needs);
        plan::register(self, needs);
        report::register(self, needs);
        run_note::register(self, needs);
        search::register(self, needs);
        secrets::register(self, needs);
        todo_close::register(self, needs);
        todo_open::register(self, needs);
        verify::register(self, needs);
        work_list::register(self, needs);
    }

    /// The host tools of a turn on the engine, by the same kind and [`AppTools`] as [`Tools::offered`]. An app
    /// conversation gets the record tools and the skill tools: the engine runs its own file, terminal and search tools,
    /// and asks before each call (crate::policy::rule). skill_view asks for a skill's variable as a card, and the
    /// person's answer reaches the engine's commands (crate::shells). No checklist or MCP tool is offered there yet. A
    /// goal's turn gets no skill tool: its note lists the library skills (crate::skills::library_note).
    pub fn host(needs: &Needs<'_>) -> Self {
        let mut tools = Self::new(needs.services.home.clone(), needs.services.tool_limit);
        match (needs.kind, needs.services.app_tools) {
            (Kind::Goal, _) => tools.goal(needs),
            (Kind::App, AppTools::Cards) => tools.cards(needs),
            (Kind::App, AppTools::All) => {
                clarify::register(&mut tools);
                goal_open::register(&mut tools, needs);
                goal_tell::register(&mut tools, needs);
                open::register(&mut tools, needs);
                remember::register(&mut tools, needs);
                report::register(&mut tools, needs);
                routine_set::register(&mut tools, needs);
                search::register(&mut tools, needs);
                secrets::register(&mut tools, needs);
                skill_view::register(&mut tools, needs);
                skills_list::register(&mut tools, needs);
                todo_close::register(&mut tools, needs);
                todo_open::register(&mut tools, needs);
                work_list::register(&mut tools, needs);
            }
        }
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

    /// The table as the engine's `open` frame offers it, in name order.
    pub fn engine_tools(&self) -> Vec<crate::wire::frame::Tool> {
        self.entries
            .iter()
            .map(|(name, entry)| crate::wire::frame::Tool {
                name: name.clone(),
                description: entry.description.clone(),
                parameters: entry.parameters.clone(),
            })
            .collect()
    }

    /// The step of a tool the table holds. A name it does not hold is [`Step::Other`].
    pub fn step(&self, name: &str) -> Step {
        self.entries
            .get(name)
            .map(|entry| entry.step)
            .unwrap_or(Step::Other)
    }

    /// One short line for the talk frame; empty for a tool the table does not hold.
    pub fn preview(&self, name: &str, arguments: &Value) -> String {
        self.entries
            .get(name)
            .map(|entry| (entry.preview)(arguments))
            .unwrap_or_default()
    }

    /// The question a call puts to the person before it runs; None for a call that asks nothing or that the table
    /// refuses.
    pub fn question(&self, name: &str, arguments: &Value) -> Option<Question> {
        (self.check(name, arguments).ok()?.ask)(arguments)
    }

    /// Runs the calls of one reply, each with the person's answer to its Clarify question, and returns their results
    /// in reply order. Calls that may share run together; `progress` hears when the call at an index starts and ends.
    /// A call still running at the limit is dropped there, which ends what it started, and answers that it timed out.
    /// Once `steered`, no further run starts: a steer kills nothing, and the calls it kept from starting say so.
    pub async fn run(
        &self,
        calls: &[(&str, &Value, Option<String>, &str)],
        steered: impl Fn() -> bool,
        progress: impl Fn(usize, Progress),
    ) -> Vec<Value> {
        let checked: Vec<Result<&Entry, Value>> = calls
            .iter()
            .map(|(name, arguments, _, _)| self.check(name, arguments))
            .collect();
        let sharing: Vec<Sharing> = checked
            .iter()
            .zip(calls)
            .map(|(checked, (_, arguments, _, _))| match checked {
                Ok(entry) => (entry.sharing)(arguments),
                Err(_) => Sharing {
                    paths: Vec::new(),
                    writes: false,
                },
            })
            .collect();
        let progress = &progress;
        let mut results = Vec::with_capacity(calls.len());
        for run in plan(&sharing) {
            if steered() {
                results.extend(run.map(|_| json!({"error": NOT_RUN})));
                continue;
            }
            let started = run.clone().map(|index| {
                let sofar = Sofar::default();
                let call: BoxFuture<'static, Value> = match &checked[index] {
                    Ok(entry) => (entry.body)(
                        calls[index].1.clone(),
                        calls[index].2.clone(),
                        sofar.clone(),
                        calls[index].3.to_owned(),
                    ),
                    Err(refusal) => Box::pin(future::ready(refusal.clone())),
                };
                async move {
                    progress(index, Progress::Started);
                    let ended = tokio::time::timeout(self.limit, call).await;
                    let result = ended.unwrap_or_else(|_| self.late(&sofar));
                    let failed = result.get("error").is_some();
                    progress(index, Progress::Ended { failed });
                    result
                }
            });
            results.extend(future::join_all(started).await);
        }
        results
    }

    /// The result of a call the limit ended: what the call had so far, and the error that says so.
    fn late(&self, sofar: &Sofar) -> Value {
        let kept = sofar.lock().unwrap_or_else(PoisonError::into_inner).take();
        let mut result = kept.map_or_else(|| json!({}), |kept| kept());
        result["error"] = json!(format!(
            "Timed out: the call ran past the limit of {} s and was ended. Long work is handed on, not run here: a \
             conversation session hands it to the goal session, and a goal session to a worker.",
            self.limit.as_secs()
        ));
        result
    }

    /// The paths a call touches; none for a call the table refuses.
    pub fn paths(&self, name: &str, arguments: &Value) -> Vec<PathBuf> {
        self.check(name, arguments)
            .map_or_else(|_| Vec::new(), |entry| (entry.sharing)(arguments).paths)
    }

    /// Whether a call may have had an effect once it started; a call the table refuses never runs.
    pub fn writes(&self, name: &str, arguments: &Value) -> bool {
        self.check(name, arguments)
            .is_ok_and(|entry| (entry.sharing)(arguments).writes)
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

    /// What the model reads of one round's results, given in reply order with their tool names: a result over its
    /// tool's budget is saved and shortened, then the largest are until the round fits its own.
    pub fn fit(&self, results: Vec<(&str, String)>) -> Vec<String> {
        let budgeted = results
            .into_iter()
            .map(|(name, text)| (self.entries.get(name).and_then(|entry| entry.budget), text))
            .collect();
        budget::fit(&self.home, budgeted)
    }
}

/// The runs of a reply, in order: the calls of a run start together, and a run starts when the one before it ended.
fn plan(sharing: &[Sharing]) -> Vec<Range<usize>> {
    let mut runs = Vec::new();
    let mut start = 0;
    let mut held: Vec<(&Path, bool)> = Vec::new();
    for (index, Sharing { paths, writes }) in sharing.iter().enumerate() {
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
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use tokio::sync::Barrier;

    use super::*;
    use crate::shells::Shells;
    use crate::store::AgentId;
    use crate::talk::Turn;

    const LIMIT: Duration = Duration::from_secs(60);

    fn home() -> PathBuf {
        std::env::temp_dir().join(format!("lina-core-tools-{}", uuid::Uuid::new_v4().simple()))
    }

    /// A tool that touches the path its arguments name.
    fn entry(writes: bool, budget: Option<usize>, body: Body) -> Entry {
        Entry {
            description: String::new(),
            parameters: json!({"type": "object"}),
            step: Step::Other,
            preview: Box::new(|_| String::new()),
            sharing: Box::new(move |args| Sharing {
                paths: vec![PathBuf::from(args["path"].as_str().unwrap())],
                writes,
            }),
            budget,
            ask: Box::new(|_| None),
            body,
        }
    }

    #[tokio::test]
    async fn calls_on_different_paths_run_together_and_answer_in_order() {
        let barrier = Arc::new(Barrier::new(2));
        let mut tools = Tools::new(home(), LIMIT);
        let body: Body = Box::new(move |args, _, _, _| {
            let barrier = barrier.clone();
            Box::pin(async move {
                barrier.wait().await;
                args
            })
        });
        tools.register("wait", entry(false, None, body));
        let (a, b) = (json!({"path": "/srv/a"}), json!({"path": "/srv/b"}));

        let calls = [("wait", &a, None, "a"), ("wait", &b, None, "b")];
        let results = tokio::time::timeout(
            Duration::from_secs(5),
            tools.run(&calls, || false, |_, _| {}),
        )
        .await
        .expect("each call waits for the other, so both were in flight");

        assert_eq!(results, [a, b]);
    }

    #[tokio::test]
    async fn a_call_that_writes_a_path_another_touches_runs_after_it() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut tools = Tools::new(home(), LIMIT);
        for (name, writes) in [("write", true), ("read", false)] {
            let log = log.clone();
            let body: Body = Box::new(move |args, _, _, _| {
                let log = log.clone();
                Box::pin(async move {
                    log.lock().unwrap().push(format!("start {name}"));
                    tokio::task::yield_now().await;
                    log.lock().unwrap().push(format!("end {name}"));
                    args
                })
            });
            tools.register(name, entry(writes, None, body));
        }
        let (dir, file) = (json!({"path": "/srv/a"}), json!({"path": "/srv/a/b.txt"}));

        tools
            .run(
                &[
                    ("write", &dir, None, "write"),
                    ("read", &file, None, "read"),
                ],
                || false,
                |_, _| {},
            )
            .await;

        assert_eq!(
            *log.lock().unwrap(),
            ["start write", "end write", "start read", "end read"]
        );
    }

    fn saved(note: &str) -> String {
        let path = note
            .lines()
            .find_map(|line| line.strip_prefix("Full output saved to: "))
            .expect("the note names the saved file");
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn a_result_over_its_budget_is_saved_and_shortened() {
        let mut tools = Tools::new(home(), LIMIT);
        let body: Body = Box::new(|args, _, _, _| Box::pin(future::ready(args)));
        tools.register("big", entry(false, Some(1_000), body));
        let text = "é line\n".repeat(300);

        let fitted = tools.fit(vec![("big", text.clone())]);

        assert!(
            fitted[0].starts_with(
                "<persisted-output>\nThis tool result was too large (2100 characters)."
            )
        );
        assert!(fitted[0].contains("Use the read_file tool with offset and limit"));
        assert!(fitted[0].chars().count() < 2_000);
        assert_eq!(saved(&fitted[0]), text);
    }

    #[test]
    fn a_round_over_its_total_shortens_the_largest_first() {
        let tools = Tools::new(home(), LIMIT);
        let sizes = [60_000, 120_000, 50_000];
        let texts: Vec<String> = sizes.iter().map(|size| "x".repeat(*size)).collect();

        let fitted = tools.fit(
            texts
                .iter()
                .map(|text| ("read_file", text.clone()))
                .collect(),
        );

        assert!(
            fitted
                .iter()
                .map(|text| text.chars().count())
                .sum::<usize>()
                < 200_000
        );
        assert_eq!(fitted[0], texts[0]);
        assert!(fitted[1].starts_with("<persisted-output>"));
        assert_eq!(saved(&fitted[1]), texts[1]);
        assert_eq!(fitted[2], texts[2]);
    }

    fn contract_steps() -> BTreeSet<String> {
        let contract: Value =
            serde_norway::from_str(include_str!("../../../docs/api/talk-client.yaml")).unwrap();
        contract["components"]["schemas"]["ToolStep"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item.as_str().unwrap().to_owned())
            .collect()
    }

    fn bare(home: &Path) -> Services {
        Services {
            app_tools: AppTools::All,
            embed: crate::model::Magpie::new("http://127.0.0.1:9", "test-key")
                .unwrap()
                .embedding(),
            forge: None,
            home: home.to_owned(),
            hooks: crate::hooks::Hooks::read(home, true),
            model: crate::model::Magpie::new("http://127.0.0.1:9", "test-key").unwrap(),
            questions: Arc::new(crate::ask::Questions::new(Duration::from_secs(1))),
            refine: tokio::sync::Notify::new(),
            running: crate::turn::Running::default(),
            secrets: None,
            servers: crate::mcp::Servers::none(home),
            shells: Shells::default(),
            steers: crate::steer::Steers::default(),
            store: crate::store::Store::unconnected(),
            tool_limit: LIMIT,
        }
    }

    async fn offered_steps(
        services: &Services,
        kind: Kind,
        agent: &AgentId,
        turn: &Turn,
    ) -> BTreeMap<String, String> {
        let (frames, _rx) = tokio::sync::mpsc::unbounded_channel();
        let needs = Needs {
            agent,
            conversation: turn.conversation,
            frames: &frames,
            kind,
            role: "",
            services,
            turn,
            workdir: None,
        };
        let tools = Tools::offered(&needs).await;
        if kind == Kind::App {
            assert_eq!(tools.step("not_a_tool"), Step::Other);
        }
        tools
            .definitions()
            .into_iter()
            .map(|definition| {
                let name = definition["name"].as_str().unwrap().to_owned();
                let step = tools.step(&name).as_str().to_owned();
                (name, step)
            })
            .collect()
    }

    /// Draft 7 ignores OpenAPI `nullable`, so a test of the raw document would still accept a schema that rejects a null the relay sends.
    fn openapi_nullable(node: &mut Value) {
        match node {
            Value::Array(items) => {
                for item in items {
                    openapi_nullable(item);
                }
            }
            Value::Object(map) => {
                let nullable = map
                    .get("nullable")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                map.remove("nullable");
                if nullable && let Some(ty) = map.get("type").cloned() {
                    map.insert("type".into(), json!([ty, "null"]));
                }
                for value in map.values_mut() {
                    openapi_nullable(value);
                }
            }
            _ => {}
        }
    }

    #[tokio::test]
    async fn every_tool_the_core_offers_has_a_step_of_the_set() {
        let home = home();
        std::fs::create_dir_all(&home).unwrap();
        let services = bare(&home);
        let agent = AgentId::new("alpha");
        let turn = Turn {
            agent: agent.clone(),
            conversation: Uuid::new_v4(),
            id: Uuid::new_v4(),
            message: String::new(),
            content: String::new(),
        };
        let mut found = BTreeMap::new();
        for kind in [Kind::App, Kind::Goal] {
            for (name, step) in offered_steps(&services, kind, &agent, &turn).await {
                if let Some(previous) = found.insert(name, step.clone()) {
                    assert_eq!(previous, step);
                }
            }
        }
        let contract = contract_steps();
        let coded: BTreeSet<_> = Step::ALL
            .iter()
            .map(|step| (*step).as_str().to_owned())
            .collect();
        assert_eq!(contract, coded);
        let mut expect: BTreeMap<_, _> = [
            ("checklist", "other"),
            ("clarify", "asking_the_person"),
            ("goal_open", "goal"),
            ("goal_set", "goal"),
            ("goal_tell", "goal"),
            ("notice", "other"),
            ("open", "memory"),
            ("patch", "writing_a_file"),
            ("plan", "goal"),
            ("read_file", "reading_a_file"),
            ("remember", "memory"),
            ("report", "report"),
            ("routine_set", "other"),
            ("run_note", "goal"),
            ("search", "memory"),
            ("search_files", "reading_a_file"),
            ("secrets", "other"),
            ("skill_view", "reading_a_file"),
            ("skills_list", "other"),
            ("terminal", "running_a_command"),
            ("todo_close", "todo_list"),
            ("todo_open", "todo_list"),
            ("verify", "goal"),
            ("work_list", "other"),
            ("write_file", "writing_a_file"),
        ]
        .into_iter()
        .map(|(name, step)| (name.to_owned(), step.to_owned()))
        .collect();
        // The probe is offered only when a test asks for it. It is other.
        if let Some(step) = found.get("probe") {
            assert_eq!(step, "other");
            expect.insert("probe".to_owned(), step.clone());
        }
        assert_eq!(found, expect);
        let todo_list: Vec<_> = found
            .iter()
            .filter(|(_, step)| step.as_str() == "todo_list")
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(todo_list, ["todo_close", "todo_open"]);
        assert!(found.values().all(|step| contract.contains(step)));
        let mut schema = json!({
            "$ref": "#/components/schemas/AgentTalkEvent",
            "components": serde_norway::from_str::<Value>(include_str!(
                "../../../docs/api/talk-client.yaml"
            ))
            .unwrap()["components"],
        });
        // The talk tests read OpenAPI `nullable` as a JSON Schema union. Draft 7 does not.
        openapi_nullable(&mut schema);
        let validator = jsonschema::draft7::new(&schema).unwrap();
        for step in &contract {
            let frame = json!({
                "event": "tool.completed",
                "data": {
                    "session_id": "s", "run_id": "r", "seq": 1, "ts": 1.0,
                    "call_id": "c", "tool_name": "terminal", "preview": "pwd", "step": step,
                }
            });
            assert!(validator.validate(&frame).is_ok(), "{step}");
        }
        let mut missing = json!({
            "event": "tool.started",
            "data": {
                "session_id": "s", "run_id": "r", "seq": 1, "ts": 1.0,
                "call_id": "c", "tool_name": "terminal", "preview": "pwd",
            }
        });
        assert!(validator.validate(&missing).is_err());
        missing["data"]["step"] = json!("searching the web");
        assert!(validator.validate(&missing).is_err());
        let relay = json!({
            "event": "tool.started",
            "data": {
                "session_id": "s", "run_id": "r", "seq": 1, "ts": 1.0,
                "message_id": "m", "tool_name": null, "preview": null, "args": null,
            }
        });
        assert!(validator.validate(&relay).is_ok());
    }
}
