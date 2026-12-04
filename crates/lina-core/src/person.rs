use tokio_postgres::Client;

use crate::Error;

#[derive(Default)]
pub struct Set<'a> {
    lina_agent: Option<&'a str>,
    watch_agent: Option<&'a str>,
    name: Option<&'a str>,
}

impl<'a> Set<'a> {
    pub fn parse(flags: &[&'a str]) -> Result<Self, Error> {
        let mut set = Set::default();
        if flags.is_empty() {
            return Err(Error::Usage);
        }
        for pair in flags.chunks(2) {
            let &[flag, value] = pair else {
                return Err(Error::Usage);
            };
            if value.is_empty() {
                return Err(Error::Usage);
            }
            match flag {
                "--lina-agent" => set.lina_agent = Some(value),
                "--watch-agent" => set.watch_agent = Some(value),
                "--name" => set.name = Some(value),
                _ => return Err(Error::Usage),
            }
        }
        Ok(set)
    }
}

pub async fn set(client: &mut Client, set: &Set<'_>) -> Result<(), Error> {
    let transaction = client.transaction().await?;
    for id in [set.lina_agent, set.watch_agent].into_iter().flatten() {
        let served: bool = transaction
            .query_one(
                "SELECT EXISTS (SELECT FROM work.agents WHERE id = $1 AND model IS NOT NULL)",
                &[&id],
            )
            .await?
            .get(0);
        if !served {
            return Err(Error::NoAgent(id.to_owned()));
        }
    }
    transaction
        .execute(
            "INSERT INTO work.person AS p (lina_agent, watch_agent, name) VALUES ($1, $2, $3)
             ON CONFLICT (singleton) DO UPDATE SET
                 lina_agent = coalesce(EXCLUDED.lina_agent, p.lina_agent),
                 watch_agent = coalesce(EXCLUDED.watch_agent, p.watch_agent),
                 name = coalesce(EXCLUDED.name, p.name)",
            &[&set.lina_agent, &set.watch_agent, &set.name],
        )
        .await?;
    transaction.commit().await?;
    Ok(())
}
