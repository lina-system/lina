//! The tools the core runs itself: one table from a tool's name to what a call of it needs.

mod budget;
mod clarify;
mod goal_open;
mod goal_set;
mod goal_tell;
mod notice;
mod open;
mod plan;
mod remember;
mod report;
mod routine_set;
mod run_note;
mod search;
pub(crate) mod secrets;
mod skill_view;
mod skills_list;
mod todo_close;
mod todo_open;
mod verify;
mod work_list;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

use crate::ask::Question;
use crate::frames::{Frame, Step};
use crate::services::{AppTools, Services};
use crate::store::{AgentId, StoreError};
use crate::talk::{Kind, Turn};

/// The body of a tool: parsed argument object and the call's id to the JSON result.
/// A refusal is an object with an "error" string.
pub type Body = Box<dyn Fn(Value, String) -> BoxFuture<'static, Value> + Send + Sync>;

/// The question a call puts to the person before it runs, from its parsed argument object.
pub type Ask = Box<dyn Fn(&Value) -> Option<Question> + Send + Sync>;

/// One tool of the table.
pub struct Entry {
    pub description: String,
    /// The JSON schema of the argument object.
    pub parameters: Value,
    /// What the tool is. The talk frame copies it, and a call's arguments never choose it.
    pub step: Step,
    /// The one short line for the talk frame.
    pub preview: Box<dyn Fn(&Value) -> String + Send + Sync>,
    /// The longest result in characters the model reads whole, or None for a tool that uses the round cap.
    pub budget: Option<usize>,
    /// The question a call puts to the person before it runs; None for a call that asks nothing.
    pub ask: Ask,
    pub body: Body,
}

impl Entry {
    pub fn plain(
        description: impl Into<String>,
        parameters: Value,
        step: Step,
        budget: Option<usize>,
        preview: impl Fn(&Value) -> String + Send + Sync + 'static,
        body: Body,
    ) -> Self {
        Self {
            description: description.into(),
            parameters,
            step,
            preview: Box::new(preview),
            budget,
            ask: Box::new(|_| None),
            body,
        }
    }
}

pub(super) fn parse_args<T: DeserializeOwned>(name: &str, args: Value) -> Result<T, Value> {
    serde_json::from_value(args)
        .map_err(|error| json!({"error": format!("{name} arguments: {error}")}))
}

pub(super) fn store_err(error: StoreError) -> Value {
    json!({"error": crate::store::stored(error)})
}

/// What a turn's tools are made from. The fields are in name order; a tool that needs more of the turn adds a field.
pub struct Needs<'a> {
    pub agent: &'a AgentId,
    /// The conversation the turn is in.
    pub conversation: Uuid,
    /// The turn's frames, where a tool puts the card it opens.
    pub frames: &'a UnboundedSender<Frame>,
    /// The kind of the turn's conversation, which decides the table.
    pub kind: Kind,
    /// The agent's stored role, which decides the skills it is offered.
    pub role: &'a str,
    pub services: &'a Services,
    pub turn: &'a Turn,
}

/// The tools of one turn.
pub struct Tools {
    /// The LINA home, where a result too large to read whole is saved.
    home: PathBuf,
    /// The longest a call may run. A question to the person is asked before the call runs, so its wait is not in it.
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

    /// The voice check's table: the question card, the tools that open a goal or a to-do and its card, `remember`, the
    /// tools that search the store and open a hit, and `secrets` only when the check was given a vault.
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

    /// A goal turn's table. A goal session never does the work itself, so it gets no routine tool. It does get `search`
    /// and `open`, over the same rows a conversation turn of its agent may read, `secrets`, whose writes become the
    /// goal's decisions, and `notice`, a line to the person that is no to-do; an app conversation has none, since its
    /// reply is the agent's word to the person.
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

    /// The host tools of a turn, by the kind of its conversation and [`AppTools`]. Each tool registers from its own
    /// file; a new tool adds its file and one line here, in name order. An app conversation gets the record tools and
    /// the skill tools: the engine runs its own file, terminal and search tools, and asks before each call
    /// (crate::policy::rule). skill_view asks for a skill's variable as a card, and the person's answer reaches the
    /// engine's commands (crate::shells). A goal's turn gets no skill tool: its note lists the library skills
    /// (crate::skills::library_note).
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

