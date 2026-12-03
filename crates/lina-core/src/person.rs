use tokio_postgres::Client;

use crate::Error;

#[derive(Default)]
pub struct Set<'a> {
    front_agent: Option<&'a str>,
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
                "--front-agent" => set.front_agent = Some(value),
                "--name" => set.name = Some(value),
                _ => return Err(Error::Usage),
            }
        }
        Ok(set)
    }
}

pub async fn set(client: &mut Client, set: &Set<'_>) -> Result<(), Error> {
    let transaction = client.transaction().await?;
    let written = transaction
        .query_opt(
            "INSERT INTO work.person AS p (front_agent, name)
             SELECT $1, $2
             WHERE $1::text IS NULL OR EXISTS (SELECT FROM work.agents WHERE id = $1)
             ON CONFLICT (singleton) DO UPDATE SET
                 front_agent = coalesce(EXCLUDED.front_agent, p.front_agent),
                 name = coalesce(EXCLUDED.name, p.name)
             WHERE $1::text IS NULL OR EXISTS (SELECT FROM work.agents WHERE id = $1)
             RETURNING singleton",
            &[&set.front_agent, &set.name],
        )
        .await?;
    let Some(_) = written else {
        return Err(Error::NoAgent(
            set.front_agent
                .expect("no row is missing unless a front agent was named")
                .to_owned(),
        ));
    };
    transaction.commit().await?;
    Ok(())
}
