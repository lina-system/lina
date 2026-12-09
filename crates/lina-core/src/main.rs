mod data_lines;
mod data_report;
mod keep;
mod machine_invite;
mod migrate;
mod person;
mod read_back;
mod roster;
mod routine_set;
mod secrets_check;
mod storage_backup;
mod storage_check;
mod turn_failure;

use std::error::Error as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use std::{env, iter};

use deadpool_postgres::ClientWrapper;
use lina_core::agent;
use lina_core::forge::Git;
use lina_core::large_files::{Address, LargeFiles};
use lina_core::model::Magpie;
use lina_core::routine::RoutineError;
use lina_core::serve::{Core, Origin, Owner};
use lina_core::store::{CoreLock, OwnerStore, Store, StoreError};
use lina_core::voice::{self, VoiceError};
use lina_core::work::secrets::{Account, Op, Secret, SecretsError, Vault};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio_postgres::{Client, Config, NoTls};

const USAGE: &str = "usage: lina-core --version
       lina-core migrate
       lina-core agent list
       lina-core agent set <agent> [--model <name>] [--reasoning-effort <effort>] [--persona <text>]
                               [--display-name <text>] [--specialty <text>] [--timezone <zone>]
                               [--workdir <absolute path>] [--role <role>] [--color <#rrggbb>]
                               [--mcp-servers <name,name>]
       lina-core data lines
       lina-core data read-back --engine <lina-engine>
       lina-core data report <file> [--before <report>]
       lina-core keep <spool file>
       lina-core keep channels <export file>
       lina-core keep channels leave-out <channel> <account> <room>
       lina-core keep channels pass <channel> <machine> <at> <messages>
       lina-core keep channels failed <channel> <machine> <at> <code>
       lina-core keep channels held <channel> <machine>
       lina-core keep channels lift <channel> <machine>
       lina-core person set [--lina-agent <id>] [--watch-agent <id>] [--name <text>]
       lina-core routine set <agent> <name> [--cron <expr>] [--zone <zone>] [--prompt <text>]
                                             [--state on|off]
       lina-core roster answer <pair> same|different|later
       lina-core roster split <channel> <account>
       lina-core machine invite <name> --keeper <agent> --core <url>
       lina-core secrets check --secrets <vault>
       lina-core turn failure <turn-id>
       lina-core serve --listen <addr> --engine <lina-engine> [--cors-origin <origin>]
                       [--forge <git url with {repo}>] [--goal-driver on|off] [--hold <seconds>] [--large-files <S3 endpoint url>/<bucket>]
                       [--large-files-app <url>/<bucket>] [--large-files-region <name>] [--lease <seconds>]
                       [--owner-agents <a,b>]
                       [--owner-devices <a,b>] [--owner-login <login>]
                       [--secrets <vault>] [--spool <spool file>] [--tailscale <command>]
                       [--ticket-life <seconds>] [--tool-limit <seconds>]
       lina-core storage backup <folder> --forge <git url with {repo}> [--keep <days>]
       lina-core storage check --forge <git url with {repo}> [--large-files <S3 endpoint url>/<bucket>]
                               [--large-files-region <name>] [--snapshot <name>]
       lina-core voice check --engine <lina-engine> [--transcripts] [--secrets <vault>] <set folder> <output folder> [--all-tools on|off]";

const DEFAULT_MAGPIE_BASE_URL: &str = "http://127.0.0.1:3425/v1";
const POOL_SIZE: usize = 8;
const OWNER_POOL_SIZE: usize = 2;
const DEFAULT_HOLD: Duration = Duration::from_secs(1800);
const DEFAULT_LARGE_FILES_REGION: &str = "us-east-1";
const DEFAULT_LEASE: Duration = Duration::from_secs(90);
const DEFAULT_TICKET_LIFE: Duration = Duration::from_secs(30);
const DEFAULT_TOOL_LIMIT: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("{USAGE}")]
    Usage,
    #[error("LINA_STORE_OWNER_DSN must be set to a PostgreSQL connection string")]
    OwnerDsn,
    #[error("could not connect to the store")]
    Connect,
    #[error("no agent has the id {0}")]
    NoAgent(String),
    #[error("no failed turn has the id {0}")]
    NoFailedTurn(String),
    #[error("{0} must be set")]
    Unset(&'static str),
    #[error("{0}")]
    Model(String),
    #[error(
        "migration {0} is numbered below {1}, the highest this store has applied; renumber it above every migration on dev"
    )]
    MigrationBelow(&'static str, String),
    #[error("{0}")]
    Storage(String),
    #[error("the spool line at byte {offset} breaks a rule: {rule}")]
    Spool { offset: u64, rule: &'static str },
    #[error("line {line} of the export breaks a rule: {rule}")]
    Export { line: usize, rule: &'static str },
    #[error("no stored room {room} is read through the account {account} of channel {channel}")]
    NoRoom {
        channel: String,
        account: String,
        room: String,
    },
    #[error("{0}")]
    Pass(String),
    #[error("no open linking to-do holds the pair {0}")]
    NoPair(i32),
    #[error(
        "the pair {0} would put two accounts answered as different people under one person; answer it different or later"
    )]
    Apart(i32),
    #[error("the account {account} of channel {channel} is linked to no person")]
    NoLink { channel: String, account: String },
    #[error("the check found rows or pointers with nothing behind them")]
    CheckFound,
    #[error(transparent)]
    Agent(#[from] agent::SetError),
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Routine(#[from] RoutineError),
    #[error(transparent)]
    Secrets(#[from] SecretsError),
    #[error(transparent)]
    Voice(#[from] VoiceError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

fn owner_config() -> Result<Config, Error> {
    let dsn = env::var("LINA_STORE_OWNER_DSN").map_err(|_| Error::OwnerDsn)?;
    let mut config: Config = dsn.trim().parse().map_err(|_| Error::OwnerDsn)?;
    config.connect_timeout(Duration::from_secs(10));
    Ok(config)
}

async fn owner_client() -> Result<Client, Error> {
    let (client, connection) = owner_config()?
        .connect(NoTls)
        .await
        .map_err(|_| Error::Connect)?;
    tokio::spawn(connection);
    Ok(client)
}

/// The owner's connection as the work functions take it, whose transactions are deadpool's.
async fn owner_store() -> Result<ClientWrapper, Error> {
    let (client, connection) = owner_config()?
        .connect(NoTls)
        .await
        .map_err(|_| Error::Connect)?;
    let task = tokio::spawn(async {
        let _ = connection.await;
    });
    Ok(ClientWrapper::new(client, task))
}

fn required(name: &'static str) -> Result<String, Error> {
    env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or(Error::Unset(name))
}

fn magpie() -> Result<Magpie, Error> {
    let key = required("MAGPIE_API_KEY")?;
    let base_url =
        env::var("MAGPIE_BASE_URL").unwrap_or_else(|_| DEFAULT_MAGPIE_BASE_URL.to_owned());
    let magpie =
        Magpie::new(&base_url, &key).map_err(|error| Error::Model(error.into_message()))?;
    Ok(match env::var("LINA_EMBEDDING_MODEL") {
        Ok(model) => magpie.with_embedding_model(model),
        Err(_) => magpie,
    })
}

/// The gateway's model list, when it can be read. Unread, `agent set` refuses nothing about the model or its effort.
async fn levels() -> agent::Levels {
    let Ok(magpie) = magpie() else {
        return agent::Levels::default();
    };
    magpie.read("/models").await.map_or_else(
        |_| agent::Levels::default(),
        |listing| agent::Levels::read(&listing),
    )
}

/// The LINA home: `LINA_HOME`, else `~/.lina`.
fn home() -> Result<PathBuf, Error> {
    env::var_os("LINA_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|home| home.join(".lina")))
        .ok_or(Error::Unset("LINA_HOME"))
}

/// The flags of `lina-core serve`, in name order: a new flag has its own place here and in [`serve_flags`].
struct ServeFlags<'a> {
    /// The one origin CORS answers for.
    cors: Option<Origin>,
    /// The engine program every turn and subagent run runs on.
    engine: &'a str,
    /// The git URL of each area's repository, with `{repo}` for its name.
    forge: Option<&'a str>,
    /// Whether the core drives the goals (crate::drive).
    goal_driver: bool,
    /// How long a silent machine's run waits for it before another machine may take it.
    hold: Duration,
    /// The large-file store's address: a file over 8 MiB goes there, not through the core.
    large_files: Option<Address>,
    /// The same bucket as the app reaches it; without it the app is given the first address.
    large_files_app: Option<Address>,
    /// The region name S3 signing needs.
    large_files_region: &'a str,
    lease: Duration,
    listen: &'a str,
    owner: Owner,
    /// The install's one vault.
    secrets: Option<&'a str>,
    /// The collectors' spool the keep job reads.
    spool: Option<&'a str>,
    ticket_life: Duration,
    tool_limit: Duration,
}

/// The device names of a comma-separated list, lower-cased as whois's are.
fn names(list: &str) -> Vec<String> {
    list.split(',')
        .map(|name| name.trim().to_lowercase())
        .filter(|name| !name.is_empty())
        .collect()
}

/// The value of an `on|off` flag.
fn switch(value: &str) -> Result<bool, Error> {
    match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(Error::Usage),
    }
}

fn serve_flags<'a>(flags: &'a [&'a str]) -> Result<ServeFlags<'a>, Error> {
    let mut cors = None;
    let mut engine = None;
    let mut forge = None;
    let mut goal_driver = true;
    let mut hold = DEFAULT_HOLD;
    let mut large_files = None;
    let mut large_files_app = None;
    let mut large_files_region = DEFAULT_LARGE_FILES_REGION;
    let mut lease = DEFAULT_LEASE;
    let mut listen = None;
    let mut owner = Owner {
        agents: Vec::new(),
        devices: Vec::new(),
        login: String::new(),
        tailscale: "tailscale".to_owned(),
    };
    let mut secrets = None;
    let mut spool = None;
    let mut ticket_life = DEFAULT_TICKET_LIFE;
    let mut tool_limit = DEFAULT_TOOL_LIMIT;
    for pair in flags.chunks(2) {
        let &[flag, value] = pair else {
            return Err(Error::Usage);
        };
        match flag {
            "--cors-origin" => cors = Some(Origin::parse(value).ok_or(Error::Usage)?),
            "--engine" => engine = Some(value),
            "--forge" => forge = Some(value),
            "--goal-driver" => goal_driver = switch(value)?,
            "--hold" => {
                let seconds: u64 = value.parse().map_err(|_| Error::Usage)?;
                hold = Duration::from_secs(seconds);
            }
            "--large-files" => large_files = Some(Address::parse(value).ok_or(Error::Usage)?),
            "--large-files-app" => {
                large_files_app = Some(Address::parse(value).ok_or(Error::Usage)?);
            }
            "--large-files-region" => large_files_region = value,
            "--lease" => {
                lease = value
                    .parse::<f64>()
                    .ok()
                    .filter(|seconds| *seconds > 0.0)
                    .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
                    .ok_or(Error::Usage)?;
            }
            "--listen" => listen = Some(value),
            "--owner-agents" => owner.agents = names(value),
            "--owner-devices" => owner.devices = names(value),
            "--owner-login" => value.clone_into(&mut owner.login),
            "--secrets" => secrets = Some(value),
            "--spool" => spool = Some(value),
            "--tailscale" => value.clone_into(&mut owner.tailscale),
            "--ticket-life" => {
                let seconds: u64 = value.parse().map_err(|_| Error::Usage)?;
                ticket_life = Duration::from_secs(seconds);
            }
            "--tool-limit" => {
                let seconds: u64 = value.parse().map_err(|_| Error::Usage)?;
                tool_limit = Duration::from_secs(seconds);
            }
            _ => return Err(Error::Usage),
        }
    }
    Ok(ServeFlags {
        cors,
        engine: engine.ok_or(Error::Usage)?,
        forge,
        goal_driver,
        hold,
        large_files,
        large_files_app,
        large_files_region,
        lease,
        listen: listen.ok_or(Error::Usage)?,
        owner,
        secrets,
        spool,
        ticket_life,
        tool_limit,
    })
}

/// Secrets are on with both the vault and its token. Without one, the line that says which.
fn account(vault: Option<&str>, token: Option<String>) -> Result<Account, &'static str> {
    match (vault, token.filter(|token| !token.is_empty())) {
        (None, _) => Err("lina-core: no --secrets: every secrets operation answers secrets_off"),
        (Some(_), None) => {
            Err("lina-core: no LINA_SECRETS_TOKEN: every secrets operation answers secrets_off")
        }
        (Some(vault), Some(token)) => Ok(Account {
            vault: vault.to_owned(),
            token: Secret::from(token),
        }),
    }
}

/// The vault the core's secrets operations run on; None once the line that says why is printed.
fn vault(name: Option<&str>) -> Result<Option<Vault>, Error> {
    // The integration tests' seam, as LINA_CORE_PROBE is: the variable holds a path, the file the values.
    #[cfg(feature = "test-tools")]
    if let (Some(name), Some(path)) = (name, env::var_os("LINA_CORE_STAND_IN")) {
        let items = lina_core::work::secrets::StandIn::read(&PathBuf::from(path))?;
        let name = name.to_owned();
        return Ok(Some(Vault::StandIn { name, items }));
    }
    let account = account(name, env::var("LINA_SECRETS_TOKEN").ok());
    Ok(account
        .inspect_err(|line| eprintln!("{line}"))
        .ok()
        .map(|account| {
            let path = env::var_os("PATH").unwrap_or_default();
            let home = env::var_os("HOME").unwrap_or_default();
            Vault::Op(Op::new(account, path, home))
        }))
}

/// A shut-down core ends each engine with the commands it runs: they are its children, and a default SIGTERM or SIGINT
/// would leave them running with nobody to stop them.
async fn end_engines() -> Result<(), Error> {
    // The call blocks while the groups end, so it keeps a thread of its own.
    tokio::task::spawn_blocking(lina_core::serve::end_engines)
        .await
        .map_err(std::io::Error::other)?;
    Ok(())
}

async fn serve(flags: ServeFlags<'_>) -> Result<(), Error> {
    let dsn = required("LINA_STORE_DSN")?;
    let large_files = match flags.large_files {
        Some(address) => Some(LargeFiles::new(
            address,
            flags.large_files_app,
            flags.large_files_region,
            required("LINA_LARGE_FILES_KEY_ID")?,
            required("LINA_LARGE_FILES_SECRET")?,
        )),
        None => {
            eprintln!(
                "lina-core: no --large-files: a file of up to 64 MiB goes through the core into git, as before"
            );
            None
        }
    };
    if flags.forge.is_none() {
        eprintln!(
            "lina-core: no --forge: the files of runs stay staged and the Desk answers 502 forge_error"
        );
    }
    if flags.spool.is_none() {
        eprintln!("lina-core: no --spool: the keep job stores nothing");
    }
    let secrets = vault(flags.secrets)?.map(Arc::new);
    let token = required("LINA_APP_TOKEN")?;
    let model = magpie()?;
    // Before the listening line, so a test that waits for it cannot take the gateway's first reply, and the embed
    // refiner already knows whether its model answers.
    model.probe_embedding().await;
    let home = home()?;
    let lock = CoreLock::take(&dsn).await?;
    let store = Store::connect(&dsn, POOL_SIZE).await?;
    let owner_store = OwnerStore::connect(owner_config()?, OWNER_POOL_SIZE).await?;
    let listener = TcpListener::bind(flags.listen).await?;
    // Both streams exist before the listening line, so a signal sent once the line is read never meets the default
    // action, which would leave a running engine behind.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    println!("lina-core: listening on {}", listener.local_addr()?);
    let forge = flags.forge.map(|url| Git::new(url, &home));
    let core = Core {
        cors: flags.cors,
        engine: PathBuf::from(flags.engine),
        forge,
        goal_driver: flags.goal_driver,
        hold: flags.hold,
        home,
        large_files,
        lease: flags.lease,
        model,
        owner: flags.owner,
        owner_store,
        secrets,
        spool: flags.spool.map(PathBuf::from),
        store,
        ticket_life: flags.ticket_life,
        tool_limit: flags.tool_limit,
        token,
    };
    serve_until_stop(
        lina_core::serve::serve(listener, core),
        lock.lost(),
        terminate.recv(),
        interrupt.recv(),
    )
    .await
}

async fn serve_until_stop<S, L, T, I>(
    served: S,
    lost: L,
    terminate: T,
    interrupt: I,
) -> Result<(), Error>
where
    S: Future<Output = std::io::Result<()>>,
    L: Future<Output = StoreError>,
    T: Future<Output = Option<()>>,
    I: Future<Output = Option<()>>,
{
    tokio::select! {
        served = served => Ok(served?),
        lost = lost => {
            let _ = end_engines().await;
            Err(lost.into())
        }
        _ = terminate => end_engines().await,
        _ = interrupt => end_engines().await,
    }
}

struct VoiceFlags<'a> {
    set: &'a str,
    output: &'a str,
    transcripts: bool,
    all_tools: bool,
    vault: Option<&'a str>,
    engine: &'a str,
}

fn voice_args<'a>(args: &'a [&'a str]) -> Result<VoiceFlags<'a>, Error> {
    let mut engine = None;
    let mut transcripts = false;
    let mut all_tools = false;
    let mut vault = None;
    let mut folders = Vec::new();
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        match arg {
            "--transcripts" => transcripts = true,
            "--all-tools" => all_tools = switch(args.next().ok_or(Error::Usage)?)?,
            "--secrets" => vault = Some(args.next().ok_or(Error::Usage)?),
            "--engine" => engine = Some(args.next().ok_or(Error::Usage)?),
            other => folders.push(other),
        }
    }
    match folders.as_slice() {
        [set, output] => Ok(VoiceFlags {
            set,
            output,
            transcripts,
            all_tools,
            vault,
            engine: engine.ok_or(Error::Usage)?,
        }),
        _ => Err(Error::Usage),
    }
}

/// `lina-core voice check`: the environment and `--secrets` as `serve` reads them, and the owner's connection as
/// `agent set` reads it.
async fn voice_check(flags: VoiceFlags<'_>) -> Result<(), Error> {
    let VoiceFlags {
        set,
        output,
        transcripts,
        all_tools,
        vault: name,
        engine,
    } = flags;
    // Without the flag a check is the plain one, so only a flag with no token has a line to say.
    let secrets = match name {
        Some(_) => vault(name)?,
        None => None,
    };
    let run = voice::Run {
        set: PathBuf::from(set),
        output: PathBuf::from(output),
        dsn: required("LINA_STORE_DSN")?,
        owner: owner_config()?,
        model: magpie()?,
        engine: PathBuf::from(engine),
        home: home()?,
        tool_limit: DEFAULT_TOOL_LIMIT,
        all_tools,
        secrets,
        transcripts,
    };
    Ok(voice::check(run).await?)
}

async fn run(args: &[&str]) -> Result<(), Error> {
    match args {
        ["--version"] => {
            println!("lina-core {}", lina_core::VERSION);
            Ok(())
        }
        ["data", "lines"] => data_lines::run(&mut owner_store().await?).await,
        ["data", "read-back", flags @ ..] => read_back::run(flags).await,
        ["data", "report", file, flags @ ..] => data_report::run(file, flags).await,
        ["machine", "invite", name, flags @ ..] => machine_invite::invite(name, flags).await,
        ["migrate"] => migrate::run(&mut owner_client().await?).await,
        ["agent", "list"] => Ok(agent::list(&owner_client().await?, &levels().await).await?),
        ["agent", "set", id, flags @ ..] => {
            let settings = agent::Settings::parse(flags).ok_or(Error::Usage)?;
            let levels = if settings.sets_model_or_effort() {
                levels().await
            } else {
                agent::Levels::default()
            };
            let mut client = owner_client().await?;
            agent::set(&mut client, id, &settings, &levels, agent::Apply::Upsert).await?;
            Ok(())
        }
        ["keep", "channels", "pass", channel, machine, at, messages] => {
            keep::passes::good(&owner_client().await?, channel, machine, at, messages).await
        }
        ["keep", "channels", "failed", channel, machine, at, code] => {
            keep::passes::failed(&owner_client().await?, channel, machine, at, code).await
        }
        ["keep", "channels", "held", channel, machine] => {
            keep::passes::held(&owner_client().await?, channel, machine).await
        }
        ["keep", "channels", "lift", channel, machine] => {
            keep::passes::lift(&owner_client().await?, channel, machine).await
        }
        ["keep", "channels", "leave-out", channel, account, room] => {
            keep::channels::leave_out(&mut owner_client().await?, channel, account, room).await
        }
        ["keep", "channels", export] => {
            let mut owner = owner_store().await?;
            keep::channels::keep(&mut owner, export).await?;
            roster::propose(&mut owner).await
        }
        ["keep", spool] => keep::keep(&mut owner_client().await?, spool).await,
        ["person", "set", flags @ ..] => {
            let set = person::Set::parse(flags)?;
            person::set(&mut owner_client().await?, &set).await
        }
        ["roster", "answer", pair, answer] => {
            let pair = pair.parse().map_err(|_| Error::Usage)?;
            let answer = roster::Answer::parse(answer)?;
            roster::answer(&mut owner_store().await?, pair, answer).await
        }
        ["roster", "split", channel, account] => {
            roster::split(&mut owner_store().await?, channel, account).await
        }
        ["routine", "set", agent, name, flags @ ..] => routine_set::set(agent, name, flags).await,
        ["secrets", "check", flags @ ..] => secrets_check::run(flags).await,
        ["serve", flags @ ..] => serve(serve_flags(flags)?).await,
        ["storage", "backup", folder, flags @ ..] => storage_backup::run(folder, flags).await,
        ["storage", "check", flags @ ..] => storage_check::run(flags).await,
        ["turn", "failure", id] => turn_failure::print(&owner_client().await?, id).await,
        ["voice", "check", args @ ..] => voice_check(voice_args(args)?).await,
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::future;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use lina_core::store::StoreError;
    use lina_core::wire::frame::{CommandEnv, Effort, Open};
    use lina_core::wire::pump::{Launch, Report, start};
    use lina_core::wire::session::Event;
    use rustix::process::{Pid, Signal, kill_process, test_kill_process};

    use super::{Error, account, serve_until_stop};

    struct Cleanup {
        dir: PathBuf,
        pids: Vec<i32>,
    }

    impl Drop for Cleanup {
        fn drop(&mut self) {
            for &pid in &self.pids {
                if !gone(pid)
                    && let Some(pid) = Pid::from_raw(pid)
                {
                    let _ = kill_process(pid, Signal::KILL);
                }
            }
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn gone(pid: i32) -> bool {
        let killed = fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit(')')
                .next()
                .is_some_and(|rest| rest.trim_start().starts_with('Z'))
        });
        killed || test_kill_process(Pid::from_raw(pid).unwrap()).is_err()
    }

    fn test_open() -> Open {
        Open {
            system_prompt: String::new(),
            tools: Vec::new(),
            models: Vec::new(),
            model: String::new(),
            effort: Effort::None,
            session: "lock-loss-test".to_owned(),
            mcp_servers: Vec::new(),
            tool_limit: 60,
            env: CommandEnv::default(),
            ended_lines: 0,
        }
    }

    #[test]
    fn secrets_are_on_only_with_the_vault_and_its_token() {
        let off =
            |line: &str| format!("lina-core: {line}: every secrets operation answers secrets_off");
        let token = || Some("a-token".to_owned());
        assert_eq!(
            account(None, token()).err(),
            Some(off("no --secrets").as_str())
        );
        assert_eq!(
            account(None, None).err(),
            Some(off("no --secrets").as_str())
        );
        let no_token = off("no LINA_SECRETS_TOKEN");
        assert_eq!(account(Some("vault"), None).err(), Some(no_token.as_str()));
        assert_eq!(
            account(Some("vault"), Some(String::new())).err(),
            Some(no_token.as_str())
        );
        assert_eq!(account(Some("vault"), token()).unwrap().vault, "vault");
    }

    #[tokio::test]
    async fn losing_core_lock_terminates_running_engine_trees() {
        let dir = std::env::temp_dir().join(format!("lina-core-lock-loss-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let home = dir.join("home");
        fs::create_dir_all(&home).unwrap();
        let pid_file = dir.join("child.pid");
        let mut cleanup = Cleanup {
            dir: dir.clone(),
            pids: Vec::new(),
        };

        let mut launch = Launch::new(PathBuf::from("/bin/sh"), dir, home);
        launch.args = vec![
            "-c".into(),
            concat!(
                "sleep 60 </dev/null >/dev/null 2>&1 & ",
                "printf '%s\\n' \"$!\" > \"$1.tmp\" && ",
                "mv \"$1.tmp\" \"$1\" && ",
                "printf '{\"type\":\"hello\",\"version\":1}\\n' && ",
                "printf '{\"type\":\"line\",\"line\":\"ready\"}\\n' && ",
                "while IFS= read -r _; do :; done",
            )
            .into(),
            "dummy-engine".into(),
            pid_file.clone().into_os_string(),
        ];

        let (handle, mut reports) = start(test_open(), Vec::new(), launch).unwrap();
        let engine_pid = i32::try_from(handle.pid().expect("engine pid")).unwrap();
        cleanup.pids.push(engine_pid);

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match reports.recv().await.expect("engine emits ready line") {
                    Report::Event(Event::Line(line)) if line == "ready" => break,
                    Report::Event(_) => {}
                    Report::End(end) => panic!("engine ended before lock loss: {}", end.name()),
                }
            }
        })
        .await
        .expect("engine did not become ready in time");

        let child_pid: i32 = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(text) = fs::read_to_string(&pid_file)
                    && let Ok(pid) = text.trim().parse()
                {
                    return pid;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("child pid file did not appear in time");
        cleanup.pids.push(child_pid);

        assert!(!gone(engine_pid), "engine must be alive before lock loss");
        assert!(!gone(child_pid), "child must be alive before lock loss");

        let result = serve_until_stop(
            future::pending::<std::io::Result<()>>(),
            future::ready(StoreError::LockLost),
            future::pending::<Option<()>>(),
            future::pending::<Option<()>>(),
        )
        .await;
        assert!(
            matches!(result, Err(Error::Store(StoreError::LockLost))),
            "expected LockLost error, got {result:?}"
        );

        let by = Instant::now() + Duration::from_secs(2);
        while !(gone(engine_pid) && gone(child_pid)) && Instant::now() < by {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            gone(engine_pid),
            "engine {engine_pid} survived CoreLock loss"
        );
        assert!(
            gone(child_pid),
            "engine child {child_pid} survived CoreLock loss"
        );
        drop(handle);
    }
}
