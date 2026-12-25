use std::collections::{HashMap, HashSet};

use serde_json::Value;
use tokio_postgres::Client;
use tokio_postgres::types::Json;

use crate::store::{AgentId, Store, StoreError, Transaction};

const KNOWN: &str =
    "SELECT EXISTS (SELECT FROM world.agents WHERE agent_id = $1 AND deleted_at IS NULL)";

/// The time zone of `agent` from a transaction of any scope: row-level security hides the agent's row from a shared one.
pub(crate) async fn timezone(
    tx: &Transaction<'_>,
    agent: &str,
) -> Result<Option<String>, StoreError> {
    let sql = "SELECT world.agent_timezone($1)";
    Ok(tx.query_one(sql, &[&agent]).await?.get(0))
}

const TURN_ZONE: &str = concat!(
    "SELECT ",
    crate::world::read::turn_zone!(),
    " FROM world.agents WHERE agent_id = $1"
);

/// The zone a turn of `agent` is told the time in, so what the person says in it is kept under the day it was told.
pub(crate) async fn turn_zone(tx: &Transaction<'_>, agent: &AgentId) -> Result<String, StoreError> {
    Ok(tx.query_one(TURN_ZONE, &[&agent.as_str()]).await?.get(0))
}

/// `timezone` here is the agent's own setting, which a turn follows only while the person has none saved.
pub(crate) async fn settings_view(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Option<Value>, StoreError> {
    let sql = "SELECT timezone, reasoning_effort FROM world.agents WHERE agent_id = $1 AND deleted_at IS NULL";
    let Some(row) = tx.query_opt(sql, &[&agent.as_str()]).await? else {
        return Ok(None);
    };
    let relationship =
        if crate::world::bonds::has_shared_history(tx, agent, crate::world::bonds::OWNER_PERSON_ID)
            .await?
        {
            "함께 이야기를 나눠 왔어요."
        } else {
            "아직 관계 기록이 없어요."
        };
    let mut view = serde_json::json!({
        "timezone": row.get::<_, String>(0),
        "reasoning_effort": row.get::<_, String>(1),
        "relationship": relationship
    });
    if let Some(summary) = crate::world::tastes::summary(tx).await? {
        view["taste_summary"] = Value::String(summary);
    }
    Ok(Some(view))
}

#[derive(Default)]
pub struct Levels {
    listed: Option<HashSet<String>>,
    efforts: HashMap<String, Vec<String>>,
}

impl Levels {
    pub fn read(listing: &Value) -> Self {
        let (mut listed, mut efforts) = (HashSet::new(), HashMap::new());
        for m in listing["data"].as_array().into_iter().flatten() {
            let Some(id) = m["id"].as_str() else { continue };
            listed.insert(id.to_owned());
            let lv: Vec<String> = m["reasoning_levels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l.as_str().map(str::to_owned))
                .collect();
            if !lv.is_empty() {
                efforts.insert(id.to_owned(), lv);
            }
        }
        Self {
            listed: Some(listed),
            efforts,
        }
    }

    pub(crate) fn check(&self, model: &str, effort: &str) -> Result<(), Fault> {
        if self.unlisted(model) {
            return Err(Fault::Unlisted(model.to_owned()));
        }
        if let Some(taken) = self.refusing(model, effort) {
            return Err(Fault::Effort {
                model: model.into(),
                effort: effort.into(),
                levels: taken.join(", "),
            });
        }
        Ok(())
    }

    fn refusing(&self, model: &str, effort: &str) -> Option<&[String]> {
        self.efforts
            .get(model)
            .filter(|l| !l.iter().any(|x| x == effort))
            .map(Vec::as_slice)
    }

    pub(super) fn unlisted(&self, model: &str) -> bool {
        self.listed.as_ref().is_some_and(|ids| !ids.contains(model))
    }
}

/// Whether the self refiner is on for the calling agent. It is off until the owner turns it on, which
/// docs/core/world.md allows once the agent's voice check has a stable score.
pub(crate) async fn self_refining(tx: &Transaction<'_>) -> Result<bool, StoreError> {
    let sql = "SELECT EXISTS (SELECT FROM world.agents
        WHERE agent_id = public.lina_current_agent() AND deleted_at IS NULL AND self_refiner)";
    Ok(tx.query_one(sql, &[]).await?.get(0))
}

pub(crate) use crate::wire::frame::EFFORTS;

#[derive(Default)]
pub struct Settings<'a> {
    pub model: Option<&'a str>,
    pub reasoning_effort: Option<&'a str>,
    pub persona: Option<&'a str>,
    pub display_name: Option<&'a str>,
    pub specialty: Option<&'a str>,
    pub timezone: Option<&'a str>,
    pub workdir: Option<&'a str>,
    pub role: Option<&'a str>,
    pub color: Option<&'a str>,
    pub mcp_servers: Option<&'a str>,
    /// `on` or `off`.
    pub self_refiner: Option<&'a str>,
}

