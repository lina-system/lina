//! The tools the core runs itself: one table from a tool's name to what a call of it needs.

macro_rules! ensure {
    ($cond:expr, $msg:expr) => {
        if !($cond) {
            return Err($crate::tools::err($msg).into());
        }
    };
}

macro_rules! reg {
    ($t:expr, $n:expr; $($m:ident),+) => {{ $( $m::register(&mut $t, $n); )+ }};
}

macro_rules! obj {
    ({ $($p:tt)* }) => { serde_json::json!({"type": "object", "properties": { $($p)* }}) };
    ({ $($p:tt)* }, []) => { serde_json::json!({"type": "object", "properties": { $($p)* }, "required": []}) };
    ({ $($p:tt)* }, $($r:literal),+) => { serde_json::json!({"type": "object", "properties": { $($p)* }, "required": [$($r),+]}) };
}

pub(crate) use {ensure, obj};

mod agent_skill;
mod area_page;
mod ask;
mod budget;
mod cache_breaks;
mod check_review;
mod day_start;
mod duty;
mod exclude;
mod expand;
mod feed_propose;
mod forget;
mod goal_open;
mod goal_set;
mod goal_tell;
mod mcp;
mod notebook;
mod notifications_set;
mod open;
mod plan;
mod recorded_failure;
mod remember;
mod report;
mod report_guide;
mod request_parts;
mod routine_outcome;
mod routine_set;
pub use routine_set::apply as routine_set_apply;
mod rule;
mod run_note;
mod search;
pub(crate) mod secrets;
mod skill_view;
mod skills_list;
mod todo_close;
mod todo_open;
mod todo_prepare;
mod verify;
mod view;
mod work_list;

use crate::talk::tools::{calculate, clarify, kind, notice};

use std::{collections::BTreeMap, future::Future, path::PathBuf, time::Duration};

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

use crate::goals::session::{self, Goal};
use crate::goals::{self, Content, Decision, GoalId, Origin, TaskId};
use crate::permissions::ask::Question;
use crate::permissions::decision::Allowed;
use crate::services::{AppTools, Services};
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::talk::frames::Frame;
pub(crate) use crate::talk::frames::Step;
use crate::talk::{Kind, Turn};
pub(crate) use crate::text::one_line;
pub use budget::{RESULT_MAX, file_prefix};

pub type Body = Box<dyn Fn(Value, String) -> BoxFuture<'static, Value> + Send + Sync>;
pub type Ask = Box<dyn Fn(&Value) -> Option<Question> + Send + Sync>;

pub struct Entry {
    pub description: String,
    pub parameters: Value,
    pub step: Step,
    /// For a tool whose calls differ in what they do: the step of one call, from its arguments.
    pub step_of: Option<fn(&Value) -> Step>,
    /// Defaults to `true` so unclassified verbs are treated as mutating across crash recovery.
    pub mutating: bool,
    pub mutating_of: Option<fn(&Value) -> bool>,
    pub preview: Box<dyn Fn(&Value) -> String + Send + Sync>,
    pub budget: Option<usize>,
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
            step_of: None,
            mutating: true,
            mutating_of: None,
            preview: Box::new(preview),
            budget,
            ask: Box::new(|_| None),
            body,
        }
    }
}

pub(crate) enum ToolErr {
    Refusal(Value),
    Store(StoreError),
}
impl From<StoreError> for ToolErr {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}
impl From<tokio_postgres::Error> for ToolErr {
    fn from(e: tokio_postgres::Error) -> Self {
        Self::Store(e.into())
    }
}
impl From<Value> for ToolErr {
    fn from(v: Value) -> Self {
        Self::Refusal(v)
    }
}

