use std::collections::{HashMap, HashSet};

use serde_json::Value;
use tokio_postgres::Client;

/// The gateway's `GET /models`, when it could be read, and the reasoning efforts each listed model names.
/// `listed` is `None` when the list could not be read, so nothing is refused for being unlisted and every effort is
/// taken. A model the list names with no levels takes any effort.
#[derive(Default)]
pub struct Levels {
    listed: Option<HashSet<String>>,
    efforts: HashMap<String, Vec<String>>,
}

impl Levels {
    /// The ids and `reasoning_levels` of each entry of a list that was read.
    pub fn read(listing: &Value) -> Self {
        let mut listed = HashSet::new();
        let mut efforts = HashMap::new();
        for model in listing["data"].as_array().into_iter().flatten() {
            let Some(id) = model["id"].as_str() else {
                continue;
            };
            listed.insert(id.to_owned());
            let levels: Vec<String> = model["reasoning_levels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|level| level.as_str().map(str::to_owned))
                .collect();
            if !levels.is_empty() {
                efforts.insert(id.to_owned(), levels);
            }
        }
        Self {
            listed: Some(listed),
            efforts,
        }
    }

    /// The levels `model` takes when `effort` is not one of them.
    fn refusing(&self, model: &str, effort: &str) -> Option<&[String]> {
        self.efforts
            .get(model)
            .filter(|levels| !levels.iter().any(|level| level == effort))
            .map(Vec::as_slice)
    }

    fn unlisted(&self, model: &str) -> bool {
        self.listed.as_ref().is_some_and(|ids| !ids.contains(model))
    }
}

/// The columns a write was given; a column not given keeps its stored value, or the table's default.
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
    /// Names in mcp.json, separated by commas; empty for none.
    pub mcp_servers: Option<&'a str>,
}

impl<'a> Settings<'a> {
    /// The settings of `agent set`'s flags; None when a flag is unknown or has no value.
    pub fn parse(flags: &[&'a str]) -> Option<Self> {
        let mut settings = Settings::default();
        for pair in flags.chunks(2) {
            let &[flag, value] = pair else {
                return None;
            };
            let column = match flag {
                "--model" => &mut settings.model,
                "--reasoning-effort" => &mut settings.reasoning_effort,
                "--persona" => &mut settings.persona,
                "--display-name" => &mut settings.display_name,
                "--specialty" => &mut settings.specialty,
                "--timezone" => &mut settings.timezone,
                "--workdir" => &mut settings.workdir,
                "--role" => &mut settings.role,
                "--color" => &mut settings.color,
                "--mcp-servers" => &mut settings.mcp_servers,
                _ => return None,
            };
            *column = Some(value);
        }
        Some(settings)
    }

    /// Whether the gateway's model list bears on this write.
    pub fn sets_model_or_effort(&self) -> bool {
        self.model.is_some() || self.reasoning_effort.is_some()
    }

    fn is_empty(&self) -> bool {
        let Self {
            model,
            reasoning_effort,
            persona,
            display_name,
            specialty,
            timezone,
            workdir,
            role,
            color,
            mcp_servers,
        } = self;
        [
            model,
            reasoning_effort,
            persona,
            display_name,
            specialty,
            timezone,
            workdir,
            role,
            color,
            mcp_servers,
        ]
        .iter()
        .all(|column| column.is_none())
    }
}

/// What a write does when the agent has no row.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Apply {
    /// Adds the row, as `agent set` does.
    Upsert,
    /// Changes a row that exists and is not deleted, and refuses with [`Fault::Missing`] otherwise.
    Existing,
}

/// A value a write refuses, as `agent set` and `PATCH /agents/{agent}` both name it.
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
    #[error("reasoning_effort must be one of none, minimal, low, medium, high, xhigh, max")]
    EffortWord,
    #[error("no agent has this id")]
    Missing,
}

