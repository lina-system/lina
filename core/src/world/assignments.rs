//! Who leads, who keeps the person's to-dos and who watches progress, with the person's own time zone (lina#1634).
//!
//! Each is a value of its own in `world.person`, so changing one leaves the others as they read before. None of them
//! grants access, moves a goal, releases a hold or answers a card.

use tokio_postgres::Transaction;

use super::agent::Levels;
use crate::events;

/// The model of an agent the core serves; an agent without one takes no work.
const MODEL: &str = "SELECT model FROM world.agent_list WHERE id = $1 AND model IS NOT NULL";
const ZONE_KNOWN: &str = "SELECT EXISTS (SELECT FROM pg_timezone_names WHERE name = $1)";
const PERSON: &str = "INSERT INTO world.person (singleton) VALUES (true) ON CONFLICT DO NOTHING";
/// The first change of lead saves what was read from the earlier one: its time zone, and the defaults nobody chose.
const SAVE: &str = "UPDATE world.person AS p SET
        first_lead = CASE WHEN $1::text <> p.lina_agent THEN coalesce(p.first_lead, p.lina_agent) ELSE p.first_lead END,
        timezone = coalesce($6::text, p.timezone, CASE WHEN $1::text <> p.lina_agent
            THEN (SELECT a.timezone FROM world.agents AS a WHERE a.agent_id = p.lina_agent) END),
        lina_agent = coalesce($1::text, p.lina_agent),
        todo_agent = CASE WHEN $2 THEN $3::text ELSE p.todo_agent END,
        watch_agent = CASE WHEN $4 THEN $5::text ELSE p.watch_agent END,
        name = coalesce($7::text, p.name)";
const EVENT: &str =
    "INSERT INTO public.events (source, kind, id) VALUES ('agents', 'responsibilities', $1)";

/// What to change; a field left `None` keeps its saved value.
#[derive(Default)]
pub struct Change<'a> {
    pub lead: Option<&'a str>,
    /// `Some(None)` takes the person's choice back.
    pub todo_agent: Option<Option<&'a str>>,
    /// `Some(None)` leaves nobody watching.
    pub watch_agent: Option<Option<&'a str>>,
    pub timezone: Option<&'a str>,
    pub name: Option<&'a str>,
}

impl<'a> Change<'a> {
    pub fn agents(&self) -> impl Iterator<Item = &'a str> {
        [
            self.lead,
            self.todo_agent.flatten(),
            self.watch_agent.flatten(),
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Fault {
    #[error("no served agent has the id {0}")]
    NotActive(String),
    #[error("the gateway does not list {model}, the model of {agent}")]
    Unreachable { agent: String, model: String },
    #[error("pg_timezone_names does not list the time zone {0}")]
    TimeZone(String),
}

#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error(transparent)]
    Fault(#[from] Fault),
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
}

/// Saves `change` in the caller's owner transaction, so it commits or rolls back with whatever else the caller writes.
/// Each agent it names must be served, on a model `levels` lists.
pub async fn save(
    tx: &Transaction<'_>,
    change: &Change<'_>,
    levels: &Levels,
) -> Result<(), SaveError> {
    tx.execute(events::LOCK, &[]).await?;
    for agent in change.agents() {
        let row = tx.query_opt(MODEL, &[&agent]).await?;
        let model: String = row
            .ok_or_else(|| Fault::NotActive(agent.to_owned()))?
            .get(0);
        if levels.unlisted(&model) {
            return Err(Fault::Unreachable {
                agent: agent.to_owned(),
                model,
            }
            .into());
        }
    }
    if let Some(zone) = change.timezone
        && !tx.query_one(ZONE_KNOWN, &[&zone]).await?.get::<_, bool>(0)
    {
        return Err(Fault::TimeZone(zone.to_owned()).into());
    }
    tx.execute(PERSON, &[]).await?;
    tx.execute(
        SAVE,
        &[
            &change.lead,
            &change.todo_agent.is_some(),
            &change.todo_agent.flatten(),
            &change.watch_agent.is_some(),
            &change.watch_agent.flatten(),
            &change.timezone,
            &change.name,
        ],
    )
    .await?;
    tx.execute(EVENT, &[&crate::day::OWNER_PERSON]).await?;
    Ok(())
}
