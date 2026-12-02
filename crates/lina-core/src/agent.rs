use tokio_postgres::Client;

use crate::Error;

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
}

pub async fn set(client: &mut Client, agent: &str, settings: &Settings<'_>) -> Result<(), Error> {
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
    transaction.commit().await?;
    Ok(())
}