pub(crate) fn err(msg: impl Serialize) -> Value {
    json!({"error": msg})
}
pub(super) fn refuse<T>(msg: impl Serialize) -> Result<T, ToolErr> {
    Err(ToolErr::Refusal(err(msg)))
}
pub(super) async fn refuse_unserved<T>(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<T, ToolErr> {
    let served = goals::agents(tx).await?;
    let list = served
        .into_iter()
        .filter_map(|a| a.model.map(|_| a.id))
        .collect::<Vec<_>>()
        .join(", ");
    refuse(format!(
        "the core serves no agent '{}'; it serves: {list}",
        agent.as_str()
    ))
}
pub(super) fn parse_args<T: DeserializeOwned>(name: &str, args: Value) -> Result<T, Value> {
    serde_json::from_value(args).map_err(|e| err(format!("{name} arguments: {e}")))
}
pub(super) fn store_err(error: StoreError) -> Value {
    err(crate::store::stored(error))
}

pub(super) async fn scoped_tx(
    store: &Store,
    agent: &AgentId,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<Value, ToolErr>,
) -> Value {
    let mut refusal = None;
    let res = store
        .scoped(agent, async |tx| match work(tx).await {
            Ok(v) => Ok(v),
            Err(ToolErr::Refusal(v)) => {
                refusal = Some(v);
                Ok(Value::Null)
            }
            Err(ToolErr::Store(e)) => Err(e),
        })
        .await;
    match (res, refusal) {
        (_, Some(v)) | (Ok(v), None) => v,
        (Err(e), None) => store_err(e),
    }
}

pub(super) async fn conv_goal(tx: &Transaction<'_>, conversation: Uuid) -> Result<Goal, ToolErr> {
    session::of_conversation(tx, conversation)
        .await?
        .ok_or_else(|| err("this conversation holds no goal").into())
}

pub(super) async fn goal_task(
    tx: &Transaction<'_>,
    goal: GoalId,
    n: i32,
) -> Result<TaskId, ToolErr> {
    session::task(tx, goal, n)
        .await?
        .ok_or_else(|| err(format!("the goal has no task {n}")).into())
}

pub(super) async fn goal_chat(tx: &Transaction<'_>, agent: &AgentId) -> Result<Uuid, ToolErr> {
    session::chat(tx, agent)
        .await?
        .ok_or_else(|| err(session::UNSERVED).into())
}

pub(super) async fn ensure_no_internal_refs(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conv: Uuid,
    goal: Option<GoalId>,
    fields: &[(&str, &str)],
) -> Result<(), ToolErr> {
    let has_any = fields
        .iter()
        .any(|(_, text)| !goals::find_internal_refs(text).is_empty());
    if !has_any {
        return Ok(());
    }
    let raw = crate::talk::queries::owner_texts_for_ref_check(
        tx,
        agent.as_str(),
        conv,
        goal.map(|g| g.0),
    )
    .await?;
    let owner_texts: Vec<&str> = raw.iter().map(String::as_str).collect();
    let issues: Vec<(&str, Vec<goals::FoundRef>)> = fields
        .iter()
        .filter_map(|(name, text)| {
            let refs = goals::unspoken_internal_refs(text, &owner_texts);
            (!refs.is_empty()).then_some((*name, refs))
        })
        .collect();
    if issues.is_empty() {
        return Ok(());
    }
    refuse(goals::format_refusal(&issues))
}

pub(crate) fn decision<'a>(
    content: Content<'a>,
    origin: Origin,
    tier: Option<i16>,
    message: Option<i64>,
    why: Option<&'a str>,
) -> Decision<'a> {
    Decision {
        content,
        origin,
        tier,
        todo: None,
        message,
        why,
        turn: None,
    }
}

pub(crate) fn arg_str<'a>(args: &'a Value, key: &str) -> &'a str {
    args[key].as_str().unwrap_or_default()
}

#[derive(Clone)]
pub(crate) struct Ctx {
    pub store: Store,
    pub agent: AgentId,
    pub conv: Uuid,
    pub turn: Uuid,
    pub frames: UnboundedSender<Frame>,
    pub learned_findings: bool,
}
impl Ctx {
    pub(crate) fn new(n: &Needs<'_>) -> Self {
        Self {
            store: n.services.store.clone(),
            agent: n.agent.clone(),
            conv: n.conversation,
            turn: n.turn.id,
            frames: n.frames.clone(),
            learned_findings: n.services.learned_findings,
        }
    }
    pub(crate) async fn tx(
        &self,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<Value, ToolErr>,
    ) -> Value {
        scoped_tx(&self.store, &self.agent, work).await
    }
}

pub(crate) async fn worker_read(
    services: &Services,
    agent: &AgentId,
    run: Uuid,
    name: &str,
    args: &Value,
) -> Option<Value> {
    let fields = args.as_object()?;
    let answer = match name {
        "lina_recall"
            if fields
                .keys()
                .all(|k| matches!(k.as_str(), "query" | "limit")) =>
        {
            if args["query"].as_str()?.trim().is_empty()
                || fields
                    .get("limit")
                    .is_some_and(|v| !matches!(v.as_u64(), Some(1..=50)))
            {
                return None;
            }
            search::search(
                &services.store,
                &services.embed,
                agent,
                crate::model::SearchSource::Run(run),
                args,
                &crate::memory::recall::Session::default(),
                services.learned_findings,
                None,
            )
            .await
        }
        "lina_open" if fields.keys().all(|k| matches!(k.as_str(), "ref" | "at")) => {
            let reference = args["ref"].as_str()?.trim();
            if reference.is_empty()
                || reference.starts_with("file:")
                || fields.get("at").is_some_and(|v| v.as_u64().is_none())
            {
                return None;
            }
            open::open(
                &services.store,
                agent,
                None,
                crate::memory::reads::Target::Run(run),
                None,
                args,
                services.learned_findings,
            )
            .await
        }
        _ => return None,
    };
    Some(answer.unwrap_or_else(|e| e))
}

