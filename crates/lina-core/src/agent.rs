use std::collections::{HashMap, HashSet};

use serde_json::Value;
use tokio_postgres::Client;

use crate::Error;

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

/// The columns `agent set` was given; a column not given keeps its stored value, or the table's default.
#[derive(Default)]
pub struct Settings<'a> {
    model: Option<&'a str>,
    reasoning_effort: Option<&'a str>,
    persona: Option<&'a str>,
    display_name: Option<&'a str>,
    specialty: Option<&'a str>,
    timezone: Option<&'a str>,
    workdir: Option<&'a str>,
    role: Option<&'a str>,
}

impl<'a> Settings<'a> {
    pub fn parse(flags: &[&'a str]) -> Result<Self, Error> {
        let mut settings = Settings::default();
        for pair in flags.chunks(2) {
            let &[flag, value] = pair else {
                return Err(Error::Usage);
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
                _ => return Err(Error::Usage),
            };
            *column = Some(value);
        }
        Ok(settings)
    }

    /// Whether the gateway's model list bears on this write.
    pub fn sets_model_or_effort(&self) -> bool {
        self.model.is_some() || self.reasoning_effort.is_some()
    }
}

pub async fn set(
    client: &mut Client,
    agent: &str,
    settings: &Settings<'_>,
    levels: &Levels,
) -> Result<(), Error> {
    let transaction = client.transaction().await?;
    if let Some(zone) = settings.timezone {
        let known: bool = transaction
            .query_one(
                "SELECT EXISTS (SELECT FROM pg_timezone_names WHERE name = $1)",
                &[&zone],
            )
            .await?
            .get(0);
        if !known {
            return Err(Error::TimeZone(zone.to_owned()));
        }
    }
    transaction
        .execute(
            "INSERT INTO memory.agents (agent_id) VALUES ($1) ON CONFLICT (agent_id) DO NOTHING",
            &[&agent],
        )
        .await?;
    transaction
        .execute(
            "UPDATE memory.agents SET model = coalesce($2, model),
                 reasoning_effort = coalesce($3, reasoning_effort),
                 persona = coalesce($4, persona),
                 display_name = coalesce($5, display_name),
                 specialty = coalesce($6, specialty),
                 timezone = coalesce($7, timezone),
                 workdir = coalesce($8, workdir),
                 role = coalesce($9, role)
             WHERE agent_id = $1",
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
            ],
        )
        .await?;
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
                return Err(Error::Unlisted(model.to_owned()));
            }
            if let Some(taken) = levels.refusing(model, effort) {
                return Err(Error::Effort {
                    model: model.to_owned(),
                    effort: effort.to_owned(),
                    levels: taken.join(", "),
                });
            }
        }
    }
    transaction.commit().await?;
    Ok(())
}

/// `lina-core agent list`: each agent that is not deleted, with its model and effort. A fourth field marks a model the
/// gateway does not list, or the levels its model takes when it does not take the stored effort.
pub async fn list(client: &Client, levels: &Levels) -> Result<(), Error> {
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
