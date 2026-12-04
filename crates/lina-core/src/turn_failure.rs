//! `lina-core turn failure <turn-id>`: a failed turn's cause and its own text, which no client is told (lina#1720).

use tokio_postgres::Client;
use uuid::Uuid;

use crate::Error;

const FAILURE: &str = "SELECT coalesce(cause, 'unknown'), coalesce(error, '') FROM memory.turns
    WHERE turn_id = $1 AND state = 'failed'";

pub async fn print(client: &Client, id: &str) -> Result<(), Error> {
    let missing = || Error::NoFailedTurn(id.to_owned());
    let turn = Uuid::parse_str(id).map_err(|_| missing())?;
    let row = client
        .query_opt(FAILURE, &[&turn])
        .await?
        .ok_or_else(missing)?;
    println!("{}: {}", row.get::<_, &str>(0), row.get::<_, &str>(1));
    Ok(())
}
