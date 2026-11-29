mod search;

use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::process::ExitCode;
use std::time::Duration;

use postgres::{Client, Config, NoTls, Transaction};
use search::{Request, patterns, search, search_full};

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("invalid request JSON")]
    Input,
    #[error("LINA_STORE_DSN must specify a lina_app connection")]
    Dsn,
    #[error("could not connect to the store")]
    Connect,
    #[error("store read failed")]
    Read,
    #[error("could not write response JSON")]
    Output,
}

fn connect() -> Result<Client, Error> {
    let dsn = env::var("LINA_STORE_DSN").map_err(|_| Error::Dsn)?;
    let mut config: Config = dsn.trim().parse().map_err(|_| Error::Dsn)?;
    if config.get_user() != Some("lina_app") {
        return Err(Error::Dsn);
    }
    config
        .connect_timeout(Duration::from_secs(10))
        .connect(NoTls)
        .map_err(|_| Error::Connect)
}

fn run_request<T>(
    connection: &mut Option<Client>,
    request: &Request,
    query: impl FnOnce(&mut Transaction<'_>, &Request, &[String]) -> Result<Vec<T>, postgres::Error>,
) -> Result<Vec<T>, Error> {
    let patterns = patterns(&request.query);
    if patterns.is_empty()
        || request.sources.is_empty()
        || request.authors.as_ref().is_some_and(Vec::is_empty)
    {
        return Ok(Vec::new());
    }

    let client = match connection {
        Some(client) => client,
        slot @ None => slot.insert(connect()?),
    };
    let mut transaction = client.transaction().map_err(|_| Error::Read)?;
    transaction
        .batch_execute("SET TRANSACTION READ ONLY")
        .map_err(|_| Error::Read)?;
    transaction
        .query_one(
            "SELECT set_config('lina.agent_id', $1, true)",
            &[&request.agent_id],
        )
        .map_err(|_| Error::Read)?;
    let rows = query(&mut transaction, request, &patterns).map_err(|_| Error::Read)?;
    transaction.commit().map_err(|_| Error::Read)?;
    Ok(rows)
}

fn write_response(output: &mut impl Write, value: &impl serde::Serialize) -> Result<(), Error> {
    serde_json::to_writer(&mut *output, value).map_err(|_| Error::Output)?;
    output.write_all(b"\n").map_err(|_| Error::Output)?;
    output.flush().map_err(|_| Error::Output)
}

fn write_full_response(output: &mut impl Write, rows: &[String]) -> io::Result<()> {
    // PostgreSQL supplies each row as a JSON array with embedded line breaks escaped.
    output.write_all(b"[")?;
    for (index, row) in rows.iter().enumerate() {
        if index != 0 {
            output.write_all(b",")?;
        }
        output.write_all(row.as_bytes())?;
    }
    output.write_all(b"]\n")?;
    output.flush()
}

fn run() -> Result<(), Error> {
    let input = BufReader::new(io::stdin().lock());
    let mut connection = None;
    if env::args_os().nth(1).is_some_and(|arg| arg == "serve") {
        let mut output = io::stdout().lock();
        for line in input.lines() {
            let line = line.map_err(|_| Error::Input)?;
            let request = serde_json::from_str(&line).map_err(|_| Error::Input)?;
            let rows = run_request(&mut connection, &request, search_full)?;
            write_full_response(&mut output, &rows).map_err(|_| Error::Output)?;
        }
        return Ok(());
    }

    let requests: Vec<Request> = serde_json::from_reader(input).map_err(|_| Error::Input)?;
    let mut results = Vec::with_capacity(requests.len());
    for request in &requests {
        results.push(run_request(&mut connection, request, search)?);
    }
    write_response(&mut io::stdout().lock(), &results)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("lina-store-reader: {error}");
            ExitCode::FAILURE
        }
    }
}