impl Fault {
    /// The name the route's body gives the value this refuses.
    pub fn field(&self) -> &'static str {
        match self {
            Fault::EmptyName => "display_name",
            Fault::Color => "color",
            Fault::TimeZone(_) => "timezone",
            Fault::Unlisted(_) => "model",
            Fault::Effort { .. } | Fault::EffortWord => "reasoning_effort",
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

fn is_color(color: &str) -> bool {
    color.len() == 7
        && color.starts_with('#')
        && color[1..].bytes().all(|digit| digit.is_ascii_hexdigit())
}

const EVENT: &str = "INSERT INTO memory.events (source, kind, id) VALUES ('agents', 'agents', $1)";

/// A committed write. `event` means an `agents` event was appended.
pub struct Committed {
    pub event: bool,
}

/// Checks and writes `settings` in one transaction that a fault rolls back.
pub async fn set(
    client: &mut Client,
    agent: &str,
    settings: &Settings<'_>,
    levels: &Levels,
    apply: Apply,
) -> Result<Committed, SetError> {
    if settings.display_name == Some("") {
        return Err(Fault::EmptyName.into());
    }
    if settings.reasoning_effort.is_some_and(|effort| {
        !matches!(
            effort,
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
        )
    }) {
        return Err(Fault::EffortWord.into());
    }
    if settings.color.is_some_and(|color| !is_color(color)) {
        return Err(Fault::Color.into());
    }
    let event = !settings.is_empty();
    let transaction = client.transaction().await?;
    if event {
        transaction.execute(crate::events::LOCK, &[]).await?;
    }
    if let Some(zone) = settings.timezone {
        let known: bool = transaction
            .query_one(
                "SELECT EXISTS (SELECT FROM pg_timezone_names WHERE name = $1)",
                &[&zone],
            )
            .await?
            .get(0);
        if !known {
            return Err(Fault::TimeZone(zone.to_owned()).into());
        }
    }
    let upsert = apply == Apply::Upsert;
    if upsert {
        transaction
            .execute(
                "INSERT INTO memory.agents (agent_id) VALUES ($1) ON CONFLICT (agent_id) DO NOTHING",
                &[&agent],
            )
            .await?;
    }
    let servers: Option<Vec<&str>> = settings.mcp_servers.map(|names| {
        names
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect()
    });
    let changed = transaction
        .execute(
            "UPDATE memory.agents SET model = coalesce($2, model),
                 reasoning_effort = coalesce($3, reasoning_effort),
                 persona = coalesce($4, persona),
                 display_name = coalesce($5, display_name),
                 specialty = coalesce($6, specialty),
                 timezone = coalesce($7, timezone),
                 workdir = coalesce($8, workdir),
                 role = coalesce($9, role),
                 color = coalesce($10, color),
                 mcp_servers = coalesce($11, mcp_servers)
             WHERE agent_id = $1 AND ($12 OR deleted_at IS NULL)",
            &[
                &agent,
                &settings.model,
                &settings.reasoning_effort,
                &settings.persona,
                &settings.display_name,
                &settings.specialty,
                &settings.timezone,
                &settings.workdir,
                &settings.role,
                &settings.color,
                &servers,
                &upsert,
            ],
        )
        .await?;
    if changed == 0 {
        return Err(Fault::Missing.into());
    }
    if settings.sets_model_or_effort() {
        let row = transaction
            .query_one(
                "SELECT model, reasoning_effort FROM memory.agents WHERE agent_id = $1",
                &[&agent],
            )
            .await?;
        let (model, effort): (Option<&str>, &str) = (row.get(0), row.get(1));
        if let Some(model) = model {
            if levels.unlisted(model) {
                return Err(Fault::Unlisted(model.to_owned()).into());
            }
            if let Some(taken) = levels.refusing(model, effort) {
                return Err(Fault::Effort {
                    model: model.to_owned(),
                    effort: effort.to_owned(),
                    levels: taken.join(", "),
                }
                .into());
            }
        }
    }
    if event {
        transaction.execute(EVENT, &[&agent]).await?;
    }
    transaction.commit().await?;
    Ok(Committed { event })
}

/// `lina-core agent list`: each agent that is not deleted, with its model and effort. A fourth field marks a model the
/// gateway does not list, or the levels its model takes when it does not take the stored effort.
pub async fn list(client: &Client, levels: &Levels) -> Result<(), tokio_postgres::Error> {
    let rows = client
        .query(
            "SELECT agent_id, model, reasoning_effort FROM memory.agents
             WHERE deleted_at IS NULL ORDER BY agent_id",
            &[],
        )
        .await?;
    for row in rows {
        let (agent, model, effort): (&str, Option<&str>, &str) =
            (row.get(0), row.get(1), row.get(2));
        let mark = if model.is_some_and(|model| levels.unlisted(model)) {
            "\tnot listed by the gateway".to_owned()
        } else {
            model
                .and_then(|model| levels.refusing(model, effort))
                .map_or(String::new(), |taken| {
                    format!("\tnot taken by its model, which takes {}", taken.join(", "))
                })
        };
        println!("{agent}\t{}\t{effort}{mark}", model.unwrap_or("-"));
    }
    Ok(())
}