impl<'a> Settings<'a> {
    pub fn parse(flags: &[&'a str]) -> Option<Self> {
        let mut s = Settings::default();
        for pair in flags.chunks(2) {
            let &[flag, value] = pair else { return None };
            let col = match flag {
                "--model" => &mut s.model,
                "--reasoning-effort" => &mut s.reasoning_effort,
                "--persona" => &mut s.persona,
                "--display-name" => &mut s.display_name,
                "--specialty" => &mut s.specialty,
                "--timezone" => &mut s.timezone,
                "--workdir" => &mut s.workdir,
                "--role" => &mut s.role,
                "--color" => &mut s.color,
                "--mcp-servers" => &mut s.mcp_servers,
                "--self-refiner" => &mut s.self_refiner,
                _ => return None,
            };
            *col = Some(value);
        }
        Some(s)
    }

    pub fn sets_model_or_effort(&self) -> bool {
        self.model.is_some() || self.reasoning_effort.is_some()
    }

    fn is_empty(&self) -> bool {
        let s = self;
        s.model.is_none()
            && s.reasoning_effort.is_none()
            && s.persona.is_none()
            && s.display_name.is_none()
            && s.specialty.is_none()
            && s.timezone.is_none()
            && s.workdir.is_none()
            && s.role.is_none()
            && s.color.is_none()
            && s.mcp_servers.is_none()
            && s.self_refiner.is_none()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Apply {
    Upsert,
    Existing,
}

#[derive(Debug, thiserror::Error)]
pub enum Fault {
    #[error("the display name must not be empty")]
    EmptyName,
    #[error("the color must be # and six hexadecimal digits, as #1a2b3c")]
    Color,
    #[error("pg_timezone_names does not list the time zone {0}")]
    TimeZone(String),
    #[error("the gateway does not list the model {0}")]
    Unlisted(String),
    #[error("the model {model} does not take the reasoning effort {effort}; it takes {levels}")]
    Effort {
        model: String,
        effort: String,
        levels: String,
    },
    #[error("reasoning_effort must be one of {}", EFFORTS.join(", "))]
    EffortWord,
    #[error("the self refiner is on or off")]
    SelfRefiner,
    #[error("no agent has this id")]
    Missing,
}

impl Fault {
    pub fn field(&self) -> &'static str {
        match self {
            Fault::EmptyName => "display_name",
            Fault::Color => "color",
            Fault::TimeZone(_) => "timezone",
            Fault::Unlisted(_) => "model",
            Fault::Effort { .. } | Fault::EffortWord => "reasoning_effort",
            Fault::SelfRefiner => "self_refiner",
            Fault::Missing => "agent",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SetError {
    #[error(transparent)]
    Fault(#[from] Fault),
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
}

pub(crate) async fn with_model(tx: &Transaction<'_>) -> Result<Vec<AgentId>, StoreError> {
    let sql = "SELECT id FROM world.agent_list WHERE model IS NOT NULL";
    Ok(tx
        .query(sql, &[])
        .await?
        .iter()
        .map(|row| AgentId::new(row.get::<_, String>(0)))
        .collect())
}

/// Whether the roster holds this agent. Asked in the agent's own scope, where the row of an agent is visible.
pub async fn known(store: &Store, agent: &AgentId) -> Result<bool, StoreError> {
    store
        .scoped(agent, async |tx| known_in_scope(tx, agent).await)
        .await
}

pub(crate) async fn known_in_scope(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<bool, StoreError> {
    Ok(tx.query_one(KNOWN, &[&agent.as_str()]).await?.get(0))
}

pub struct Committed {
    pub event: bool,
}

pub async fn set(
    client: &mut Client,
    agent: &str,
    s: &Settings<'_>,
    levels: &Levels,
    apply: Apply,
) -> Result<Committed, SetError> {
    if s.display_name == Some("") {
        return Err(Fault::EmptyName.into());
    }
    if s.reasoning_effort.is_some_and(|e| !EFFORTS.contains(&e)) {
        return Err(Fault::EffortWord.into());
    }
    if s.color.is_some_and(|c| {
        c.len() != 7 || !c.starts_with('#') || !c[1..].bytes().all(|b| b.is_ascii_hexdigit())
    }) {
        return Err(Fault::Color.into());
    }
    let self_refiner = match s.self_refiner {
        None => None,
        Some("on") => Some(true),
        Some("off") => Some(false),
        Some(_) => return Err(Fault::SelfRefiner.into()),
    };
    let event = !s.is_empty();
    let tx = client.transaction().await?;
    if event {
        tx.execute(crate::events::LOCK, &[]).await?;
    }
    if let Some(zone) = s.timezone {
        let sql = "SELECT EXISTS (SELECT FROM pg_timezone_names WHERE name = $1)";
        if !tx.query_one(sql, &[&zone]).await?.get::<_, bool>(0) {
            return Err(Fault::TimeZone(zone.to_owned()).into());
        }
    }
    let upsert = apply == Apply::Upsert;
    if upsert {
        let sql =
            "INSERT INTO world.agents (agent_id) VALUES ($1) ON CONFLICT (agent_id) DO NOTHING";
        tx.execute(sql, &[&agent]).await?;
    }
    let servers: Option<Vec<&str>> = s.mcp_servers.map(|n| {
        n.split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .collect()
    });
    let sql = "UPDATE world.agents SET model = coalesce($2, model), reasoning_effort = coalesce($3, reasoning_effort),
        persona = coalesce($4, persona), display_name = coalesce($5, display_name), specialty = coalesce($6, specialty),
        timezone = coalesce($7, timezone), workdir = coalesce($8, workdir), role = coalesce($9, role),
        color = coalesce($10, color), mcp_servers = coalesce($11, mcp_servers),
        self_refiner = coalesce($13, self_refiner)
        WHERE agent_id = $1 AND ($12 OR deleted_at IS NULL)";
    let changed = tx
        .execute(
            sql,
            &[
                &agent,
                &s.model,
                &s.reasoning_effort,
                &s.persona,
                &s.display_name,
                &s.specialty,
                &s.timezone,
                &s.workdir,
                &s.role,
                &s.color,
                &servers,
                &upsert,
                &self_refiner,
            ],
        )
        .await?;
    if changed == 0 {
        return Err(Fault::Missing.into());
    }
    if s.sets_model_or_effort() {
        let sql = "SELECT model, reasoning_effort FROM world.agents WHERE agent_id = $1";
        let row = tx.query_one(sql, &[&agent]).await?;
        let (model, effort): (Option<&str>, &str) = (row.get(0), row.get(1));
        if let Some(model) = model {
            levels.check(model, effort)?;
        }
    }
    if event {
        let sql = "INSERT INTO public.events (source, kind, id) VALUES ('agents', 'agents', $1)";
        tx.execute(sql, &[&agent]).await?;
    }
    tx.commit().await?;
    Ok(Committed { event })
}

pub(crate) async fn current_role(tx: &Transaction<'_>) -> Result<String, StoreError> {
    let sql = "SELECT role FROM world.agents WHERE agent_id = public.lina_current_agent()";
    Ok(tx.query_one(sql, &[]).await?.get(0))
}

pub(crate) async fn requested_model(
    tx: &Transaction<'_>,
    agent: &str,
) -> Result<Option<(String, String)>, StoreError> {
    let sql =
        "SELECT model, reasoning_effort FROM world.agent_list WHERE id = $1 AND model IS NOT NULL";
    Ok(tx
        .query_opt(sql, &[&agent])
        .await?
        .map(|r| (r.get(0), r.get(1))))
}

pub async fn list(client: &Client, levels: &Levels) -> Result<(), tokio_postgres::Error> {
    let sql = "SELECT agent_id, model, reasoning_effort, self_refiner FROM world.agents WHERE deleted_at IS NULL ORDER BY agent_id";
    for row in client.query(sql, &[]).await? {
        let (agent, model, effort): (&str, Option<&str>, &str) =
            (row.get(0), row.get(1), row.get(2));
        let mark = match model {
            Some(m) if levels.unlisted(m) => "\tnot listed by the gateway".to_owned(),
            Some(m) => levels.refusing(m, effort).map_or(String::new(), |t| {
                format!("\tnot taken by its model, which takes {}", t.join(", "))
            }),
            None => String::new(),
        };
        let refined = if row.get(3) { "\tself refiner on" } else { "" };
        println!("{agent}\t{}\t{effort}{mark}{refined}", model.unwrap_or("-"));
    }
    Ok(())
}

/// Each agent with the MCP servers on its list. Only an agent's own scope sees its row, so each is read in that scope.
pub(crate) async fn mcp_lists(
    tx: &Transaction<'_>,
) -> Result<Vec<(String, Vec<String>)>, StoreError> {
    let agents = tx
        .query("SELECT id FROM world.agent_list ORDER BY id", &[])
        .await?;
    let sql = "SELECT mcp_servers FROM world.agents WHERE agent_id = $1";
    let mut lists = Vec::new();
    for row in agents {
        let agent: String = row.get(0);
        let servers = crate::store::within(tx, &AgentId::new(&agent), async || {
            Ok(tx.query_one(sql, &[&agent]).await?.get(0))
        })
        .await?;
        lists.push((agent, servers));
    }
    Ok(lists)
}

pub(crate) async fn add_mcp_server(
    tx: &Transaction<'_>,
    agent: &AgentId,
    route: &str,
) -> Result<bool, StoreError> {
    Ok(tx
        .execute(
            "UPDATE world.agents SET mcp_servers=array_append(mcp_servers,$2)
        WHERE agent_id=$1 AND deleted_at IS NULL AND NOT EXISTS
        (SELECT FROM world.agents WHERE $2=ANY(mcp_servers))",
            &[&agent.as_str(), &route],
        )
        .await?
        == 1)
}

/// Takes a server off the agent's list. With `alone`, only if no other agent lists it; otherwise only if this one does.
pub(crate) async fn remove_mcp_server(
    tx: &Transaction<'_>,
    agent: &str,
    route: &str,
    alone: bool,
) -> Result<bool, StoreError> {
    Ok(tx
        .execute(
            "UPDATE world.agents SET mcp_servers=array_remove(mcp_servers,$2)
        WHERE agent_id=$1 AND CASE WHEN $3 THEN NOT EXISTS
        (SELECT FROM world.agents WHERE agent_id<>$1 AND $2=ANY(mcp_servers)) ELSE $2=ANY(mcp_servers) END",
            &[&agent, &route, &alone],
        )
        .await?
        == 1)
}

const SERVERS_OFF: &str =
    "SELECT jsonb_build_object('agent', agent_id, 'server', route, 'removed_at', changed_at)
    FROM world.agent_server_changes WHERE NOT listed ORDER BY agent_id, route";
/// Of an earlier list, the removals this store does not know: a store restored by hand has the servers of before.
const SERVERS_OFF_KEPT: &str =
    "SELECT to_jsonb(w) FROM jsonb_to_recordset($1) AS w(agent text, server text, removed_at timestamptz)
    WHERE NOT EXISTS (SELECT FROM world.agent_server_changes AS c
        WHERE c.agent_id = w.agent AND c.route = w.server AND c.changed_at >= w.removed_at)";
const SERVER_OFF_AGAIN: &str =
    "UPDATE world.agents AS a SET mcp_servers = array_remove(a.mcp_servers, w.server)
    FROM jsonb_to_record($1) AS w(agent text, server text, removed_at timestamptz)
    WHERE a.agent_id = w.agent AND w.server = ANY (a.mcp_servers)
        AND NOT EXISTS (SELECT FROM world.agent_server_changes AS c
            WHERE c.agent_id = w.agent AND c.route = w.server AND c.listed AND c.changed_at > w.removed_at)";
const SERVERS_MARK: &str =
    "SELECT coalesce(md5(string_agg(changed_at::text, ' ' ORDER BY agent_id, route)), '')
    FROM world.agent_server_changes";

/// The tool servers taken off an agent's list, each with the time, and those only the list `earlier` knows.
pub(crate) async fn servers_off(
    tx: &Transaction<'_>,
    earlier: Vec<Value>,
) -> Result<Vec<Value>, StoreError> {
    let mut rows = tx.query(SERVERS_OFF, &[]).await?;
    rows.extend(tx.query(SERVERS_OFF_KEPT, &[&Json(earlier)]).await?);
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// A value that differs whenever a server came onto an agent's list or left it.
pub(crate) async fn servers_mark(tx: &Transaction<'_>) -> Result<String, StoreError> {
    Ok(tx.query_one(SERVERS_MARK, &[]).await?.get(0))
}

/// Takes them off again in a restored store, except one the person put back on later. Answers how many were on.
pub(crate) async fn servers_off_again(
    tx: &Transaction<'_>,
    off: &[Value],
) -> Result<u64, StoreError> {
    let mut applied = 0;
    for one in off {
        applied += tx.execute(SERVER_OFF_AGAIN, &[&Json(one)]).await?;
    }
    Ok(applied)
}

macro_rules! allowed_mcp_agent {
    () => { "SELECT agent_id FROM world.agents WHERE agent_id=$1 AND deleted_at IS NULL AND $2=ANY(mcp_servers)" };
}
pub(crate) use allowed_mcp_agent;

pub(crate) async fn lists_mcp_server(
    tx: &Transaction<'_>,
    agent: &str,
    route: &str,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_opt(allowed_mcp_agent!(), &[&agent, &route])
        .await?
        .is_some())
}
