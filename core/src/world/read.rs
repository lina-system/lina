//! Reads of the agents and the person (docs/core/world.md). `goals` and `talk` read `world.agents`,
//! `world.agent_list` and `world.person` only through here; `memory` gets these facts from its callers. No read needs a
//! running simulation.
//!
//! Each function reads in the caller's transaction and scope. `world.agents` has row-level security, so an agent's
//! settings are visible only in its own scope; `world.agent_list` shows every agent in any scope. A statement that
//! needs these rows in its own snapshot takes one of the SQL fragments below instead of a second read.

use futures_util::future::BoxFuture;
use serde::Serialize;
use tokio_postgres::Row;

use crate::store::{AgentId, StoreError, Transaction};

/// The zone the turns of a row of `world.agents` are told the time in: the person's own once it is saved, so that a new
/// lead goes on with the person's days (lina#1634), else the agent's.
macro_rules! turn_zone {
    () => {
        "coalesce((SELECT person.timezone FROM world.person), agents.timezone)"
    };
}

const CONFIGURED: &str = concat!(
    "SELECT model, reasoning_effort, persona, ",
    turn_zone!(),
    " AS timezone, timezone AS own_timezone, display_name, specialty, workdir, context_window
     FROM world.agents WHERE agent_id = $1 AND model IS NOT NULL AND deleted_at IS NULL"
);
const TIMEZONE: &str = "SELECT timezone FROM world.agents WHERE agent_id = $1";
pub(super) const IS_SERVED: &str =
    "SELECT EXISTS (SELECT FROM world.agent_list WHERE id = $1 AND model IS NOT NULL)";
pub(super) const SERVED: &str =
    "SELECT id, name FROM world.agent_list WHERE model IS NOT NULL ORDER BY id";
const AGENTS: &str = "SELECT id, name, specialty, last_message_at, model, reasoning_effort, color FROM world.agent_list ORDER BY id";
const PERSON: &str =
    "SELECT lina_agent, watch_agent, name, todo_agent, first_lead, timezone FROM world.person";

/// Joins the settings of the agent `$agent` names, as `agents`. Only that agent's own scope sees the row.
macro_rules! join_settings {
    ($agent:literal) => {
        concat!("JOIN world.agents ON agents.agent_id = ", $agent)
    };
}
/// Joins the listed agent `$agent` names, as `a`; its columns are null when no such agent is listed.
macro_rules! join_listed {
    ($agent:literal) => {
        concat!("LEFT JOIN world.agent_list a ON a.id = ", $agent)
    };
}
/// Whether the agent `$agent` names watches every goal for the person.
macro_rules! watches {
    ($agent:literal) => {
        concat!(
            "EXISTS (SELECT FROM world.person WHERE watch_agent = ",
            $agent,
            ")"
        )
    };
}
macro_rules! person_name {
    () => {
        "(SELECT name FROM world.person)"
    };
}
pub(crate) use {join_listed, join_settings, person_name, turn_zone, watches};

#[derive(Debug, Serialize)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub specialty: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_message_at: Option<f64>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub color: Option<String>,
}

#[derive(Debug, Default)]
pub struct Person {
    /// The lead: who answers what names no agent.
    pub lina_agent: Option<String>,
    pub watch_agent: Option<String>,
    pub name: Option<String>,
    /// The agent the person chose for their to-dos.
    pub todo_agent: Option<String>,
    /// The lead before the first change of lead.
    pub first_lead: Option<String>,
    /// The person's own time zone; their lead's while unset.
    pub timezone: Option<String>,
}

impl Person {
    /// The agent that keeps what is the person's when nobody is named: the one they chose, else the first lead, so a
    /// new lead takes none of it over (lina#1634).
    pub fn keeper(&self) -> Option<&str> {
        self.todo_agent
            .as_deref()
            .or(self.first_lead.as_deref())
            .or(self.lina_agent.as_deref())
    }
}

/// The settings a served agent works with, its persona included; `None` when the core does not serve it. `timezone` is
/// the zone its turns are told the time in and `own_timezone` its own setting, which dates the rules in its prompt as
/// [`timezone`] does for the check whether that prompt is still fresh.
pub async fn agent(tx: &Transaction<'_>, agent: &AgentId) -> Result<Option<Row>, StoreError> {
    Ok(tx.query_opt(CONFIGURED, &[&agent.as_str()]).await?)
}

/// [`agent`] for a caller that already knows the core serves it; a missing row is a store error.
pub(crate) async fn required_agent(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Row, StoreError> {
    Ok(tx.query_one(CONFIGURED, &[&agent.as_str()]).await?)
}

/// The agent's time zone, also of an agent without a model or a deleted one; `None` outside the agent's scope.
pub async fn timezone(tx: &Transaction<'_>, agent: &AgentId) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_opt(TIMEZONE, &[&agent.as_str()])
        .await?
        .map(|r| r.get(0)))
}

pub async fn agent_served(tx: &Transaction<'_>, agent: &AgentId) -> Result<bool, StoreError> {
    Ok(tx.query_one(IS_SERVED, &[&agent.as_str()]).await?.get(0))
}

/// The id and name of each agent the core serves, in id order. Boxed so that a caller can hand this function to
/// `memory`, which has no arrow to `world` (`memory::refine::ReadServed`).
pub fn served<'a>(
    tx: &'a Transaction<'a>,
) -> BoxFuture<'a, Result<Vec<(AgentId, String)>, StoreError>> {
    Box::pin(async move {
        Ok(tx
            .query(SERVED, &[])
            .await?
            .iter()
            .map(|r| (AgentId::new(r.get::<_, String>(0)), r.get(1)))
            .collect())
    })
}

pub async fn agents(tx: &Transaction<'_>) -> Result<Vec<Agent>, StoreError> {
    Ok(tx
        .query(AGENTS, &[])
        .await?
        .iter()
        .map(|r| Agent {
            id: r.get(0),
            name: r.get(1),
            specialty: r.get(2),
            last_message_at: r.get(3),
            model: r.get(4),
            reasoning_effort: r.get(5),
            color: r.get(6),
        })
        .collect())
}

pub async fn person(tx: &Transaction<'_>) -> Result<Person, StoreError> {
    Ok(tx
        .query_opt(PERSON, &[])
        .await?
        .map_or_else(Person::default, |r| Person {
            lina_agent: r.get(0),
            watch_agent: r.get(1),
            name: r.get(2),
            todo_agent: r.get(3),
            first_lead: r.get(4),
            timezone: r.get(5),
        }))
}