    /// Runs one call of the table; a call still running past the limit is dropped and returns a timeout error.
    pub async fn run(&self, name: &str, arguments: &Value, call_id: &str) -> Value {
        let entry = match self.check(name, arguments) {
            Ok(entry) => entry,
            Err(refusal) => return refusal,
        };
        let call = (entry.body)(arguments.clone(), call_id.to_owned());
        tokio::time::timeout(self.limit, call).await.unwrap_or_else(|_| {
            json!({"error": format!(
                "Timed out: the call ran past the limit of {} s and was ended. Long work is handed on, not run here: a \
                 conversation session hands it to the goal session, and a goal session to a worker.",
                self.limit.as_secs()
            )})
        })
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

    /// Shortens a result over the tool's budget (or the round cap when none) and saves the whole text to disk.
    pub fn fit(&self, name: &str, text: String) -> String {
        budget::fit(
            &self.home,
            self.entries.get(name).and_then(|entry| entry.budget),
            text,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::future;
    use std::path::Path;

    use super::*;
    use crate::shells::Shells;
    use crate::store::AgentId;
    use crate::talk::Turn;

    const LIMIT: Duration = Duration::from_secs(60);

    fn home() -> PathBuf {
        std::env::temp_dir().join(format!("lina-core-tools-{}", uuid::Uuid::new_v4().simple()))
    }

    fn saved(note: &str) -> String {
        let path = note
            .lines()
            .find_map(|line| line.strip_prefix("Full output saved to: "))
            .expect("the note names the saved file");
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn results_over_budget_or_round_cap_are_saved_and_shortened() {
        let mut tools = Tools::new(home(), LIMIT);
        let body: Body = Box::new(|args, _| Box::pin(future::ready(args)));
        tools.register(
            "big",
            Entry::plain(
                "",
                json!({"type": "object"}),
                Step::Other,
                Some(1_000),
                |_| String::new(),
                body,
            ),
        );
        let text = "é line\n".repeat(300);
        let fitted = tools.fit("big", text.clone());
        assert!(
            fitted.starts_with(
                "<persisted-output>\nThis tool result was too large (2100 characters)."
            )
        );
        assert!(fitted.contains("Read that file to see specific sections"));
        assert!(fitted.chars().count() < 2_000);
        assert_eq!(saved(&fitted), text);

        let small = "x".repeat(60_000);
        assert_eq!(tools.fit("search", small.clone()), small);
        let huge = "x".repeat(205_000);
        let capped = tools.fit("search", huge.clone());
        assert!(capped.starts_with("<persisted-output>"));
        assert_eq!(saved(&capped), huge);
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
            model: crate::model::Magpie::new("http://127.0.0.1:9", "test-key").unwrap(),
            refine: tokio::sync::Notify::new(),
            secrets: None,
            shells: Shells::default(),
            steers: crate::talk::steer::Steers::default(),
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
        };
        let tools = Tools::host(&needs);
        if kind == Kind::App {
            assert_eq!(tools.step("not_a_tool"), Step::Other);
        }
        tools
            .engine_tools()
            .into_iter()
            .map(|tool| {
                let name = tool.name;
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
        let expect: BTreeMap<_, _> = [
            ("clarify", "asking_the_person"),
            ("goal_open", "goal"),
            ("goal_set", "goal"),
            ("goal_tell", "goal"),
            ("notice", "other"),
            ("open", "memory"),
            ("plan", "goal"),
            ("remember", "memory"),
            ("report", "report"),
            ("routine_set", "other"),
            ("run_note", "goal"),
            ("search", "memory"),
            ("secrets", "other"),
            ("skill_view", "reading_a_file"),
            ("skills_list", "other"),
            ("todo_close", "todo_list"),
            ("todo_open", "todo_list"),
            ("verify", "goal"),
            ("work_list", "other"),
        ]
        .into_iter()
        .map(|(name, step)| (name.to_owned(), step.to_owned()))
        .collect();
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
    }
}