pub struct Needs<'a> {
    pub agent: &'a AgentId,
    pub conversation: Uuid,
    pub frames: &'a UnboundedSender<Frame>,
    pub kind: Kind,
    pub role: &'a str,
    pub services: &'a Services,
    pub turn: &'a Turn,
    pub held_outputs: Option<crate::talk::presend::HeldOutputs>,
}

pub struct Tools {
    home: PathBuf,
    /// Timeout excludes any pre-call person question wait.
    limit: Duration,
    /// The recall session shared with `search` so discarded attempts roll back in place.
    recall: crate::memory::recall::Session,
    /// Ordered by name for deterministic request definitions.
    entries: BTreeMap<String, Entry>,
}

impl Tools {
    pub fn new(home: PathBuf, limit: Duration) -> Self {
        Self {
            entries: BTreeMap::new(),
            home,
            limit,
            recall: crate::memory::recall::Session::default(),
        }
    }

    pub(crate) fn recall(&self) -> crate::memory::recall::Session {
        self.recall.clone()
    }

    pub(crate) fn host(needs: &Needs<'_>) -> Self {
        let mut t = Self::new(needs.services.home.clone(), needs.services.tool_limit);
        t.recall = match needs.kind {
            Kind::Goal => crate::memory::recall::Session::default(),
            Kind::App => needs
                .services
                .running
                .recall
                .conversation(needs.conversation),
        };
        reg!(t, needs; ask, calculate, expand, open, rule, search, todo_open);
        if needs.kind == Kind::Goal
            || needs.services.app_tools == AppTools::All
            || needs.services.secrets.is_some()
        {
            secrets::register(&mut t, needs);
        }
        match (needs.kind, needs.services.app_tools) {
            (Kind::Goal, _) => {
                reg!(t, needs; agent_skill, area_page, check_review, feed_propose, goal_set, notebook, notice, plan, recorded_failure, report, report_guide, run_note, todo_close, todo_prepare, verify, work_list)
            }
            (Kind::App, app) => {
                clarify::register(&mut t);
                reg!(t, needs; area_page, exclude, forget, goal_open, kind, remember);
                if needs.turn.routine {
                    routine_outcome::register(&mut t, needs);
                }
                if app == AppTools::All {
                    if !needs.turn.routine {
                        mcp::register(&mut t, needs);
                        request_parts::register(&mut t, needs);
                    }
                    reg!(t, needs; agent_skill, cache_breaks, check_review, day_start, duty, feed_propose, goal_tell, notebook, notifications_set, recorded_failure, report, report_guide, routine_set, skill_view, skills_list, todo_close, todo_prepare, view, work_list);
                }
            }
        }
        for name in crate::talk::subagent::TOOLS {
            t.read_only(name);
        }
        t.mutating_by("agent_skill", is_agent_skill_mutating);
        t.mutating_by("duty", is_duty_mutating);
        t.mutating_by("exclude", exclude::is_mutating);
        t.mutating_by("plan", is_plan_mutating);
        t.mutating_by("secrets", is_secrets_mutating);
        t.mutating_by("notebook", is_notebook_mutating);
        t.mutating_by("view", is_view_mutating);
        t
    }

    /// Every tool the core offers in either kind of turn, to name the step and preview of calls already made
    /// (crate::talk::history). Nothing runs them.
    pub(crate) fn described(services: &Services, agent: &AgentId) -> Self {
        let (frames, _) = tokio::sync::mpsc::unbounded_channel();
        let turn = Turn {
            agent: agent.clone(),
            conversation: Uuid::nil(),
            id: Uuid::nil(),
            message: String::new(),
            reset_for: None,
            content: String::new(),
            routine: true,
            mode: crate::talk::Mode::App,
        };
        let needs = |kind| Needs {
            agent,
            conversation: Uuid::nil(),
            frames: &frames,
            kind,
            role: "",
            services,
            turn: &turn,
            held_outputs: None,
        };
        let mut tools = Self::host(&needs(Kind::Goal));
        tools.entries.extend(Self::host(&needs(Kind::App)).entries);
        tools
    }

