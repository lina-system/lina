mod agent;
mod migrate;

use std::error::Error as _;
use std::process::ExitCode;
use std::time::Duration;
use std::{env, iter};

use tokio_postgres::{Client, Config, NoTls};

const USAGE: &str = "usage: lina-core migrate
       lina-core agent set <agent> [--model <name>] [--reasoning-effort <effort>] [--persona <text>] [--timezone <zone>]";

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("{USAGE}")]
    Usage,
    #[error("LINA_STORE_OWNER_DSN must be set to a PostgreSQL connection string")]
    OwnerDsn,
    #[error("could not connect to the store")]
    Connect,
    #[error("pg_timezone_names does not list the time zone {0}")]
    TimeZone(String),
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
}

async fn owner_client() -> Result<Client, Error> {
    let dsn = env::var("LINA_STORE_OWNER_DSN").map_err(|_| Error::OwnerDsn)?;
    let mut config: Config = dsn.trim().parse().map_err(|_| Error::OwnerDsn)?;
    let (client, connection) = config
        .connect_timeout(Duration::from_secs(10))
        .connect(NoTls)
        .await
        .map_err(|_| Error::Connect)?;
    tokio::spawn(connection);
    Ok(client)
}

async fn run(args: &[&str]) -> Result<(), Error> {
    match args {
        ["migrate"] => Ok(migrate::run(&mut owner_client().await?).await?),
        ["agent", "set", id, flags @ ..] => {
            let settings = agent::Settings::parse(flags)?;
            agent::set(&mut owner_client().await?, id, &settings).await
        }
        _ => Err(Error::Usage),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Option<Vec<String>> = env::args_os()
        .skip(1)
        .map(|arg| arg.into_string().ok())
        .collect();
    let result = match args {
        Some(args) => run(&args.iter().map(String::as_str).collect::<Vec<_>>()).await,
        None => Err(Error::Usage),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // tokio-postgres keeps the server's message in the source, not in its own text.
            let message = iter::successors(error.source(), |&cause| cause.source())
                .fold(error.to_string(), |message, cause| {
                    format!("{message}: {cause}")
                });
            eprintln!("lina-core: {message}");
            ExitCode::FAILURE
        }
    }
}
