use std::collections::HashMap;

use serde_json::Value;
use tokio_postgres::Client;

use crate::Error;

/// The reasoning efforts each model takes, as the gateway's model list names them. A model the list does not name,
/// or names with no levels, is not here: its effort is taken as given.
#[derive(Default)]
pub struct Levels(HashMap<String, Vec<String>>);

impl Levels {
    /// The `reasoning_levels` of each entry of `GET /models`.
    pub fn read(listing: &Value) -> Self {
        let models = listing["data"].as_array().into_iter().flatten();
        Self(
            models
                .filter_map(|model| {
                    let id = model["id"].as_str()?;
                    let levels: Vec<String> = model["reasoning_levels"]
                        .as_array()?
                        .iter()
                        .filter_map(|level| level.as_str().map(str::to_owned))
                        .collect();
                    (!levels.is_empty()).then(|| (id.to_owned(), levels))
                })
                .collect(),
        )
    }

    /// The levels `model` takes when `effort` is not one of them.
    fn refusing(&self, model: &str, effort: &str) -> Option<&[String]> {
        self.0
            .get(model)
            .filter(|levels| !levels.iter().any(|level| level == effort))
            .map(Vec::as_slice)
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

    /// Whether the gateway's levels bear on this write.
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
        if let Some(model) = model
            && let Some(taken) = levels.refusing(model, effort)
        {
            return Err(Error::Effort {
                model: model.to_owned(),
                effort: effort.to_owned(),
                levels: taken.join(", "),
            });
        }
    }
    transaction.commit().await?;
    Ok(())
}

/// `lina-core agent list`: each agent that is not deleted, with its model and effort, and the levels its model takes
/// when it does not take the stored effort.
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
        let refused = model.and_then(|model| levels.refusing(model, effort));
        let mark = refused.map_or(String::new(), |taken| {
            format!("\tnot taken by its model, which takes {}", taken.join(", "))
        });
        println!("{agent}\t{}\t{effort}{mark}", model.unwrap_or("-"));
    }
    Ok(())
}