    pub fn register(&mut self, name: impl Into<String>, entry: Entry) {
        self.entries.insert(name.into(), entry);
    }

    /// Runs a tool of an app turn as the engine calls it.
    #[cfg(feature = "test-tools")]
    pub async fn test_run(
        services: &crate::talk::TestServices,
        turn: &Turn,
        name: &str,
        arguments: &Value,
    ) -> Value {
        let (frames, _heard) = tokio::sync::mpsc::unbounded_channel();
        let tools = Self::host(&Needs {
            agent: &turn.agent,
            conversation: turn.conversation,
            frames: &frames,
            kind: Kind::App,
            role: "",
            services: &services.0,
            turn,
            held_outputs: None,
        });
        tools
            .run(name, arguments, "call", Allowed::unrecorded())
            .await
    }

    #[cfg(feature = "test-tools")]
    pub fn test_register(&mut self, name: &str, mutating: bool, body: Body) {
        let mut entry = Entry::plain(
            "",
            json!({"type": "object"}),
            Step::Other,
            None,
            |_| String::new(),
            body,
        );
        entry.mutating = mutating;
        self.register(name, entry);
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "forwards tool metadata, preview, context, and async handler into Entry::plain"
    )]
    pub(crate) fn add<C, F, Fut>(
        &mut self,
        name: &str,
        desc: impl Into<String>,
        params: Value,
        step: Step,
        budget: Option<usize>,
        preview: impl Fn(&Value) -> String + Send + Sync + 'static,
        ctx: C,
        f: F,
    ) where
        C: Clone + Send + Sync + 'static,
        F: Fn(C, Value, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, Value>> + Send + 'static,
    {
        let body: Body = Box::new(move |a, c| {
            let fut = f(ctx.clone(), a, c);
            Box::pin(async move { fut.await.unwrap_or_else(|e| e) })
        });
        self.register(
            name,
            Entry::plain(desc, params, step, budget, preview, body),
        );
    }

    /// Names the step of each call of a registered tool from the call's arguments.
    pub(super) fn step_by(&mut self, name: &str, of: fn(&Value) -> Step) {
        if let Some(entry) = self.entries.get_mut(name) {
            entry.step_of = Some(of);
        }
    }

    pub(super) fn read_only(&mut self, name: &str) {
        if let Some(entry) = self.entries.get_mut(name) {
            entry.mutating = false;
        }
    }

    pub(super) fn mutating_by(&mut self, name: &str, of: fn(&Value) -> bool) {
        if let Some(entry) = self.entries.get_mut(name) {
            entry.mutating_of = Some(of);
        }
    }

    pub(crate) fn engine_tools(&self, kind: Kind) -> Vec<crate::wire::frame::Tool> {
        use crate::wire::frame::ToolPackage;
        let package = match kind {
            Kind::App => ToolPackage::Conversation,
            Kind::Goal => ToolPackage::Goal,
        };
        self.entries
            .iter()
            .map(|(n, e)| crate::wire::frame::Tool {
                name: n.clone(),
                description: e.description.clone(),
                parameters: e.parameters.clone(),
                load_mode: package.load_mode(n),
            })
            .collect()
    }

    /// Whether the core runs this tool itself. Every other tool is the engine's, and the engine asks the core before it
    /// runs one.
    pub fn hosts(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    pub fn step(&self, name: &str, arguments: &Value) -> Step {
        self.entries.get(name).map_or(Step::Other, |e| {
            e.step_of.map_or(e.step, |of| of(arguments))
        })
    }
    pub fn mutating(&self, name: &str, arguments: &Value) -> bool {
        self.entries
            .get(name)
            .is_none_or(|e| e.mutating_of.map_or(e.mutating, |of| of(arguments)))
    }
    pub fn preview(&self, name: &str, arguments: &Value) -> String {
        self.entries
            .get(name)
            .map_or_else(String::new, |e| (e.preview)(arguments))
    }
    pub fn question(&self, name: &str, arguments: &Value) -> Option<Question> {
        (self.check(name, arguments).ok()?.ask)(arguments)
    }

    /// Runs a call the core let through: `_allowed` is the stored verdict it runs on.
    pub(crate) async fn run(
        &self,
        name: &str,
        arguments: &Value,
        call_id: &str,
        _allowed: Allowed,
    ) -> Value {
        let entry = match self.check(name, arguments) {
            Ok(e) => e,
            Err(r) => return r,
        };
        let call = (entry.body)(arguments.clone(), call_id.to_owned());
        let secs = self.limit.as_secs();
        let msg = format!(
            "Timed out: the call ran past the limit of {secs} s and was ended. Long work is handed on, not run here: a conversation session hands it to the goal session, and a goal session to a worker."
        );
        tokio::time::timeout(self.limit, call)
            .await
            .unwrap_or_else(|_| err(msg))
    }

    fn check(&self, name: &str, arguments: &Value) -> Result<&Entry, Value> {
        let Some(entry) = self.entries.get(name) else {
            let avail: Vec<_> = self.entries.keys().map(String::as_str).collect();
            return Err(err(format!(
                "Tool '{name}' does not exist. Available tools: {}",
                avail.join(", ")
            )));
        };
        ensure!(
            arguments.is_object(),
            format!("{name} arguments must be a JSON object")
        );
        Ok(entry)
    }

    pub fn fit(&self, conversation: Uuid, name: &str, text: String) -> String {
        budget::fit(
            &self.home,
            conversation,
            self.entries.get(name).and_then(|e| e.budget),
            text,
        )
    }
}

fn is_plan_mutating(args: &Value) -> bool {
    let has_list_op = |k: &str| match args.get(k) {
        None | Some(Value::Null) => false,
        Some(Value::Array(items)) => !items.is_empty(),
        Some(_) => true,
    };
    let has_op = has_list_op("add")
        || has_list_op("drop")
        || has_list_op("decided")
        || ["expected", "playbook", "line"]
            .iter()
            .any(|k| args.get(*k).is_some_and(|v| !v.is_null()));
    !(args.get("read").is_some_and(|v| !v.is_null()) && !has_op)
}

fn is_duty_mutating(args: &Value) -> bool {
    args["action"].as_str() != Some("list")
}

fn is_secrets_mutating(args: &Value) -> bool {
    args["action"].as_str() != Some("list")
}

fn is_agent_skill_mutating(args: &Value) -> bool {
    !matches!(args["action"].as_str(), Some("list" | "get"))
}

fn is_notebook_mutating(args: &Value) -> bool {
    args["action"].as_str() != Some("search")
}

fn is_view_mutating(args: &Value) -> bool {
    !matches!(args["do"].as_str(), Some("guide" | "open"))
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::future;

    use super::*;
    use crate::talk::shells::Shells;

    const LIMIT: Duration = Duration::from_secs(60);

    fn tmp() -> PathBuf { std::env::temp_dir().join(format!("lina-core-tools-{}", Uuid::new_v4().simple())) }
    fn saved(note: &str) -> String {
        std::fs::read_to_string(note.lines().find_map(|s| s.strip_prefix("LINA saved all of it to: ")).unwrap()).unwrap()
    }

    #[test]
    fn results_over_budget_or_the_bound_are_saved_and_shortened() {
        let mut tools = Tools::new(tmp(), LIMIT);
        let b: Body = Box::new(|a, _| Box::pin(future::ready(a)));
        tools.register("big", Entry::plain("", json!({"type": "object"}), Step::Other, Some(1_000), |_| String::new(), b));
        let text = "é line\n".repeat(300);
        let conversation = Uuid::new_v4();
        let fitted = tools.fit(conversation, "big", text.clone());
        assert!(fitted.contains(&format!("/tool-results/{}", file_prefix(conversation))));
        assert!(fitted.starts_with("<lina-saved-result>\nThis tool result was too large to show whole (2100 characters)."));
        assert!(fitted.contains("That file is yours to read: page through it with `read`") && fitted.chars().count() < 2_000);
        assert_eq!(saved(&fitted), text);
        let small = "x".repeat(32_000);
        assert_eq!(tools.fit(conversation, "search", small.clone()), small);
        // 33,000 bytes in 11,000 characters: the bound counts bytes, as the route's own swap cannot count fewer.
        let wide = "가".repeat(11_000);
        let capped = tools.fit(conversation, "search", wide.clone());
        assert!(capped.starts_with("<lina-saved-result>") && saved(&capped) == wide);
    }

    fn openapi_nullable(node: &mut Value) {
        match node {
            Value::Array(items) => items.iter_mut().for_each(openapi_nullable),
            Value::Object(map) => {
                if map.remove("nullable") == Some(json!(true)) && let Some(ty) = map.get("type").cloned() {
                    map.insert("type".into(), json!([ty, "null"]));
                }
                map.values_mut().for_each(openapi_nullable);
            }
            _ => {}
        }
    }

    #[tokio::test]
    async fn every_tool_the_core_offers_has_a_step_of_the_set() {
        let home = tmp();
        std::fs::create_dir_all(&home).unwrap();
        let m = || crate::model::Magpie::new("http://127.0.0.1:9", "test-key").unwrap();
        let services = Services {
            app_tools: AppTools::All, background: crate::talk::background::Background::default(), briefing: crate::memory::briefing::Options::default(), embed: m().embedding(), forge: None, home, learned_findings: false, mcp_oauth: None, model: m(),
            presend: std::sync::Arc::new(crate::talk::presend::Disabled),
            inner_life: tokio::sync::Notify::new(), refine: tokio::sync::Notify::new(), running: crate::talk::running::Running::default(), secrets: None, shells: Shells::default(),
            steers: crate::talk::steer::Steers::default(), store: crate::store::Store::unconnected(),
            summary_claims: crate::memory::refine::summary::Claims::default(), tool_limit: LIMIT,
            world_state: std::sync::Arc::new(crate::application::context::Disabled),
        };
        let (agent, conv, id) = (AgentId::new("alpha"), Uuid::new_v4(), Uuid::new_v4());
        let turn = Turn { agent: agent.clone(), conversation: conv, id, message: String::new(), reset_for: None, content: String::new(), routine: true, mode: crate::talk::Mode::App };
        let (frames, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut found = BTreeMap::new();
        for kind in [Kind::App, Kind::Goal] {
            let needs = Needs { agent: &agent, conversation: conv, frames: &frames, kind, role: "", services: &services, turn: &turn, held_outputs: None };
            let tools = Tools::host(&needs);
            if kind == Kind::App { assert_eq!(tools.step("not_a_tool", &Value::Null), Step::Other); }
            assert_eq!(tools.hosts("kind"), kind == Kind::App);
            if kind == Kind::App { assert!(tools.run("kind", &json!({"how": "mend-socks"}), "c", Allowed::unrecorded()).await["error"].as_str().unwrap().contains("mend-socks")); }
            assert_eq!(tools.hosts("view"), kind == Kind::App, "a goal session has no tool for views");
            for tool in tools.engine_tools(kind) {
                let step = tools.step(&tool.name, &Value::Null).as_str().to_owned();
                if let Some(prev) = found.insert(tool.name, step.clone()) { assert_eq!(prev, step); }
            }
        }
        let yaml: Value = serde_norway::from_str(include_str!("../../../contracts/openapi/talk.yaml")).unwrap();
        let contract: BTreeSet<_> = yaml["components"]["schemas"]["ToolStep"]["enum"].as_array().unwrap().iter().map(|i| i.as_str().unwrap().to_owned()).collect();
        let coded: BTreeSet<_> = Step::ALL.iter().map(|s| s.as_str().to_owned()).collect();
        assert_eq!(contract, coded);
        let pairs = "agent_skill=other area_page=memory ask=memory cache_breaks=other calculate=other check_review=goal clarify=asking_the_person day_start=other duty=goal exclude=memory expand=memory feed_propose=memory forget=memory goal_open=goal goal_set=goal goal_tell=goal kind=other monitor_report_reading=other notebook=memory notice=other notifications_set=other open=memory plan=goal recorded_failure=other remember=memory report=report report_guide=report routine_no_update=other routine_report_failure=other routine_set=other rule=memory run_note=goal search=memory secrets=other skill_view=reading_a_file skills_list=other todo_close=todo_list todo_open=todo_list todo_prepare=todo_list verify=goal view=other work_list=other";
        assert_eq!(found.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" "), pairs);
        assert_eq!(found.keys().filter(|k| found[*k] == "todo_list").collect::<Vec<_>>(), ["todo_close", "todo_open", "todo_prepare"]);
        assert!(found.values().all(|s| contract.contains(s)));
        let mut schema = json!({"$ref": "#/components/schemas/AgentTalkEvent", "components": yaml["components"]});
        openapi_nullable(&mut schema);
        let validator = jsonschema::draft7::new(&schema).unwrap();
        let ok = |ev, step: Option<&str>| {
            let mut d = json!({"session_id": "s", "run_id": "r", "seq": 1, "ts": 1.0, "call_id": "c", "tool_name": "terminal", "preview": "pwd"});
            if let Some(step) = step { d["step"] = json!(step); }
            validator.validate(&json!({"event": ev, "data": d})).is_ok()
        };
        assert!(contract.iter().all(|s| ok("tool.completed", Some(s))) && !ok("tool.started", None) && !ok("tool.started", Some("searching the web")));
    }

    #[test]
    fn search_description_marks_own_words_and_summaries_unconfirmed_and_keeps_work_records() {
        let home = tmp();
        std::fs::create_dir_all(&home).unwrap();
        let m = || crate::model::Magpie::new("http://127.0.0.1:9", "test-key").unwrap();
        let services = Services {
            app_tools: AppTools::All, background: crate::talk::background::Background::default(), briefing: crate::memory::briefing::Options::default(), embed: m().embedding(), forge: None, home, learned_findings: false, mcp_oauth: None, model: m(),
            presend: std::sync::Arc::new(crate::talk::presend::Disabled),
            inner_life: tokio::sync::Notify::new(), refine: tokio::sync::Notify::new(), running: crate::talk::running::Running::default(), secrets: None, shells: Shells::default(),
            steers: crate::talk::steer::Steers::default(), store: crate::store::Store::unconnected(),
            summary_claims: crate::memory::refine::summary::Claims::default(), tool_limit: LIMIT,
            world_state: std::sync::Arc::new(crate::application::context::Disabled),
        };
        let (agent, conv, id) = (AgentId::new("alpha"), Uuid::new_v4(), Uuid::new_v4());
        let turn = Turn { agent: agent.clone(), conversation: conv, id, message: String::new(), reset_for: None, content: String::new(), routine: true, mode: crate::talk::Mode::App };
        let (frames, _rx) = tokio::sync::mpsc::unbounded_channel();
        for (label, kind) in [("app", Kind::App), ("goal", Kind::Goal)] {
            let needs = Needs { agent: &agent, conversation: conv, frames: &frames, kind, role: "", services: &services, turn: &turn, held_outputs: None };
            let tools = Tools::host(&needs);
            let desc = tools.engine_tools(kind).into_iter().find(|t| t.name == "search").unwrap().description;
            for phrase in [
                "shows what you said, not that it is true",
                "a summary (sum) is a pointer to what it stands for",
                "Open the original before you rely on either for a fact, a date or an amount",
                "if only your earlier answer exists, say you could not confirm it",
                "A goal, to-do or decision remains a record of work.",
            ] {
                assert!(desc.contains(phrase), "{label} search description missing {phrase:?}: {desc}");
            }
            assert_eq!(desc.matches("A line is on the page every agent shares or on your own page, and the hit names which.").count(), 1);
            let expand_desc = tools.engine_tools(kind).into_iter().find(|t| t.name == "expand").unwrap().description;
            for phrase in ["sum:<id>", "partly omitted", "no model call", "32000 UTF-8 byte", "24576 bytes", "next"] {
                assert!(expand_desc.contains(phrase), "{label} expand description missing {phrase:?}: {expand_desc}");
            }
        }
    }

    #[test]
    fn goal_prompt_names_only_tools_offered_on_goal_turns() {
        let home = tmp();
        std::fs::create_dir_all(&home).unwrap();
        let m = || crate::model::Magpie::new("http://127.0.0.1:9", "test-key").unwrap();
        let services = Services {
            app_tools: AppTools::All, background: crate::talk::background::Background::default(), briefing: crate::memory::briefing::Options::default(), embed: m().embedding(), forge: None, home, learned_findings: false, mcp_oauth: None, model: m(),
            presend: std::sync::Arc::new(crate::talk::presend::Disabled),
            inner_life: tokio::sync::Notify::new(), refine: tokio::sync::Notify::new(), running: crate::talk::running::Running::default(), secrets: None, shells: Shells::default(),
            steers: crate::talk::steer::Steers::default(), store: crate::store::Store::unconnected(),
            summary_claims: crate::memory::refine::summary::Claims::default(), tool_limit: LIMIT,
            world_state: std::sync::Arc::new(crate::application::context::Disabled),
        };
        let (agent, conv, id) = (AgentId::new("alpha"), Uuid::new_v4(), Uuid::new_v4());
        let turn = Turn { agent: agent.clone(), conversation: conv, id, message: String::new(), reset_for: None, content: String::new(), routine: true, mode: crate::talk::Mode::App };
        let (frames, _rx) = tokio::sync::mpsc::unbounded_channel();
        let needs = |kind| Needs { agent: &agent, conversation: conv, frames: &frames, kind, role: "", services: &services, turn: &turn, held_outputs: None };
        let app = Tools::host(&needs(Kind::App));
        let goal = Tools::host(&needs(Kind::Goal));
        assert!(app.hosts("remember"));
        assert!(!goal.hosts("remember"));

        let b = crate::memory::briefing::Briefing::default();
        let chat = crate::prompt::system("alpha", "Alpha", "Checks", "Alpha is brief.", &b, &[]);
        for rule in ["report-16", "know-6"] {
            assert!(chat.lines().any(|line| line.starts_with(&format!("- {rule}:")) && line.contains("`remember`")));
        }
        let goal_prompt = crate::prompt::goal_system("alpha", "Alpha", "Checks", "Alpha is brief.", &b, &[]);
        assert!(!goal_prompt.to_ascii_lowercase().contains("remember"), "goal prompt mentions remember");
        let plan = goal.engine_tools(Kind::Goal).into_iter().find(|t| t.name == "plan").unwrap();
        let fields = &plan.parameters["properties"]["add"]["items"]["properties"];
        // Inline code also includes a skill link and schema/literal words in session.md; `task` is an engine tool.
        for name in goal_prompt.split('`').skip(1).step_by(2) {
            if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                || fields.get(name).is_some()
                || matches!(name, "unslop" | "timeout_secs" | "argv" | "then" | "test" | "branch" | "nonempty_files")
            {
                continue;
            }
            assert!(goal.hosts(name) || name == "task", "goal prompt names unavailable tool {name}");
        }
    }

    #[test]
    fn unclassified_and_mutating_tools_default_to_mutating() {
        let home = tmp();
        std::fs::create_dir_all(&home).unwrap();
        let m = || crate::model::Magpie::new("http://127.0.0.1:9", "test-key").unwrap();
        let services = Services {
            app_tools: AppTools::All, background: crate::talk::background::Background::default(), briefing: crate::memory::briefing::Options::default(), embed: m().embedding(), forge: None, home, learned_findings: false, mcp_oauth: None, model: m(),
            presend: std::sync::Arc::new(crate::talk::presend::Disabled),
            inner_life: tokio::sync::Notify::new(), refine: tokio::sync::Notify::new(), running: crate::talk::running::Running::default(), secrets: None, shells: Shells::default(),
            steers: crate::talk::steer::Steers::default(), store: crate::store::Store::unconnected(),
            summary_claims: crate::memory::refine::summary::Claims::default(), tool_limit: LIMIT,
            world_state: std::sync::Arc::new(crate::application::context::Disabled),
        };
        let (agent, conv, id) = (AgentId::new("alpha"), Uuid::new_v4(), Uuid::new_v4());
        let turn = Turn { agent: agent.clone(), conversation: conv, id, message: String::new(), reset_for: None, content: String::new(), routine: true, mode: crate::talk::Mode::App };
        let (frames, _rx) = tokio::sync::mpsc::unbounded_channel();
        let app = Tools::host(&Needs { agent: &agent, conversation: conv, frames: &frames, kind: Kind::App, role: "", services: &services, turn: &turn, held_outputs: None });
        let goal = Tools::host(&Needs { agent: &agent, conversation: conv, frames: &frames, kind: Kind::Goal, role: "", services: &services, turn: &turn, held_outputs: None });
        for name in crate::talk::subagent::TOOLS {
            assert!(!app.mutating(name, &json!({})), "{name}");
        }
        assert!(app.mutating("not_a_registered_tool", &json!({})));
        assert!(app.mutating("remember", &json!({"line": "x"})));
        assert!(app.mutating("forget", &json!({})));
        assert!(app.mutating("kind", &json!({"how": "answer"})));
        assert!(!app.mutating("agent_skill", &json!({"action": "list"})));
        assert!(!app.mutating("agent_skill", &json!({"action": "get", "name": "s"})));
        assert!(app.mutating("agent_skill", &json!({"action": "draft"})));
        assert!(goal.mutating("agent_skill", &json!({})));
        assert!(!app.mutating("notebook", &json!({"action": "search", "query": "q"})));
        assert!(app.mutating("notebook", &json!({"action": "open"})));
        assert!(app.mutating("notebook", &json!({})));
        assert!(!app.mutating("duty", &json!({"action": "list"})));
        assert!(app.mutating("duty", &json!({"action": "end"})));
        assert!(!app.mutating("view", &json!({"do": "guide"})));
        assert!(!app.mutating("view", &json!({"do": "open", "id": "v"})));
        assert!(app.mutating("view", &json!({"do": "make"})));
        assert!(!goal.mutating("plan", &json!({"read": 1})));
        assert!(!goal.mutating("plan", &json!({"read": 1, "add": []})));
        assert!(goal.mutating("plan", &json!({"read": 1, "line": "x"})));
        assert!(goal.mutating("plan", &json!({"read": 1, "add": "bad"})));
        assert!(goal.mutating("plan", &json!({"add": []})));
        assert!(!goal.mutating("secrets", &json!({"action": "list"})));
        assert!(goal.mutating("secrets", &json!({"action": "add"})));
        assert!(goal.mutating("secrets", &json!({})));
    }
}
