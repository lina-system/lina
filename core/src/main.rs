#![cfg_attr(not(test), warn(clippy::allow_attributes_without_reason))]

mod cli;
use cli::storage_list;
use cli::{
    data_report, read_back, storage_backup, storage_check, storage_restore, storage_schedule,
};

use std::error::Error as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use std::{env, iter};

use deadpool_postgres::ClientWrapper;
use lina_core::backup;
use lina_core::channels::{self, IntakeError};
use lina_core::forge::Git;
use lina_core::forge::ci::Ci;
use lina_core::forge::sign_in::{BadSignIn, FORGE, FORGE_SYNC};
use lina_core::forge::sync::{BadSync, OutsideSync, Scope};
use lina_core::grade::{self, GradeError};
use lina_core::judge;
use lina_core::kits::evidence::{Evidence, Ran};
use lina_core::kits::{self, refs::Library};
use lina_core::large_files::{self, Address, LargeFiles, NotThreshold, Threshold};
use lina_core::memory::keep::{self, KeepError};
use lina_core::memory::people::{self, PeopleError};
use lina_core::memory::rhythm::{self, RhythmError};
use lina_core::model::Magpie;
use lina_core::nodes::{self, roster};
use lina_core::panics;
use lina_core::permissions::passkey::Site;
use lina_core::permissions::secrets::{Account, Op, Secret, Secrets as _, SecretsError, Vault};
use lina_core::permissions::withdrawn::close_mcp_installs;
use lina_core::review::{self, ReviewError};
use lina_core::scheduler::RoutineChange;
use lina_core::scheduler::cron::{self as routine, RoutineError};
use lina_core::serve::{Core, Origin, Owner, PublicUrl};
use lina_core::settings::{self, SettingsWrite};
use lina_core::store::{AgentId, CoreLock, OwnerStore, Store, StoreError};
use lina_core::talk::{before, lines};
use lina_core::upkeep::backfill::{self, BackfillError};
use lina_core::voice::{self, VoiceError};
use lina_core::withdrawals;
use lina_core::world::{agent, assignments, responsibilities};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinHandle;
use tokio_postgres::{Client, Config, GenericClient, NoTls};
use uuid::Uuid;

const USAGE: &str = "usage: lina-core --version
       lina-core migrate
       lina-core agent list
       lina-core agent set <agent> [--model <name>] [--reasoning-effort <effort>] [--persona <text>]
                               [--display-name <text>] [--specialty <text>] [--timezone <zone>]
                               [--workdir <absolute path>] [--role <role>] [--color <#rrggbb>]
                               [--mcp-servers <name,name>] [--self-refiner on|off]
       lina-core data lines
       lina-core data read-back --engine <lina-agent-runtime>
       lina-core data report <file> [--before <report>]
       lina-core goals grade <set folder> <runs folder> <output folder>
       lina-core judge check --model <name> [--reasoning-effort <effort>] <set folder> <output folder>
       lina-core korean eval <set file> [--private] [--json] [--output <file>]
       lina-core library impact <changed path>...
       lina-core library offer <kind of work> [<opened skill>...]
       lina-core library record <results file>
       lina-core library recheck <evidence file> <conditions file>
       lina-core keep <spool file>
       lina-core keep channels <export file>
       lina-core keep channels backfill
       lina-core keep channels collector-name <channel> <account> <name>
       lina-core keep channels leave-out <channel> <account> <room>
       lina-core keep channels pass <channel> <machine> <at> <messages>
       lina-core keep channels failed <channel> <machine> <at> <code>
       lina-core keep channels held <channel> <machine>
       lina-core keep channels lift <channel> <machine>
       lina-core passkey off
       lina-core messages rhythm <room> [--weeks <n>] [--session-gap-hours <n>]
       lina-core person show
       lina-core person set [--lina-agent <id>] [--todo-agent <id>] [--watch-agent <id>] [--timezone <zone>] [--name <text>]
       lina-core responsibility list
       lina-core responsibility set <area> <agent> [--scope <scope>] [--label <text>] [--keywords <a,b>] [--default | --backup]
       lina-core responsibility remove <area> <agent> [--scope <scope>]
       lina-core routine set <agent> <name> [--cron <expr>] [--zone <zone>] [--prompt <text>]
                                             [--check-script <filename>] [--builtin-check <spec>]
                                             [--occurrence-key <key>] [--volunteered true|false]
                                             [--promised-report-at <rfc3339>] [--stop-condition <text>]
                                             [--state on|off]
       lina-core roster answer <pair> same|different|later
       lina-core roster split <channel> <account>
       lina-core machine list
       lina-core machine show [<revision>]
       lina-core machine history [<count>]
       lina-core machine edit <json file of the whole list> --base <revision> --reason <text>
       lina-core machine undo --base <revision> --reason <text> [--restore <revision>]
       lina-core node invite <name> --keeper <agent> --core <url> [--role <role>]...
       lina-core node set <name> [--name <new-name>] [--keeper <agent>] [--os-only true|false]
       lina-core node remove <name>
       lina-core node renew <name>
       lina-core node probe <name>
       lina-core secrets check --secrets <vault>
       lina-core goal receipt <goal-id>
       lina-core intake file <agent> [--source owner|agent|outside] [--from-conversation <uuid>] [--key <request-key>] [--sender <sender>] [--text <text>] [--file <path>] [--thread <thread-key>] [--reply-to <uuid>] [--channel <channel>] [--when <rfc3339>] [--source-id <id>]
       lina-core intake eval --sample <file> [--model <name>]... [--reasoning-effort <effort>] [--config <file>] [--output <dir>] [--agent <id>]
       lina-core intake record <report.json>
       lina-core consult open <specialist> --sender <asker> --from-conversation <uuid> --thread <key> --question <text> --criterion <text> --stop <text> [--key <request-key>] [--reason self_verifiable|different_evidence|specialist_expertise|independent_check|shared_constraint] [--sources <json file>] [--deadline-secs <epoch>]
       lina-core consult revise <consultation-id> --expected-revision <n> --question <text> --criterion <text> --stop <text> [--key <request-key>] [--sources <json file>] [--deadline-secs <epoch>]
       lina-core consult follow-up <consultation-id> --sender <agent> --from-conversation <uuid> --text <text> [--key <request-key>]
       lina-core consult answer <consultation-id> --question-id <uuid> --sender <specialist> --from-conversation <uuid> --reply <json file> [--key <request-key>]
       lina-core consult cancel <consultation-id> --reason <text>
       lina-core consult status --id <uuid> | --thread <key>
       lina-core consult recheck <consultation-id>
       lina-core turn failure <turn-id>
       lina-core forge recheck <run-id>
       lina-core reembed
       lina-core serve --listen <addr> --engine <lina-agent-runtime> [--cors-origin <origin>]
                       [--engine-limit <count>] [--store-pool <connections>]
                       [--app <web app folder>] [--forge <git url with {repo}>]
                       [--forge-sync <outside git url with {repo}>] [--forge-sync-repos <a,b>]
                       [--forge-sync-refs <ref>[:<outside ref>],^<ref>] [--forge-ci <repo>=<workflow file>,...] [--goal-driver on|off] [--hold <seconds>] [--large-files <S3 endpoint url>/<bucket>]
                       [--large-files-app <url>/<bucket>] [--large-files-region <name>] [--large-files-threshold <bytes>] [--lease <seconds>]
                       [--local-proxy <user id>]
                       [--owner-devices <a,b>] [--owner-login <login>] [--passkey-origin <origin>]
                       [--public-url <https origin>]
                       [--screen-summaries <program>] [--secrets <vault>] [--spool <spool file>] [--stall-wake <seconds>] [--stall-stop <seconds>]
                       [--store-container <name>] [--tailscale <command>]
                       [--ticket-life <seconds>] [--tool-limit <seconds>] [--cache-life <model>=<seconds>]...
       lina-core storage backup <folder> --forge <git url with {repo}> [--keep <days>] [--store-container <name>]
                                [--large-files <S3 endpoint url>/<bucket>] [--large-files-region <name>]
                                [--record <name>]
       lina-core storage check --forge <git url with {repo}> [--large-files <S3 endpoint url>/<bucket>]
                               [--large-files-region <name>] [--snapshot <name> | --record <name>]
       lina-core storage list <folder>
       lina-core storage reapply <folder>
       lina-core storage restore <folder> <date> --forge <git url with {repo}> [--store-container <name>]
                                 [--large-files <S3 endpoint url>/<bucket>] [--large-files-region <name>]
                                 [--missing-withdrawals accept]
       lina-core storage schedule [off | <folder> [--every daily|weekly] [--keep <days>]]
       lina-core storage withdrawals <folder>
       lina-core voice check --engine <lina-agent-runtime> [--briefing none|before|after] [--briefing-cap <chars>] [--learned-findings on|off] [--transcripts] [--secrets <vault>] [--call-limit <seconds>] <set folder> <output folder> [--all-tools on|off]
       lina-core voice blind prepare [--comparison model|state] [--seed <u64>] <set folder> <replies folder> <output folder>
       lina-core voice blind score <set folder> <replies folder> <key file> <scores file> <output folder>
       lina-core review validate <set folder>
       lina-core review score <set folder> <runs file> <output folder>";

const DEFAULT_LARGE_FILES_REGION: &str = "us-east-1";
const DEFAULT_TOOL_LIMIT: Duration = Duration::from_secs(60);
const MIGRATIONS: &[(&str, &str, &str)] = &include!(concat!(env!("OUT_DIR"), "/migrations.rs"));

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("{USAGE}")]
    Usage,
    #[error("LINA_STORE_OWNER_DSN must be set to a PostgreSQL connection string")]
    OwnerDsn,
    #[error("could not connect to the store")]
    Connect,
    #[error("--app {0} has no index.html")]
    NoApp(String),
    #[error("--store-pool {0} is below the required {1}")]
    SmallPool(usize, usize),
    #[error("no agent has the id {0}")]
    NoAgent(String),
    #[error("no goal has the id {0}")]
    NoGoal(Uuid),
    #[error("no outside check was asked for the run {0}")]
    NoOutsideCheck(Uuid),
    #[error(
        "attempt {} of the outside check for the run {} is still to be sent, so no other is recorded ({}). A core that serves with --forge-ci for {} sends it by itself, about five minutes at most after nothing holds it back, but only while a check of its candidate still waits. Until its result is in, no earlier attempt passes a check that still waits. A merge candidate on a newer tip of {} does not wait for it",
        .0.attempt, .0.run.0, .0.detail.as_deref().unwrap_or("no core has tried to send it yet"), .0.repo, .0.base
    )]
    UnsentOutsideCheck(Box<lina_core::forge::ci::Requested>),
    #[error("another backup is running in {0}")]
    BackupRuns(String),
    #[error("no failed turn has the id {0}")]
    NoFailedTurn(String),
    #[error("a node named {0} has already joined")]
    NodeJoined(String),
    #[error("no node named {0}")]
    NodeNotFound(String),
    #[error("no roster revision has this number")]
    NoRosterRevision,
    #[error("the roster is at r{0}: read it again and make the edit on that revision")]
    StaleRoster(i32),
    #[error("{0}")]
    InvalidRoster(String),
    #[error(transparent)]
    NodeUpdate(#[from] nodes::UpdateError),
    #[error(transparent)]
    NodeProbe(#[from] nodes::ProbeError),
    #[error("the probe of {0} did not pass")]
    NodeUnproven(String),
    #[error("{0} must be set")]
    Unset(&'static str),
    #[error("--large-files-threshold")]
    Threshold(#[from] NotThreshold),
    #[error("{0}")]
    Model(String),
    #[error(
        "migration {0} is numbered below {1}, the highest this store has applied; renumber it above every migration on main"
    )]
    MigrationBelow(&'static str, String),
    #[error("{0}")]
    Storage(String),
    #[error("the settings are not valid: {0:?}")]
    Settings(Vec<(String, String)>),
    #[error("the check found rows or pointers with nothing behind them")]
    CheckFound,
    #[error("cannot offer the requested skills for work kind {0}")]
    NoKit(String),
    #[error("{0} results are to be checked again")]
    Recheck(usize),
    #[error(transparent)]
    Keep(#[from] KeepError),
    #[error(transparent)]
    Intake(#[from] IntakeError),
    #[error(transparent)]
    Backfill(#[from] BackfillError),
    #[error(transparent)]
    People(#[from] PeopleError),
    #[error(transparent)]
    Rhythm(#[from] RhythmError),
    #[error(transparent)]
    Agent(#[from] agent::SetError),
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("lost the core lock during startup")]
    StartupLock(#[source] StoreError),
    #[error(transparent)]
    Routine(#[from] RoutineError),
    #[error(transparent)]
    Secrets(#[from] SecretsError),
    #[error(transparent)]
    Grade(#[from] GradeError),
    #[error(transparent)]
    Review(#[from] ReviewError),
    #[error(transparent)]
    Voice(#[from] VoiceError),
    #[error(transparent)]
    Judge(#[from] judge::CheckError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Withdrawals(#[from] withdrawals::Error),
    #[error(transparent)]
    HalfOwner(#[from] lina_core::serve::HalfOwner),
    #[error(transparent)]
    HalfSync(#[from] lina_core::forge::sync::HalfSync),
    #[error(transparent)]
    BadSync(#[from] BadSync),
    #[error(transparent)]
    BadSignIn(#[from] BadSignIn),
}

fn owner_config() -> Result<Config, Error> {
    let dsn = env::var("LINA_STORE_OWNER_DSN").map_err(|_| Error::OwnerDsn)?;
    let mut cfg: Config = dsn.trim().parse().map_err(|_| Error::OwnerDsn)?;
    cfg.connect_timeout(Duration::from_secs(10));
    Ok(cfg)
}

async fn pg_connect(mut cfg: Config) -> Result<(Client, JoinHandle<()>), Error> {
    cfg.connect_timeout(Duration::from_secs(10));
    let (client, conn) = cfg.connect(NoTls).await.map_err(|_| Error::Connect)?;
    Ok((
        client,
        tokio::spawn(async {
            let _ = conn.await;
        }),
    ))
}

async fn owner_client() -> Result<Client, Error> {
    Ok(pg_connect(owner_config()?).await?.0)
}
async fn owner_store() -> Result<ClientWrapper, Error> {
    let (c, t) = pg_connect(owner_config()?).await?;
    Ok(ClientWrapper::new(c, t))
}

async fn query_strings(client: &impl GenericClient, sql: &str) -> Result<Vec<String>, Error> {
    Ok(client
        .query(sql, &[])
        .await?
        .into_iter()
        .map(|r| r.get(0))
        .collect())
}

async fn area_repos(client: &impl GenericClient) -> Result<(Vec<String>, Vec<String>), Error> {
    let current = query_strings(
        client,
        "SELECT DISTINCT area FROM goals.goals WHERE area IS NOT NULL",
    )
    .await?;
    Ok((
        current,
        query_strings(client, lina_core::goals::AREA_REPOS).await?,
    ))
}

fn required(name: &'static str) -> Result<String, Error> {
    env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .ok_or(Error::Unset(name))
}

fn parse_pairs<'a>(
    flags: &[&'a str],
    mut f: impl FnMut(&'a str, &'a str) -> Result<(), Error>,
) -> Result<(), Error> {
    for pair in flags.chunks(2) {
        let &[flag, value] = pair else {
            return Err(Error::Usage);
        };
        f(flag, value)?;
    }
    Ok(())
}

fn storage_target(value: &str) -> Result<&str, Error> {
    if lina_core::storage_results::valid_target(value) {
        Ok(value)
    } else {
        Err(Error::Usage)
    }
}

fn switch(value: &str) -> Result<bool, Error> {
    match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(Error::Usage),
    }
}

fn large_files(
    address: Option<Address>,
    app: Option<Address>,
    region: &str,
    home: &Path,
) -> Result<LargeFiles, Error> {
    let Some(addr) = address else {
        return Ok(LargeFiles::built_in(home.join(large_files::FOLDER)));
    };
    Ok(LargeFiles::new(
        addr,
        app,
        region,
        required("LINA_LARGE_FILES_KEY_ID")?,
        required("LINA_LARGE_FILES_SECRET")?,
    ))
}

fn outside_sync(
    sync: Option<OutsideSync>,
    refs: Option<&str>,
    ci: Option<&str>,
) -> Result<Option<OutsideSync>, Error> {
    let Some(mut sync) = sync else {
        return if refs.is_some() || ci.is_some() {
            Err(BadSync::NoSync.into())
        } else {
            Ok(None)
        };
    };
    if let Some(ci) = ci {
        if refs.is_none() {
            return Err(BadSync::NoRefs.into());
        }
        let workflows = ci
            .split(',')
            .map(|pair| {
                let (repo, workflow) = pair.trim().split_once('=')?;
                Some((repo.to_owned(), workflow.to_owned()))
            })
            .collect::<Option<_>>()
            .ok_or_else(|| BadSync::Ci(ci.to_owned()))?;
        let token = required("LINA_FORGE_CI_TOKEN")?;
        let ci = Ci::new(workflows, &sync.checks(), token)?;
        sync = sync.with_ci(ci);
    }
    if let Some(refs) = refs {
        sync = sync.with_refs(Scope::parse(refs)?);
    }
    Ok(Some(sync))
}

fn magpie() -> Result<Magpie, Error> {
    let key = required("MAGPIE_API_KEY")?;
    let url = env::var("MAGPIE_BASE_URL").unwrap_or_else(|_| "http://127.0.0.1:3425/v1".into());
    let m = Magpie::new(&url, &key).map_err(|e| Error::Model(e.into_message()))?;
    Ok(match env::var("LINA_EMBEDDING_MODEL") {
        Ok(e) if !e.trim().is_empty() => m.with_embedding_model(e.trim().to_owned()),
        _ => m,
    })
}

async fn recording_magpie() -> Result<Magpie, Error> {
    Ok(magpie()?.recording(Store::connect(&required("LINA_STORE_DSN")?, 1).await?))
}

async fn levels() -> agent::Levels {
    let Ok(m) = magpie() else {
        return agent::Levels::default();
    };
    m.read("/models")
        .await
        .map_or_else(|_| agent::Levels::default(), |l| agent::Levels::read(&l))
}

fn set_home() -> Option<PathBuf> {
    env::var_os("LINA_HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

fn home() -> Result<PathBuf, Error> {
    set_home()
        .or_else(|| env::home_dir().map(|h| h.join(".lina")))
        .ok_or(Error::Unset("LINA_HOME"))
}

fn names(list: &str) -> Vec<String> {
    list.split(',')
        .map(|n| n.trim().to_lowercase())
        .filter(|n| !n.is_empty())
        .collect()
}

fn account(vault: Option<&str>, token: Option<String>) -> Result<Account, &'static str> {
    match (vault, token.filter(|t| !t.is_empty())) {
        (None, _) => Err("lina-core: no --secrets: every secrets operation answers secrets_off"),
        (Some(_), None) => {
            Err("lina-core: no LINA_SECRETS_TOKEN: every secrets operation answers secrets_off")
        }
        (Some(v), Some(t)) => Ok(Account {
            vault: v.to_owned(),
            token: Secret::from(t),
        }),
    }
}

async fn set_agent(tx: &tokio_postgres::Transaction<'_>, agent: &str) -> Result<(), Error> {
    tx.query_one("SELECT set_config('lina.agent_id', $1, true)", &[&agent])
        .await?;
    Ok(())
}

fn op(account: Account) -> Op {
    Op::new(
        account,
        env::var_os("PATH").unwrap_or_default(),
        env::var_os("HOME").unwrap_or_default(),
    )
}

fn vault(name: Option<&str>) -> Result<Option<Vault>, Error> {
    #[cfg(feature = "test-tools")]
    if let (Some(name), Some(path)) = (name, env::var_os("LINA_CORE_STAND_IN")) {
        let items = lina_core::permissions::secrets::StandIn::read(&PathBuf::from(path))?;
        return Ok(Some(Vault::StandIn {
            name: name.to_owned(),
            items,
        }));
    }
    Ok(account(name, env::var("LINA_SECRETS_TOKEN").ok())
        .inspect_err(|l| eprintln!("{l}"))
        .ok()
        .map(|acc| Vault::Op(op(acc))))
}

async fn end_engines() -> Result<(), Error> {
    tokio::task::spawn_blocking(lina_core::serve::end_engines)
        .await
        .map_err(std::io::Error::other)?;
    Ok(())
}

async fn serve(flags: &[&str]) -> Result<(), Error> {
    let (mut cors, mut engine, mut forge, mut lf_addr, mut lf_app) = (None, None, None, None, None);
    let mut app = None;
    let (mut listen, mut secrets, mut spool, mut lf_url) = (None, None, None, None);
    let mut screen_summaries = None;
    let (mut goal_driver, mut region) = (true, DEFAULT_LARGE_FILES_REGION);
    let mut threshold = Threshold::DEFAULT;
    let (mut hold, mut lease) = (Duration::from_secs(1800), Duration::from_secs(90));
    let (mut ticket_life, mut tool_limit) = (Duration::from_secs(30), DEFAULT_TOOL_LIMIT);
    let mut engine_limit = lina_core::serve::DEFAULT_ENGINE_LIMIT;
    let (mut store_pool, mut store_container) = (None, None);
    let mut preview_life = Duration::from_secs(30 * 60);
    let mut public_url = None;
    let mut stall = lina_core::goals::STALL;
    let (mut owner_login, mut owner_devices) = (String::new(), Vec::new());
    let mut tailscale = "tailscale".to_owned();
    let mut local_proxy = None;
    let mut passkey_site = None;
    let mut cache_lives = Vec::new();
    let (mut sync_url, mut sync_repos) = (None, Vec::new());
    let (mut sync_refs, mut sync_ci) = (None, None);
    let secs = |v: &str| v.parse().map(Duration::from_secs).map_err(|_| Error::Usage);
    parse_pairs(flags, |flag, value| {
        match flag {
            "--app" => app = Some(value),
            "--cache-life" => {
                let (model, life) = value.rsplit_once('=').ok_or(Error::Usage)?;
                cache_lives.push((model, secs(life)?));
            }
            "--cors-origin" => cors = Some(Origin::parse(value).ok_or(Error::Usage)?),
            "--engine" => engine = Some(value),
            "--forge" => forge = Some(value),
            "--forge-sync" => sync_url = Some(value),
            "--forge-sync-repos" => {
                sync_repos = value
                    .split(',')
                    .map(|repo| repo.trim().to_owned())
                    .filter(|repo| !repo.is_empty())
                    .collect();
            }
            "--forge-sync-refs" => sync_refs = Some(value),
            "--forge-ci" => sync_ci = Some(value),
            "--goal-driver" => goal_driver = switch(value)?,
            "--hold" => hold = secs(value)?,
            "--large-files" => {
                lf_addr = Some(Address::parse(value).ok_or(Error::Usage)?);
                lf_url = Some(value);
            }
            "--large-files-app" => lf_app = Some(Address::parse(value).ok_or(Error::Usage)?),
            "--large-files-region" => region = value,
            "--large-files-threshold" => threshold = value.parse()?,
            "--lease" => {
                lease = value
                    .parse::<f64>()
                    .ok()
                    .filter(|s| *s > 0.0)
                    .and_then(|s| Duration::try_from_secs_f64(s).ok())
                    .ok_or(Error::Usage)?;
            }
            "--listen" => listen = Some(value),
            "--local-proxy" => local_proxy = Some(value.parse().map_err(|_| Error::Usage)?),
            "--owner-devices" => owner_devices = names(value),
            "--owner-login" => value.clone_into(&mut owner_login),
            "--passkey-origin" => passkey_site = Some(Site::parse(value).ok_or(Error::Usage)?),
            "--preview-life" => preview_life = secs(value)?,
            "--public-url" => public_url = Some(PublicUrl::parse(value).ok_or(Error::Usage)?),
            "--screen-summaries" => screen_summaries = Some(value),
            "--secrets" => secrets = Some(value),
            "--spool" => spool = Some(value),
            "--stall-stop" => stall.stop = secs(value)?,
            "--stall-wake" => stall.wake = secs(value)?,
            "--store-container" => store_container = Some(value.to_owned()),
            "--tailscale" => value.clone_into(&mut tailscale),
            "--ticket-life" => ticket_life = secs(value)?,
            "--tool-limit" => tool_limit = secs(value)?,
            "--engine-limit" => engine_limit = value.parse().map_err(|_| Error::Usage)?,
            "--store-pool" => store_pool = Some(value.parse::<usize>().map_err(|_| Error::Usage)?),
            _ => return Err(Error::Usage),
        }
        Ok(())
    })?;
    let (engine, listen) = (engine.ok_or(Error::Usage)?, listen.ok_or(Error::Usage)?);
    // The two backup upkeep loops (`backup::run`: due-backup checks and keeping `withdrawals.json`
    // current) are left out on purpose: each takes a connection for one short read or write, and
    // nothing waits for them.
    const MESSAGE_ADMISSION: usize = 1;
    let required_pool = usize::from(engine_limit.get())
        + lina_core::serve::background_connections(sync_url.is_some())
        + MESSAGE_ADMISSION;
    let pool = store_pool.unwrap_or(required_pool);
    if pool > tokio::sync::Semaphore::MAX_PERMITS {
        return Err(Error::Usage);
    }
    if pool < required_pool {
        return Err(Error::SmallPool(pool, required_pool));
    }
    if stall.wake.is_zero() || stall.stop <= stall.wake {
        return Err(Error::Usage);
    }
    let local = owner_login.is_empty() && owner_devices.is_empty();
    let mut owner = Owner::new(owner_login, owner_devices, tailscale)?.with_passkeys(passkey_site);
    if let Some(id) = local_proxy {
        owner = owner.with_local_proxy(id);
    }
    if !local {
        match owner.proxy_user() {
            Some(_) if !cfg!(target_os = "linux") => eprintln!(
                "lina-core: every local program may name an owner device: this system does not show who sent a request (--local-proxy)"
            ),
            Some(id) => eprintln!(
                "lina-core: only a local proxy of user id {id} may name an owner device (--local-proxy)"
            ),
            None if cfg!(target_os = "linux") => eprintln!(
                "lina-core: no local proxy may name an owner device: give its user id with --local-proxy"
            ),
            None => eprintln!(
                "lina-core: no local proxy may name an owner device: this system does not show who sent a request, so --local-proxy takes only the core's own user id and then every local program is believed"
            ),
        }
    }
    let forge = forge.map(|url| FORGE.address(url)).transpose()?;
    let sync_url = sync_url.map(|url| FORGE_SYNC.address(url)).transpose()?;
    let forge_sync = OutsideSync::new(sync_url.as_deref(), sync_repos, forge.is_some())?;
    let forge_sync = outside_sync(forge_sync, sync_refs, sync_ci)?;
    // A wrong path would otherwise show as a 404 on every request.
    if let Some(folder) = app
        && !Path::new(folder).join("index.html").is_file()
    {
        return Err(Error::NoApp(folder.to_owned()));
    }
    let dsn = required("LINA_STORE_DSN")?;
    let home = home()?;
    if lf_addr.is_none() {
        eprintln!(
            "lina-core: no --large-files: large files are kept in {}",
            home.join(large_files::FOLDER).display()
        );
    }
    let large_files = large_files(lf_addr, lf_app, region, &home)?.with_threshold(threshold);
    for (absent, msg) in [
        (
            forge.is_none(),
            "no --forge: the files of runs stay staged and the Desk answers 502 forge_error",
        ),
        (
            forge_sync.is_none(),
            "no --forge-sync: the Forge is copied to no outside host",
        ),
        (
            forge_sync.is_some() && sync_refs.is_none(),
            "no --forge-sync-refs: every branch of the --forge-sync-repos is copied outside, the workers' own branches too, and no tag",
        ),
        (
            spool.is_none(),
            "no --spool: the keep job reads no collector messages",
        ),
        (
            local,
            "no --owner-login and --owner-devices: the app talks and reads, and every owner-only change is refused, answers to approval requests included; set both to approve",
        ),
    ] {
        if absent {
            eprintln!("lina-core: {msg}");
        }
    }
    let (secrets, token, model) = (
        vault(secrets)?.map(Arc::new),
        required("LINA_APP_TOKEN")?,
        cache_lives
            .into_iter()
            .try_fold(magpie()?, |m, (id, life)| {
                (!id.is_empty() && !life.is_zero())
                    .then(|| m.with_cache_life(id, life))
                    .ok_or(Error::Usage)
            })?,
    );
    panics::record_in(&home);
    let lock = CoreLock::take_after(&dsn, async |lock| {
        lina_core::talk::remove_saved_at_start(lock, &home).await
    })
    .await?;
    // Read under the lock, so a second core that is refused the store does not take the record from the one that runs.
    match panics::last(&home) {
        Ok(None) => {}
        Ok(Some(panicked)) => {
            eprintln!("lina-core: the last run ended on {panicked}");
            if let Err(error) = panics::clear(&home) {
                eprintln!("lina-core: the record of the last panic was not removed: {error}");
            }
        }
        Err(error) => eprintln!("lina-core: the record of the last panic was not read: {error}"),
    }
    let queue = lock.listen().await?;
    let mut lost = std::pin::pin!(lock.lost());
    let startup = async {
        let store = Store::connect(&dsn, pool).await?.with_queue(queue);
        match store
            .shared(async |tx| lina_core::goals::agents(tx).await)
            .await
        {
            Ok(agents) => {
                let ids: Vec<_> = agents
                    .into_iter()
                    .map(|a| lina_core::store::AgentId::new(a.id))
                    .collect();
                lina_core::talk::recover_interrupted_holds(&store, &ids).await;
            }
            Err(error) => lina_core::store::report(&error),
        }
        lina_core::talk::finish_withheld_at_start(&store, &home).await;
        let owner_store = OwnerStore::connect(owner_config()?, 2).await?;
        let model = {
            let client = owner_store.client().await?;
            lina_core::memory::reembed::serving(&client, model).await?
        };
        // Record the probe before the refiner can send its first request.
        model.probe_embedding(&store).await;
        let listener = TcpListener::bind(listen).await?;
        Ok::<_, Error>((store, owner_store, model, listener))
    };
    let (store, owner_store, model, listener) = tokio::select! {
        biased;
        error = &mut lost => return Err(Error::StartupLock(error)),
        ready = startup => ready?,
    };
    // Register signal streams before printing listening so a stop right after startup still ends engines.
    let (mut terminate, mut interrupt) = (
        signal(SignalKind::terminate())?,
        signal(SignalKind::interrupt())?,
    );
    println!("lina-core: listening on {}", listener.local_addr()?);
    let launch = backup::Launch {
        program: env::current_exe()?,
        home: home.clone(),
        forge: forge.clone(),
        store_container,
        large_files: lf_url.map(|url| (url.to_owned(), region.to_owned())),
    };
    backup::run(store.clone(), owner_store.clone(), launch);
    let core = Core {
        app: app.map(PathBuf::from),
        cors,
        engine: PathBuf::from(engine),
        engine_limit,
        forge: forge.map(|u| {
            Git::new(&u, &home).with_checks(
                forge_sync
                    .as_ref()
                    .map(OutsideSync::checks)
                    .unwrap_or_default(),
            )
        }),
        forge_sync,
        goal_driver,
        hold,
        home,
        large_files,
        lease,
        model,
        owner,
        owner_store,
        preview_life,
        public_url,
        screen_summaries: screen_summaries.map(PathBuf::from),
        secrets,
        spool: spool.map(PathBuf::from),
        stall,
        store,
        ticket_life,
        tool_limit,
        token,
    };
    serve_until_stop(
        lina_core::serve::serve(listener, core),
        lost,
        terminate.recv(),
        interrupt.recv(),
    )
    .await
}

async fn serve_until_stop(
    served: impl Future<Output = std::io::Result<()>>,
    lost: impl Future<Output = StoreError>,
    terminate: impl Future<Output = Option<()>>,
    interrupt: impl Future<Output = Option<()>>,
) -> Result<(), Error> {
    tokio::select! {
        served = served => Ok(served?),
        lost = lost => { let _ = end_engines().await; Err(lost.into()) }
        _ = terminate => end_engines().await,
        _ = interrupt => end_engines().await,
    }
}

/// Checks of the checkout's `toolbox/`. The kits are the ones this build holds, so run it from the checkout it was
/// built in. It prints what it found and changes nothing.
fn library(args: &[&str]) -> Result<(), Error> {
    fn print(found: &impl serde::Serialize) {
        let text = serde_json::to_string_pretty(found).expect("names serialize");
        println!("{text}");
    }
    fn read<T: serde::de::DeserializeOwned>(path: &str) -> Result<T, Error> {
        Ok(serde_json::from_slice(&std::fs::read(path)?).map_err(std::io::Error::from)?)
    }
    let (library, kits) = (Library::read(Path::new("toolbox"))?, kits::bundled());
    match args {
        ["impact", changed @ ..] if !changed.is_empty() => print(&library.impact(changed, kits)),
        ["offer", kind, opened @ ..] => {
            let opened: Vec<String> = opened.iter().map(|name| (*name).to_owned()).collect();
            let offer = library.offer(kind, &opened, kits);
            print(&offer.ok_or_else(|| Error::NoKit((*kind).to_owned()))?);
        }
        ["record", results] => print(&Evidence::of(read::<Vec<Ran>>(results)?, &library)),
        ["recheck", evidence, conditions] => {
            let evidence: Evidence = read(evidence)?;
            let standing = evidence.against(&library, &read(conditions)?, kits);
            print(&standing);
            if !standing.again.is_empty() {
                return Err(Error::Recheck(standing.again.len()));
            }
        }
        _ => return Err(Error::Usage),
    }
    Ok(())
}

fn korean_eval(args: &[&str]) -> Result<(), Error> {
    use lina_core::application::evaluation::korean;

    let mut set_path: Option<&str> = None;
    let mut private = false;
    let mut json_out = false;
    let mut output_path: Option<&str> = None;
    let mut it = args.iter().copied();
    while let Some(arg) = it.next() {
        match arg {
            "--private" => private = true,
            "--json" => json_out = true,
            "--output" => output_path = Some(it.next().ok_or(Error::Usage)?),
            flag if flag.starts_with('-') => return Err(Error::Usage),
            other if set_path.is_none() => set_path = Some(other),
            _ => return Err(Error::Usage),
        }
    }
    let path = Path::new(set_path.ok_or(Error::Usage)?);
    let set = korean::load_set(path, private).map_err(Error::Storage)?;
    let report = korean::evaluate_korean(&set);
    let rendered = if private {
        let rates = report.into_rates_only();
        if json_out {
            format!(
                "{}\n",
                serde_json::to_string_pretty(&rates).map_err(|e| Error::Storage(e.to_string()))?
            )
        } else {
            korean::format_rates_markdown(&rates)
        }
    } else if json_out {
        format!(
            "{}\n",
            serde_json::to_string_pretty(&report).map_err(|e| Error::Storage(e.to_string()))?
        )
    } else {
        korean::format_markdown(&report)
    };
    if let Some(out) = output_path {
        let partial = format!("{out}.partial");
        std::fs::write(&partial, &rendered)?;
        std::fs::rename(&partial, out)?;
    }
    print!("{rendered}");
    Ok(())
}

async fn judge_check(args: &[&str]) -> Result<(), Error> {
    let (mut model, mut effort) = (None, "low");
    let mut folders = Vec::new();
    let mut it = args.iter().copied();
    while let Some(arg) = it.next() {
        match arg {
            "--model" => model = Some(it.next().ok_or(Error::Usage)?),
            "--reasoning-effort" => effort = it.next().ok_or(Error::Usage)?,
            other => folders.push(other),
        }
    }
    let ([sets, output], Some(model)) = (folders.as_slice(), model) else {
        return Err(Error::Usage);
    };
    let run = judge::Run {
        sets: PathBuf::from(sets),
        output: PathBuf::from(output),
        gateway: recording_magpie().await?,
        model: judge::Model {
            id: model.to_owned(),
            effort: effort.to_owned(),
        },
    };
    Ok(judge::check(run).await?)
}

async fn review_validate(args: &[&str]) -> Result<(), Error> {
    let [set] = args else {
        return Err(Error::Usage);
    };
    let loaded = review::read_set(Path::new(set))?;
    println!(
        "{}: valid ({} conditions, {} cases, matched budget {} tokens)",
        loaded.id,
        loaded.conditions.len(),
        loaded.cases.len(),
        loaded.matched_total_budget_tokens
    );
    Ok(())
}

async fn review_score(args: &[&str]) -> Result<(), Error> {
    let [set, runs, output] = args else {
        return Err(Error::Usage);
    };
    let _ = review::score_files(Path::new(set), Path::new(runs), Path::new(output))?;
    Ok(())
}

async fn voice_blind_prepare(args: &[&str]) -> Result<(), Error> {
    let (mut comparison, mut seed) = (voice::blind::ComparisonKind::SameStateDifferentModel, None);
    let mut paths = Vec::new();
    let mut it = args.iter().copied();
    while let Some(arg) = it.next() {
        match arg {
            "--comparison" => {
                comparison = match it.next().ok_or(Error::Usage)? {
                    "model" => voice::blind::ComparisonKind::SameStateDifferentModel,
                    "state" => voice::blind::ComparisonKind::SameModelDifferentState,
                    _ => return Err(Error::Usage),
                };
            }
            "--seed" => {
                seed = Some(
                    it.next()
                        .ok_or(Error::Usage)?
                        .parse()
                        .map_err(|_| Error::Usage)?,
                );
            }
            other => paths.push(other),
        }
    }
    let [set, replies, output] = paths.as_slice() else {
        return Err(Error::Usage);
    };
    Ok(voice::blind::prepare_files(
        Path::new(set),
        Path::new(replies),
        Path::new(output),
        comparison,
        seed,
    )?)
}

async fn voice_blind_score(args: &[&str]) -> Result<(), Error> {
    let [set, replies, key, scores, output] = args else {
        return Err(Error::Usage);
    };
    let _ = voice::blind::score_files(
        Path::new(set),
        Path::new(replies),
        Path::new(key),
        Path::new(scores),
        Path::new(output),
    )?;
    Ok(())
}

async fn voice_check(args: &[&str]) -> Result<(), Error> {
    let (mut engine, mut vault_name, mut transcripts, mut all_tools) = (None, None, false, false);
    let mut briefing = lina_core::memory::briefing::Options::default();
    let mut learned_findings = lina_core::memory::learn::findings::delivery_enabled();
    let mut call_limit = voice::CALL_LIMIT;
    let mut folders = Vec::new();
    let mut it = args.iter().copied();
    while let Some(arg) = it.next() {
        match arg {
            "--transcripts" => transcripts = true,
            "--all-tools" => all_tools = switch(it.next().ok_or(Error::Usage)?)?,
            "--learned-findings" => learned_findings = switch(it.next().ok_or(Error::Usage)?)?,
            "--briefing" => {
                briefing.place = match it.next().ok_or(Error::Usage)? {
                    "none" => lina_core::memory::briefing::Place::None,
                    "before" => lina_core::memory::briefing::Place::Before,
                    "after" => lina_core::memory::briefing::Place::After,
                    _ => return Err(Error::Usage),
                };
            }
            "--briefing-cap" => {
                let total: usize = it
                    .next()
                    .ok_or(Error::Usage)?
                    .parse()
                    .map_err(|_| Error::Usage)?;
                if total == 0 {
                    return Err(Error::Usage);
                }
                briefing.caps = lina_core::memory::briefing::CardCaps::for_total(total);
            }
            "--secrets" => vault_name = Some(it.next().ok_or(Error::Usage)?),
            "--call-limit" => {
                let seconds: std::num::NonZeroU64 = it
                    .next()
                    .ok_or(Error::Usage)?
                    .parse()
                    .map_err(|_| Error::Usage)?;
                call_limit = Duration::from_secs(seconds.get());
            }
            "--engine" => engine = Some(it.next().ok_or(Error::Usage)?),
            other => folders.push(other),
        }
    }
    let ([set, output], Some(engine)) = (folders.as_slice(), engine) else {
        return Err(Error::Usage);
    };
    let secrets = match vault_name {
        Some(_) => vault(vault_name)?,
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
        call_limit,
        all_tools,
        secrets,
        transcripts,
        briefing,
        learned_findings,
    };
    Ok(voice::check(run).await?)
}

async fn migrate_run(client: &mut Client) -> Result<(), Error> {
    // The ledger lived in schema memory until the store took the domain names. Each migration is recorded in its own
    // transaction, so no migration can move the table it is recorded in: it moves here, before it is read.
    let ledger = "DO $$ BEGIN
            IF to_regclass('public.schema_migrations') IS NULL AND to_regclass('memory.schema_migrations') IS NOT NULL THEN
                ALTER TABLE memory.schema_migrations SET SCHEMA public;
            END IF;
        END $$;
        CREATE TABLE IF NOT EXISTS public.schema_migrations (version text PRIMARY KEY, name text NOT NULL, applied_at timestamptz NOT NULL DEFAULT now());";
    client.batch_execute(ledger).await?;
    let applied = query_strings(client, "SELECT version FROM public.schema_migrations").await?;
    let pending = MIGRATIONS
        .iter()
        .filter(|(v, ..)| !applied.iter().any(|d| d == v));
    if let Some(highest) = applied.iter().max()
        && let Some((_, name, _)) = pending.clone().find(|(v, ..)| *v < highest.as_str())
    {
        return Err(Error::MigrationBelow(name, highest.clone()));
    }
    // Migrations 0002, 0003 and 0015 grant to the role honcho, which 0204 drops. The first-start script no longer
    // makes it, so a store that begins at 0002 gets one that cannot log in for as long as those grants need it.
    if pending.clone().any(|(v, ..)| *v == "0002") {
        let role = "DO $$ BEGIN IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'honcho') THEN CREATE ROLE honcho NOLOGIN; END IF; END $$";
        client.batch_execute(role).await?;
    }
    for &(version, name, sql) in pending {
        let tx = client.transaction().await?;
        tx.batch_execute(sql).await?;
        tx.execute(
            "INSERT INTO public.schema_migrations (version, name) VALUES ($1, $2)",
            &[&version, &name],
        )
        .await?;
        tx.commit().await?;
        // Reset session state such as search_path so migrations match separate psql runs.
        client.batch_execute("RESET ALL").await?;
        println!("Applied store migration {name}.");
    }
    Ok(())
}

/// The way back when every passkey is lost: whoever runs commands on the server may turn the check off without one.
async fn passkey_off() -> Result<(), Error> {
    let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
    let by = serde_json::json!({"kind": "cli", "principal": "owner", "device": "local"});
    let written = store
        .shared(async |tx| settings::passkey_approvals_off(tx, &by).await)
        .await?;
    match written {
        SettingsWrite::Written { .. } => println!("approvals need no passkey"),
        SettingsWrite::Stale { .. } => unreachable!("the settings are read under their lock"),
        SettingsWrite::Invalid(faults) => return Err(Error::Settings(faults)),
    }
    Ok(())
}

/// One line, `<LINA agent>\t<watch agent>\t<name>` with an unset one empty, or nothing before the person is set.
async fn person_show(client: &Client) -> Result<(), Error> {
    let sql = "SELECT coalesce(lina_agent, ''), coalesce(watch_agent, ''), coalesce(name, '') FROM world.person";
    if let Some(row) = client.query_opt(sql, &[]).await? {
        let (lina, watch, name): (String, String, String) = (row.get(0), row.get(1), row.get(2));
        println!("{lina}\t{watch}\t{name}");
    }
    Ok(())
}

async fn responsibility_list(store: &Store) -> Result<(), Error> {
    let areas = store
        .shared(async |tx| responsibilities::list_areas(tx).await)
        .await?;
    for area in areas {
        let default = area.default_agent.as_deref().unwrap_or("-");
        let agents = area.agents.join(",");
        let keywords = area.keywords.join(",");
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            area.area, area.scope, area.label, default, agents, keywords
        );
    }
    Ok(())
}

async fn responsibility_set(
    client: &mut Client,
    area: &str,
    agent: &str,
    flags: &[&str],
) -> Result<(), Error> {
    let mut scope: Option<&str> = None;
    let mut label: Option<&str> = None;
    let mut keywords: Option<Vec<String>> = None;
    let mut make_default: Option<bool> = None;
    let mut i = 0;
    while i < flags.len() {
        match flags[i] {
            "--default" => {
                make_default = Some(true);
                i += 1;
            }
            "--backup" => {
                make_default = Some(false);
                i += 1;
            }
            "--scope" => {
                let value = *flags.get(i + 1).ok_or(Error::Usage)?;
                scope = Some(value);
                i += 2;
            }
            "--label" => {
                let value = *flags.get(i + 1).ok_or(Error::Usage)?;
                label = Some(value);
                i += 2;
            }
            "--keywords" => {
                let value = *flags.get(i + 1).ok_or(Error::Usage)?;
                keywords = Some(value.split(',').map(str::to_owned).collect());
                i += 2;
            }
            _ => return Err(Error::Usage),
        }
    }
    let req = responsibilities::SetRequest {
        area,
        scope,
        label,
        keywords: keywords.as_deref(),
        agent_id: agent,
        make_default,
    };
    let view = responsibilities::assign(client, &req)
        .await
        .map_err(|e| Error::Storage(e.to_string()))?;
    println!(
        "{}",
        serde_json::to_string(&view).map_err(|e| Error::Storage(e.to_string()))?
    );
    Ok(())
}

async fn responsibility_remove(
    client: &mut Client,
    area: &str,
    agent: &str,
    flags: &[&str],
) -> Result<(), Error> {
    let mut scope: Option<&str> = None;
    parse_pairs(flags, |flag, value| match flag {
        "--scope" => {
            scope = Some(value);
            Ok(())
        }
        _ => Err(Error::Usage),
    })?;
    let removed = responsibilities::remove(client, area, scope, agent)
        .await
        .map_err(|e| Error::Storage(e.to_string()))?;
    println!("{removed}");
    Ok(())
}

async fn messages_rhythm(room: &str, flags: &[&str]) -> Result<(), Error> {
    let (mut weeks, mut session_gap_hours) = (12, 6);
    parse_pairs(flags, |flag, value| {
        let value = value
            .parse::<u16>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or(Error::Usage)?;
        match flag {
            "--weeks" => weeks = value,
            "--session-gap-hours" => session_gap_hours = value,
            _ => return Err(Error::Usage),
        }
        Ok(())
    })?;
    let ask = rhythm::Ask {
        room,
        weeks,
        session_gap_hours,
        now: SystemTime::now().into(),
    };
    let found = rhythm::rhythm(&owner_client().await?, &ask).await?;
    println!("{found:#}");
    Ok(())
}

async fn person_set(client: &mut Client, flags: &[&str]) -> Result<(), Error> {
    if flags.is_empty() {
        return Err(Error::Usage);
    }
    let mut change = assignments::Change::default();
    parse_pairs(flags, |flag, value| {
        if value.is_empty() {
            return Err(Error::Usage);
        }
        match flag {
            "--lina-agent" => change.lead = Some(value),
            "--todo-agent" => change.todo_agent = Some(Some(value)),
            "--watch-agent" => change.watch_agent = Some(Some(value)),
            "--timezone" => change.timezone = Some(value),
            "--name" => change.name = Some(value),
            _ => return Err(Error::Usage),
        }
        Ok(())
    })?;
    let lv = if change.agents().next().is_some() {
        levels().await
    } else {
        agent::Levels::default()
    };
    let tx = client.transaction().await?;
    assignments::save(&tx, &change, &lv)
        .await
        .map_err(|error| match error {
            assignments::SaveError::Fault(assignments::Fault::NotActive(id)) => Error::NoAgent(id),
            assignments::SaveError::Postgres(error) => Error::Postgres(error),
            fault => Error::Storage(fault.to_string()),
        })?;
    tx.commit().await?;
    Ok(())
}

async fn data_lines(owner: &mut ClientWrapper) -> Result<(), Error> {
    let sql = "SELECT c.agent_id, c.conversation_id FROM talk.conversations AS c \
        WHERE NOT EXISTS (SELECT FROM talk.session_lines AS l WHERE l.conversation_id = c.conversation_id) \
        ORDER BY c.agent_id, c.created_at, c.conversation_id";
    let (mut written, mut stale) = (0, 0);
    for row in &owner.query(sql, &[]).await? {
        let session = lines::Conversation {
            agent: AgentId::new(row.get::<_, String>(0)),
            id: row.get(1),
        };
        let tx = owner.transaction().await?;
        set_agent(&tx, session.agent.as_str()).await?;
        let img = before::image(&tx, session.id, None).await?;
        let seeded = lines::seed(&tx, &session, &img.lines).await?;
        tx.commit().await?;
        if !seeded {
            continue;
        }
        written += 1;
        stale += usize::from(img.stale);
        let emptied = match img.emptied {
            0 => String::new(),
            n => format!(", {n} call arguments not a JSON object sent as {{}}"),
        };
        println!(
            "{} {} {}: {} lines, {}{emptied}",
            session.agent.as_str(),
            session.id,
            if img.goal { "goal" } else { "app" },
            img.lines.len(),
            if img.summary {
                "from the summary block"
            } else {
                "from the start"
            },
        );
    }
    println!(
        "{written} conversations written, {stale} of them with a stale summary block left out"
    );
    Ok(())
}

async fn machine_invite(name: &str, flags: &[&str]) -> Result<(), Error> {
    let (mut keeper, mut core, mut roles) = (None, None, Vec::new());
    parse_pairs(flags, |flag, value| {
        match flag {
            "--keeper" => keeper = Some(value),
            "--core" => core = Some(value),
            "--role" => {
                let role = serde_json::from_value(value.into());
                roles.push(role.map_err(|e| Error::InvalidRoster(format!("--role: {e}")))?);
            }
            _ => return Err(Error::Usage),
        }
        Ok(())
    })?;
    let (keeper, core) = keeper.zip(core).ok_or(Error::Usage)?;
    let roles: Option<&[roster::Role]> = (!roles.is_empty()).then_some(&roles);
    let code = nodes::invite_code();
    let (store, keeper) = (
        Store::connect(&required("LINA_STORE_DSN")?, 1).await?,
        AgentId::new(keeper),
    );
    let (life, by) = (nodes::INVITE_LIFE, serde_json::json!({"kind": "cli"}));
    store
        .shared(async |tx| {
            nodes::machine_invite_as(tx, name, &keeper, &code, life, roles, &by).await
        })
        .await?
        .map_err(|refused| match refused {
            nodes::NotInvited::Name => nodes::UpdateError::InvalidName.into(),
            nodes::NotInvited::Joined => Error::NodeJoined(name.to_owned()),
            nodes::NotInvited::Roles(faults) => Error::InvalidRoster(roster::faults_text(&faults)),
        })?;
    println!("lina-node join {core} {code}");
    Ok(())
}

fn roster_rev(text: &str) -> Result<i32, Error> {
    roster::parse_rev(text).ok_or(Error::Usage)
}

fn print_roster(revision: &roster::Revision, machines: &serde_json::Value) {
    let document = serde_json::json!({"revision": revision, "machines": machines});
    println!("{document:#}");
}

/// Each entry with its node beside it. A node's live capacity is known only to the running server.
async fn roster_list() -> Result<(), Error> {
    let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
    let (revision, machines) = store
        .shared(async |tx| Ok((roster::current(tx).await?, nodes::machines(tx).await?)))
        .await?;
    let view = roster::view(&revision, &machines);
    print_roster(&revision, &serde_json::json!(view));
    Ok(())
}

async fn roster_show(rev: Option<&str>) -> Result<(), Error> {
    let rev = rev.map(roster_rev).transpose()?;
    let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
    let revision = store
        .shared(async |tx| match rev {
            Some(rev) => roster::revision(tx, rev).await,
            None => roster::current(tx).await.map(Some),
        })
        .await?
        .ok_or(Error::NoRosterRevision)?;
    print_roster(&revision, &serde_json::json!(revision.machines));
    Ok(())
}

async fn roster_history(count: &str) -> Result<(), Error> {
    let count: u32 = count.parse().map_err(|_| Error::Usage)?;
    let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
    let revisions = store
        .shared(async |tx| roster::history(tx, count.into()).await)
        .await?;
    println!("{:#}", serde_json::json!(revisions));
    Ok(())
}

async fn roster_write(file: Option<&str>, flags: &[&str]) -> Result<(), Error> {
    let (mut base, mut reason, mut restore) = (None, None, None);
    parse_pairs(flags, |flag, value| {
        match flag {
            "--base" => base = Some(roster_rev(value)?),
            "--reason" => reason = Some(value),
            "--restore" if file.is_none() => restore = Some(roster_rev(value)?),
            _ => return Err(Error::Usage),
        }
        Ok(())
    })?;
    let (base, reason) = base.zip(reason).ok_or(Error::Usage)?;
    let machines: Option<serde_json::Value> = file
        .map(|path| {
            let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
            serde_json::from_str(&text).map_err(|e| e.to_string())
        })
        .transpose()
        .map_err(|e| Error::InvalidRoster(format!("could not read the list of machines: {e}")))?;
    let edit = machines
        .as_ref()
        .map_or(roster::Edit::Undo(restore), roster::Edit::Replace);
    let by = serde_json::json!({"kind": "cli"});
    let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
    match store
        .shared(async |tx| roster::edit(tx, base, edit, &by, reason).await)
        .await?
    {
        roster::Written::Written(revision) => {
            print_roster(&revision, &serde_json::json!(revision.machines));
            Ok(())
        }
        roster::Written::Stale(newest) => Err(Error::StaleRoster(newest.rev)),
        roster::Written::UnknownRevision => Err(Error::NoRosterRevision),
        roster::Written::Invalid(faults) => Err(Error::InvalidRoster(roster::faults_text(&faults))),
    }
}

fn parse_os_only(value: &str) -> Result<bool, Error> {
    match value {
        "true" | "on" => Ok(true),
        "false" | "off" => Ok(false),
        _ => Err(Error::Usage),
    }
}

async fn machine_set(name: &str, flags: &[&str]) -> Result<(), Error> {
    if flags.is_empty() {
        return Err(Error::Usage);
    }
    let (mut new_name, mut keeper, mut os_only) = (None, None, None);
    parse_pairs(flags, |flag, value| {
        match flag {
            "--name" if new_name.is_none() => new_name = Some(value),
            "--keeper" if keeper.is_none() => keeper = Some(AgentId::new(value)),
            "--os-only" if os_only.is_none() => os_only = Some(parse_os_only(value)?),
            _ => return Err(Error::Usage),
        }
        Ok(())
    })?;
    let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
    let updated = store
        .shared(async |tx| {
            let by = serde_json::json!({"kind": "cli"});
            nodes::machine_update(tx, name, new_name, keeper.as_ref(), os_only, &by).await
        })
        .await??;
    println!("{}", serde_json::json!(updated));
    Ok(())
}

async fn machine_remove(name: &str, renew: bool) -> Result<(), Error> {
    let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
    let change = store
        .shared(async |tx| nodes::machine_remove(tx, name, renew).await)
        .await?
        .ok_or_else(|| Error::NodeNotFound(name.to_owned()))?;
    println!("{}", serde_json::json!(change));
    Ok(())
}

async fn machine_probe(name: &str) -> Result<(), Error> {
    let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
    let outcome = nodes::probe(&store, name, nodes::PROBE_WAIT).await??;
    println!("{}", serde_json::json!(outcome));
    if !matches!(outcome, nodes::ProbeOutcome::Passed { .. }) {
        return Err(Error::NodeUnproven(name.to_owned()));
    }
    Ok(())
}

async fn routine_set(agent: &str, name: &str, flags: &[&str]) -> Result<(), Error> {
    let mut change = RoutineChange::default();
    parse_pairs(flags, |flag, value| {
        match flag {
            "--cron" => change.cron = Some(value),
            "--zone" => change.zone = Some(value),
            "--check-script" => change.check_script = Some(value),
            "--builtin-check" => {
                change.builtin_check = Some(lina_core::scheduler::BuiltinCheck::parse_cli(value)?);
            }
            "--prompt" => change.prompt = Some(value),
            "--occurrence-key" => change.occurrence_key = Some(value),
            "--volunteered" => {
                change.volunteered = Some(match value {
                    "true" => true,
                    "false" => false,
                    _ => return Err(Error::Usage),
                });
            }
            "--promised-report-at" => {
                change.promised_report_at = Some(
                    chrono::DateTime::parse_from_rfc3339(value)
                        .map_err(|_| Error::Usage)?
                        .to_utc(),
                );
            }
            "--stop-condition" => change.stop_condition = Some(value),
            "--state" => change.on = Some(switch(value)?),
            _ => return Err(Error::Usage),
        }
        Ok(())
    })?;
    let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
    routine::set(
        &store,
        &AgentId::new(agent),
        name,
        change,
        SystemTime::now().into(),
    )
    .await??;
    Ok(())
}

async fn secrets_check(flags: &[&str]) -> Result<(), Error> {
    let &["--secrets", vault] = flags else {
        return Err(Error::Usage);
    };
    let op = op(Account {
        vault: vault.to_owned(),
        token: Secret::from(required("LINA_SECRETS_TOKEN")?),
    });
    println!("items {}", op.list(None).await?.len());
    let vaults = op.vaults().await?;
    if vaults > 1 {
        println!("vaults {vaults}");
    }
    Ok(())
}

async fn intake_file(agent: &str, flags: &[&str]) -> Result<(), Error> {
    use lina_core::intake::{self, IntakeRequest, OutsideNotice, Source};

    let mut source = Source::Owner;
    let mut request_key: Option<String> = None;
    let mut sender = String::new();
    let mut text = String::new();
    let mut file_path: Option<String> = None;
    let mut thread_key: Option<String> = None;
    let mut reply_to: Option<Uuid> = None;
    let mut from_conversation = None;
    let mut channel: Option<String> = None;
    let mut when: Option<String> = None;
    let mut source_id: Option<String> = None;

    parse_pairs(flags, |flag, value| match flag {
        "--source" => {
            source = Source::parse(value).ok_or(Error::Usage)?;
            Ok(())
        }
        "--key" => {
            request_key = Some(value.to_owned());
            Ok(())
        }
        "--from-conversation" => {
            from_conversation = Some(Uuid::parse_str(value).map_err(|_| Error::Usage)?);
            Ok(())
        }
        "--sender" => {
            sender = value.to_owned();
            Ok(())
        }
        "--text" => {
            text = value.to_owned();
            Ok(())
        }
        "--file" => {
            file_path = Some(value.to_owned());
            Ok(())
        }
        "--thread" => {
            thread_key = Some(value.to_owned());
            Ok(())
        }
        "--reply-to" => {
            reply_to = Some(Uuid::parse_str(value).map_err(|_| Error::Usage)?);
            Ok(())
        }
        "--channel" => {
            channel = Some(value.to_owned());
            Ok(())
        }
        "--when" => {
            when = Some(value.to_owned());
            Ok(())
        }
        "--source-id" => {
            source_id = Some(value.to_owned());
            Ok(())
        }
        _ => Err(Error::Usage),
    })?;

    if let Some(path) = file_path {
        let content = std::fs::read_to_string(&path)
            .map_err(|e| Error::Storage(format!("could not read {path}: {e}")))?;
        text = content;
    }

    let request_key = request_key.unwrap_or_else(|| format!("cli:{}", Uuid::new_v4()));
    let outside = if source == Source::Outside {
        Some(OutsideNotice {
            who: sender.clone(),
            when: when.ok_or(Error::Usage)?,
            what: text.clone(),
            source_id: source_id.ok_or(Error::Usage)?,
            channel,
            thread_key: thread_key.clone(),
            is_bot: false,
        })
    } else {
        None
    };

    let request = IntakeRequest {
        request_key,
        agent: agent.to_owned(),
        source,
        sender,
        text,
        outside,
        reply_to,
        thread_key,
        is_bot: false,
        kind: None,
        size: None,
    };

    let store = Store::connect(&required("LINA_STORE_DSN")?, 2).await?;
    let config = store
        .shared(async |tx| intake::load_config(tx).await)
        .await?;
    let decision = if let Some(from) = from_conversation {
        intake::send_from(&store, &request, &config, from).await
    } else {
        let model = if config.model_enabled {
            magpie().ok().map(|m| m.recording(store.clone()))
        } else {
            None
        };
        intake::receive_with_model(&store, &request, &config, model.as_ref()).await
    }
    .map_err(|e| Error::Storage(e.to_string()))?;
    println!(
        "{}",
        serde_json::to_string_pretty(&decision).map_err(|e| Error::Storage(e.to_string()))?
    );
    Ok(())
}

async fn intake_status(args: &[&str]) -> Result<(), Error> {
    use lina_core::intake;

    let (target, flags) = match args {
        [first, rest @ ..] if !first.starts_with("--") => (Some(*first), rest),
        rest => (None, rest),
    };
    let mut id: Option<Uuid> = None;
    let mut key: Option<String> = None;
    let mut timezone = "UTC".to_owned();
    parse_pairs(flags, |flag, value| match flag {
        "--id" => {
            id = Some(Uuid::parse_str(value).map_err(|_| Error::Usage)?);
            Ok(())
        }
        "--key" => {
            key = Some(value.to_owned());
            Ok(())
        }
        "--timezone" => {
            timezone = value.to_owned();
            Ok(())
        }
        _ => Err(Error::Usage),
    })?;
    let store = Store::connect(&required("LINA_STORE_DSN")?, 2).await?;
    let delivery = store
        .shared(async |tx| {
            if let Some(lookup_id) = id {
                intake::delivery_status(tx, lookup_id).await
            } else if let (Some(target_agent), Some(message_id)) = (target, key.as_deref()) {
                intake::delivery_status_by_message(tx, target_agent, message_id).await
            } else {
                Ok(None)
            }
        })
        .await?;
    let Some(delivery) = delivery else {
        return Err(Error::Storage("delivery not found".into()));
    };
    let status_line = delivery.status_line(&timezone);
    let mut payload = serde_json::to_value(&delivery).map_err(|e| Error::Storage(e.to_string()))?;
    payload["status_line"] = serde_json::Value::String(status_line);
    println!(
        "{}",
        serde_json::to_string_pretty(&payload).map_err(|e| Error::Storage(e.to_string()))?
    );
    Ok(())
}

async fn consult_open(specialist: &str, flags: &[&str]) -> Result<(), Error> {
    use lina_core::intake;
    use lina_core::talk::consult::{self, ConsultReason, ConsultSource, ConsultationTrigger};
    use std::time::{Duration, UNIX_EPOCH};

    let mut sender: Option<String> = None;
    let mut from_conversation: Option<Uuid> = None;
    let mut thread_key: Option<String> = None;
    let mut request_key: Option<String> = None;
    let mut question: Option<String> = None;
    let mut criterion: Option<String> = None;
    let mut stop_boundary: Option<String> = None;
    let mut trigger = ConsultationTrigger::Consult(ConsultReason::SpecialistExpertise);
    let mut sources_path: Option<String> = None;
    let mut deadline_at = None;

    parse_pairs(flags, |flag, value| match flag {
        "--sender" => {
            sender = Some(value.to_owned());
            Ok(())
        }
        "--from-conversation" => {
            from_conversation = Some(Uuid::parse_str(value).map_err(|_| Error::Usage)?);
            Ok(())
        }
        "--thread" => {
            thread_key = Some(value.to_owned());
            Ok(())
        }
        "--key" => {
            request_key = Some(value.to_owned());
            Ok(())
        }
        "--question" => {
            question = Some(value.to_owned());
            Ok(())
        }
        "--criterion" => {
            criterion = Some(value.to_owned());
            Ok(())
        }
        "--stop" => {
            stop_boundary = Some(value.to_owned());
            Ok(())
        }
        "--reason" => {
            trigger = match value {
                "self_verifiable" => ConsultationTrigger::SelfVerifiable,
                "different_evidence" => {
                    ConsultationTrigger::Consult(ConsultReason::DifferentEvidence)
                }
                "specialist_expertise" => {
                    ConsultationTrigger::Consult(ConsultReason::SpecialistExpertise)
                }
                "independent_check" => {
                    ConsultationTrigger::Consult(ConsultReason::IndependentCheck)
                }
                "shared_constraint" => {
                    ConsultationTrigger::Consult(ConsultReason::SharedConstraint)
                }
                _ => return Err(Error::Usage),
            };
            Ok(())
        }
        "--sources" => {
            sources_path = Some(value.to_owned());
            Ok(())
        }
        "--deadline-secs" => {
            let secs: u64 = value.parse().map_err(|_| Error::Usage)?;
            deadline_at = Some(UNIX_EPOCH + Duration::from_secs(secs));
            Ok(())
        }
        _ => Err(Error::Usage),
    })?;

    let sources: Vec<ConsultSource> = match sources_path {
        Some(path) => {
            let raw = std::fs::read_to_string(&path)
                .map_err(|e| Error::Storage(format!("could not read {path}: {e}")))?;
            serde_json::from_str(&raw).map_err(|e| Error::Storage(e.to_string()))?
        }
        None => Vec::new(),
    };
    let asker = sender.ok_or(Error::Usage)?;
    let origin_conversation = from_conversation.ok_or(Error::Usage)?;
    let thread_key = thread_key.ok_or(Error::Usage)?;
    let request_key = request_key.unwrap_or_else(|| format!("consult:{}", Uuid::new_v4()));
    let question = question.ok_or(Error::Usage)?;
    let criterion = criterion.ok_or(Error::Usage)?;
    let stop_boundary = stop_boundary.ok_or(Error::Usage)?;

    let store = Store::connect(&required("LINA_STORE_DSN")?, 2).await?;
    let config = store
        .shared(async |tx| intake::load_config(tx).await)
        .await?;
    let (consultation, brief, decision) = consult::open(
        &store,
        &config,
        &consult::OpenRequest {
            trigger,
            request_key: &request_key,
            thread_key: &thread_key,
            asker: &asker,
            specialist,
            origin_conversation,
            question: &question,
            criterion: &criterion,
            stop_boundary: &stop_boundary,
            sources: &sources,
            deadline_at,
        },
    )
    .await
    .map_err(|e| Error::Storage(e.to_string()))?;
    let out = serde_json::json!({
        "consultation": consultation,
        "brief": brief,
        "decision": decision,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&out).map_err(|e| Error::Storage(e.to_string()))?
    );
    Ok(())
}

async fn consult_revise(id: &str, flags: &[&str]) -> Result<(), Error> {
    use lina_core::intake;
    use lina_core::talk::consult::{self, ConsultSource};
    use std::time::{Duration, UNIX_EPOCH};

    let consultation_id = Uuid::parse_str(id).map_err(|_| Error::Usage)?;
    let mut expected_revision: Option<i32> = None;
    let mut request_key: Option<String> = None;
    let mut question: Option<String> = None;
    let mut criterion: Option<String> = None;
    let mut stop_boundary: Option<String> = None;
    let mut sources_path: Option<String> = None;
    let mut deadline_at = None;

    parse_pairs(flags, |flag, value| match flag {
        "--expected-revision" => {
            expected_revision = Some(value.parse().map_err(|_| Error::Usage)?);
            Ok(())
        }
        "--key" => {
            request_key = Some(value.to_owned());
            Ok(())
        }
        "--question" => {
            question = Some(value.to_owned());
            Ok(())
        }
        "--criterion" => {
            criterion = Some(value.to_owned());
            Ok(())
        }
        "--stop" => {
            stop_boundary = Some(value.to_owned());
            Ok(())
        }
        "--sources" => {
            sources_path = Some(value.to_owned());
            Ok(())
        }
        "--deadline-secs" => {
            let secs: u64 = value.parse().map_err(|_| Error::Usage)?;
            deadline_at = Some(UNIX_EPOCH + Duration::from_secs(secs));
            Ok(())
        }
        _ => Err(Error::Usage),
    })?;

    let sources: Vec<ConsultSource> = match sources_path {
        Some(path) => {
            let raw = std::fs::read_to_string(&path)
                .map_err(|e| Error::Storage(format!("could not read {path}: {e}")))?;
            serde_json::from_str(&raw).map_err(|e| Error::Storage(e.to_string()))?
        }
        None => Vec::new(),
    };
    let expected_revision = expected_revision.ok_or(Error::Usage)?;
    let request_key = request_key.unwrap_or_else(|| format!("consult-rev:{}", Uuid::new_v4()));
    let question = question.ok_or(Error::Usage)?;
    let criterion = criterion.ok_or(Error::Usage)?;
    let stop_boundary = stop_boundary.ok_or(Error::Usage)?;

    let store = Store::connect(&required("LINA_STORE_DSN")?, 2).await?;
    let config = store
        .shared(async |tx| intake::load_config(tx).await)
        .await?;
    let (consultation, brief, decision) = consult::revise(
        &store,
        &config,
        &consult::ReviseRequest {
            consultation_id,
            expected_revision,
            request_key: &request_key,
            question: &question,
            criterion: &criterion,
            stop_boundary: &stop_boundary,
            sources: &sources,
            deadline_at,
        },
    )
    .await
    .map_err(|e| Error::Storage(e.to_string()))?;
    let out = serde_json::json!({
        "consultation": consultation,
        "brief": brief,
        "decision": decision,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&out).map_err(|e| Error::Storage(e.to_string()))?
    );
    Ok(())
}

async fn consult_follow_up(id: &str, flags: &[&str]) -> Result<(), Error> {
    use lina_core::intake;
    use lina_core::talk::consult;

    let consultation_id = Uuid::parse_str(id).map_err(|_| Error::Usage)?;
    let mut sender: Option<String> = None;
    let mut from_conversation: Option<Uuid> = None;
    let mut text: Option<String> = None;
    let mut request_key: Option<String> = None;
    parse_pairs(flags, |flag, value| match flag {
        "--sender" => {
            sender = Some(value.to_owned());
            Ok(())
        }
        "--from-conversation" => {
            from_conversation = Some(Uuid::parse_str(value).map_err(|_| Error::Usage)?);
            Ok(())
        }
        "--text" => {
            text = Some(value.to_owned());
            Ok(())
        }
        "--key" => {
            request_key = Some(value.to_owned());
            Ok(())
        }
        _ => Err(Error::Usage),
    })?;
    let sender = sender.ok_or(Error::Usage)?;
    let from_conversation = from_conversation.ok_or(Error::Usage)?;
    let text = text.ok_or(Error::Usage)?;
    let request_key = request_key.unwrap_or_else(|| format!("consult-fu:{}", Uuid::new_v4()));
    let store = Store::connect(&required("LINA_STORE_DSN")?, 2).await?;
    let config = store
        .shared(async |tx| intake::load_config(tx).await)
        .await?;
    let (consultation, decision) = consult::follow_up(
        &store,
        &config,
        consultation_id,
        &request_key,
        &sender,
        from_conversation,
        &text,
    )
    .await
    .map_err(|e| Error::Storage(e.to_string()))?;
    let out = serde_json::json!({
        "consultation": consultation,
        "decision": decision,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&out).map_err(|e| Error::Storage(e.to_string()))?
    );
    Ok(())
}

async fn consult_answer(id: &str, flags: &[&str]) -> Result<(), Error> {
    use lina_core::intake;
    use lina_core::talk::consult::{self, SpecialistReply};

    let consultation_id = Uuid::parse_str(id).map_err(|_| Error::Usage)?;
    let mut question_id: Option<Uuid> = None;
    let mut sender: Option<String> = None;
    let mut from_conversation: Option<Uuid> = None;
    let mut reply_path: Option<String> = None;
    let mut request_key: Option<String> = None;
    parse_pairs(flags, |flag, value| match flag {
        "--question-id" => {
            question_id = Some(Uuid::parse_str(value).map_err(|_| Error::Usage)?);
            Ok(())
        }
        "--sender" => {
            sender = Some(value.to_owned());
            Ok(())
        }
        "--from-conversation" => {
            from_conversation = Some(Uuid::parse_str(value).map_err(|_| Error::Usage)?);
            Ok(())
        }
        "--reply" => {
            reply_path = Some(value.to_owned());
            Ok(())
        }
        "--key" => {
            request_key = Some(value.to_owned());
            Ok(())
        }
        _ => Err(Error::Usage),
    })?;
    let question_id = question_id.ok_or(Error::Usage)?;
    let sender = sender.ok_or(Error::Usage)?;
    let from_conversation = from_conversation.ok_or(Error::Usage)?;
    let reply_path = reply_path.ok_or(Error::Usage)?;
    let raw = std::fs::read_to_string(&reply_path)
        .map_err(|e| Error::Storage(format!("could not read {reply_path}: {e}")))?;
    let reply: SpecialistReply =
        serde_json::from_str(&raw).map_err(|e| Error::Storage(e.to_string()))?;
    if reply.author.trim() != sender.trim() {
        return Err(Error::Storage(
            "reply author must match --sender".to_owned(),
        ));
    }
    let request_key = request_key.unwrap_or_else(|| format!("consult-ans:{}", Uuid::new_v4()));
    let store = Store::connect(&required("LINA_STORE_DSN")?, 2).await?;
    let config = store
        .shared(async |tx| intake::load_config(tx).await)
        .await?;
    let (consultation, decision) = consult::answer(
        &store,
        &config,
        consultation_id,
        question_id,
        &request_key,
        from_conversation,
        &reply,
    )
    .await
    .map_err(|e| Error::Storage(e.to_string()))?;
    let out = serde_json::json!({
        "consultation": consultation,
        "decision": decision,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&out).map_err(|e| Error::Storage(e.to_string()))?
    );
    Ok(())
}

async fn consult_cancel(id: &str, flags: &[&str]) -> Result<(), Error> {
    use lina_core::talk::consult;

    let consultation_id = Uuid::parse_str(id).map_err(|_| Error::Usage)?;
    let mut reason: Option<String> = None;
    parse_pairs(flags, |flag, value| match flag {
        "--reason" => {
            reason = Some(value.to_owned());
            Ok(())
        }
        _ => Err(Error::Usage),
    })?;
    let reason = reason.ok_or(Error::Usage)?;
    let store = Store::connect(&required("LINA_STORE_DSN")?, 2).await?;
    let consultation = consult::cancel(&store, consultation_id, &reason)
        .await
        .map_err(|e| Error::Storage(e.to_string()))?
        .ok_or_else(|| Error::Storage("open consultation not found".into()))?;
    println!(
        "{}",
        serde_json::to_string_pretty(&consultation).map_err(|e| Error::Storage(e.to_string()))?
    );
    Ok(())
}

async fn consult_status(flags: &[&str]) -> Result<(), Error> {
    use lina_core::talk::consult;

    let mut id: Option<Uuid> = None;
    let mut thread: Option<String> = None;
    parse_pairs(flags, |flag, value| match flag {
        "--id" => {
            id = Some(Uuid::parse_str(value).map_err(|_| Error::Usage)?);
            Ok(())
        }
        "--thread" => {
            thread = Some(value.to_owned());
            Ok(())
        }
        _ => Err(Error::Usage),
    })?;
    let store = Store::connect(&required("LINA_STORE_DSN")?, 2).await?;
    let consultation = store
        .shared(async |tx| {
            if let Some(cid) = id {
                consult::load(tx, cid).await
            } else if let Some(tk) = thread.as_deref() {
                consult::load_by_thread(tx, tk).await
            } else {
                Ok(None)
            }
        })
        .await?
        .ok_or_else(|| Error::Storage("consultation not found".into()))?;
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default();
    let mut payload =
        serde_json::to_value(&consultation).map_err(|e| Error::Storage(e.to_string()))?;
    payload["status"] = serde_json::to_value(consultation.status_at(now_secs))
        .map_err(|e| Error::Storage(e.to_string()))?;
    println!(
        "{}",
        serde_json::to_string_pretty(&payload).map_err(|e| Error::Storage(e.to_string()))?
    );
    Ok(())
}

async fn consult_recheck(id: &str) -> Result<(), Error> {
    use lina_core::talk::consult;

    let consultation_id = Uuid::parse_str(id).map_err(|_| Error::Usage)?;
    let store = Store::connect(&required("LINA_STORE_DSN")?, 2).await?;
    let recheck = consult::recheck_for_current_owner(&store, consultation_id, |_, _| true)
        .await
        .map_err(|e| Error::Storage(e.to_string()))?;
    let out = serde_json::json!({
        "consultation_id": recheck.consultation_id,
        "goal_id": recheck.goal_id,
        "former_owner": recheck.former_owner,
        "current_owner": recheck.current_owner,
        "goal_transferred": recheck.goal_transferred,
        "readable_sources": recheck.readable_sources,
        "missing_checks": recheck.missing_checks,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&out).map_err(|e| Error::Storage(e.to_string()))?
    );
    Ok(())
}

async fn intake_eval(flags: &[&str]) -> Result<(), Error> {
    use lina_core::intake::{IntakeConfig, eval};

    let mut sample: Option<PathBuf> = None;
    let mut models: Vec<String> = Vec::new();
    let mut reasoning_effort = "low".to_owned();
    let mut config_path: Option<PathBuf> = None;
    let mut output_dir: Option<PathBuf> = None;
    let mut eval_agent = eval::DEFAULT_EVAL_AGENT.to_owned();

    parse_pairs(flags, |flag, value| match flag {
        "--sample" => {
            sample = Some(PathBuf::from(value));
            Ok(())
        }
        "--model" => {
            if value.trim().is_empty() {
                return Err(Error::Usage);
            }
            models.push(value.trim().to_owned());
            Ok(())
        }
        "--reasoning-effort" => {
            reasoning_effort = value.to_owned();
            Ok(())
        }
        "--config" => {
            config_path = Some(PathBuf::from(value));
            Ok(())
        }
        "--output" => {
            output_dir = Some(PathBuf::from(value));
            Ok(())
        }
        "--agent" => {
            if value.trim().is_empty() {
                return Err(Error::Usage);
            }
            eval_agent = value.trim().to_owned();
            Ok(())
        }
        _ => Err(Error::Usage),
    })?;

    let sample_path = sample.ok_or(Error::Usage)?;
    let items = eval::load_sample(&sample_path).map_err(|e| Error::Storage(e.to_string()))?;
    let config: IntakeConfig = match config_path {
        Some(path) => {
            let raw = std::fs::read_to_string(&path)
                .map_err(|e| Error::Storage(format!("could not read {}: {e}", path.display())))?;
            serde_json::from_str(&raw)
                .map_err(|e| Error::Storage(format!("invalid intake config JSON: {e}")))?
        }
        None => IntakeConfig::default(),
    };
    let gateway = if models.is_empty() {
        None
    } else {
        Some(recording_magpie().await?)
    };
    let agent = AgentId::new(eval_agent);
    let sample_label = sample_path.display().to_string();
    let opts = eval::EvaluateOptions {
        sample_path: Some(&sample_label),
        config: &config,
        reasoning_effort: &reasoning_effort,
        eval_agent: &agent,
    };
    let output = eval::evaluate(&items, gateway.as_ref(), &models, &opts).await;
    if let Some(dir) = output_dir {
        eval::write_outputs(&dir, &output).map_err(|e| Error::Storage(e.to_string()))?;
    }
    print!("{}", eval::format_markdown(&output.report));
    Ok(())
}

async fn intake_record(report: &Path) -> Result<(), Error> {
    use lina_core::intake::eval;

    let report = eval::load_report(report).map_err(|e| Error::Storage(e.to_string()))?;
    eval::record(&mut owner_client().await?, &report)
        .await
        .map_err(|e| Error::Storage(e.to_string()))
}

async fn storage_withdrawals(folder: &Path) -> Result<(), Error> {
    // The sign-ins that were ended are known from there only, and the default folder can be another server's.
    let home = set_home().ok_or(Error::Unset("LINA_HOME"))?;
    let kept = withdrawals::sync(&mut owner_store().await?, folder, &home).await?;
    println!(
        "{} forgotten, {} exclusions and {} rooms left out, known through {}",
        kept.forgotten.len(),
        kept.excluded.len(),
        kept.left_out.len(),
        kept.through.format("%F %H:%M:%S UTC")
    );
    Ok(())
}

/// For a store that was put back in its own place, with the files and repositories left as they are: restore.sh of the
/// install command goes back to an earlier release this way, before it starts the server.
async fn storage_reapply(folder: &Path) -> Result<(), Error> {
    let refused = |why: String| Error::Storage(format!("{why}. Nothing was applied"));
    let kept = withdrawals::read(folder)?.ok_or_else(|| {
        refused(format!(
            "{} is not in {}",
            withdrawals::FILE,
            folder.display()
        ))
    })?;
    let mut client = owner_store().await?;
    let store = client
        .query_one(
            "SELECT (SELECT max(version) FROM public.schema_migrations), installation_id FROM public.installation",
            &[],
        )
        .await?;
    let (schema, installation): (String, Uuid) = (store.get(0), store.get(1));
    if MIGRATIONS.last().is_none_or(|(v, ..)| *v != schema) {
        return Err(refused(format!(
            "the store is of migration {schema}, which is not this lina-core's"
        )));
    }
    if installation != kept.installation {
        return Err(refused(format!(
            "{} is another installation's",
            withdrawals::FILE
        )));
    }
    let tx = client.transaction().await?;
    close_mcp_installs(&tx).await?;
    tx.commit().await?;
    // The store is the dump as it was put back: this command migrates nothing.
    let settings_at = withdrawals::settings_at(&client).await?;
    let applied = kept
        .apply(&mut client, withdrawals::Brain::Kept, settings_at)
        .await?;
    println!(
        "withdrawals since the backup: {} forgotten, {} exclusions, {} rooms left out, {} access revoked, known through {}",
        applied.forgotten,
        applied.excluded,
        applied.left_out,
        applied.revoked,
        kept.through.format("%F %H:%M:%S UTC")
    );
    if applied.no_passkey_left {
        println!("{}", withdrawals::NO_PASSKEY_LEFT);
    }
    Ok(())
}

async fn channels_backfill() -> Result<(), Error> {
    let owner = OwnerStore::connect(owner_config()?, 1).await?;
    println!("lina-core: {}", backfill::import(&owner).await?);
    for (source, account, count) in backfill::unclaimed(&owner).await? {
        match account {
            Some(name) => println!(
                "lina-core: {count} stored {source} messages name the account {name}, which is not connected, and stay out"
            ),
            None => {
                println!("lina-core: {count} stored {source} messages name no account and stay out")
            }
        }
    }
    Ok(())
}

async fn turn_failure(client: &Client, id: &str) -> Result<(), Error> {
    let missing = || Error::NoFailedTurn(id.to_owned());
    let turn = Uuid::parse_str(id).map_err(|_| missing())?;
    let (cause, error) = lina_core::talk::queries::turn_failure(client, turn)
        .await?
        .ok_or_else(missing)?;
    println!("{cause}: {error}");
    Ok(())
}

async fn run(args: &[&str]) -> Result<(), Error> {
    match args {
        ["--version"] => {
            println!("lina-core {}", lina_core::VERSION);
            Ok(())
        }
        ["data", "lines"] => data_lines(&mut owner_store().await?).await,
        ["data", "read-back", flags @ ..] => read_back::run(flags).await,
        ["data", "report", file, flags @ ..] => data_report::run(file, flags).await,
        ["machine", "list"] => roster_list().await,
        ["machine", "show"] => roster_show(None).await,
        ["machine", "show", rev] => roster_show(Some(rev)).await,
        ["machine", "history"] => roster_history("20").await,
        ["machine", "history", count] => roster_history(count).await,
        ["machine", "edit", file, flags @ ..] => roster_write(Some(file), flags).await,
        ["machine", "undo", flags @ ..] => roster_write(None, flags).await,
        ["node", "invite", name, flags @ ..] => machine_invite(name, flags).await,
        ["node", "set", name, flags @ ..] => machine_set(name, flags).await,
        ["node", "remove", name] => machine_remove(name, false).await,
        ["node", "renew", name] => machine_remove(name, true).await,
        ["node", "probe", name] => machine_probe(name).await,
        ["migrate"] => migrate_run(&mut owner_client().await?).await,
        ["agent", "list"] => Ok(agent::list(&owner_client().await?, &levels().await).await?),
        ["agent", "set", id, flags @ ..] => {
            let settings = agent::Settings::parse(flags).ok_or(Error::Usage)?;
            let lv = if settings.sets_model_or_effort() {
                levels().await
            } else {
                agent::Levels::default()
            };
            agent::set(
                &mut owner_client().await?,
                id,
                &settings,
                &lv,
                agent::Apply::Upsert,
            )
            .await?;
            Ok(())
        }
        ["keep", "channels", "pass", c, m, at, n] => {
            Ok(channels::passes::good(&owner_client().await?, c, m, at, n).await?)
        }
        ["keep", "channels", "failed", c, m, at, code] => {
            Ok(channels::passes::failed(&owner_client().await?, c, m, at, code).await?)
        }
        ["keep", "channels", "held", c, m] => {
            Ok(channels::passes::held(&owner_client().await?, c, m).await?)
        }
        ["keep", "channels", "lift", c, m] => {
            Ok(channels::passes::lift(&owner_client().await?, c, m).await?)
        }
        ["keep", "channels", "leave-out", c, a, r] => {
            Ok(channels::intake::leave_out(&mut owner_client().await?, c, a, r).await?)
        }
        ["keep", "channels", "collector-name", c, a, name] => {
            Ok(channels::backfill::name(&mut owner_client().await?, c, a, name).await?)
        }
        ["goals", "grade", set, runs, output] => Ok(grade::grade(grade::Grade {
            set: PathBuf::from(set),
            runs: PathBuf::from(runs),
            output: PathBuf::from(output),
            model: recording_magpie().await?,
        })
        .await?),
        ["keep", "channels", "backfill"] => channels_backfill().await,
        ["keep", "channels", export] => {
            let mut owner = owner_store().await?;
            channels::intake::keep(&mut owner, export).await?;
            Ok(people::propose(&mut owner).await?)
        }
        ["judge", "check", args @ ..] => judge_check(args).await,
        ["korean", "eval", args @ ..] => korean_eval(args),
        ["library", args @ ..] => library(args),
        ["keep", spool] => Ok(keep::keep(&mut owner_client().await?, spool).await?),
        ["passkey", "off"] => passkey_off().await,
        ["messages", "rhythm", room, flags @ ..] => messages_rhythm(room, flags).await,
        ["person", "show"] => person_show(&owner_client().await?).await,
        ["person", "set", flags @ ..] => person_set(&mut owner_client().await?, flags).await,
        ["responsibility", "list"] => {
            let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
            responsibility_list(&store).await
        }
        ["responsibility", "set", area, agent, flags @ ..] => {
            responsibility_set(&mut owner_client().await?, area, agent, flags).await
        }
        ["responsibility", "remove", area, agent, flags @ ..] => {
            responsibility_remove(&mut owner_client().await?, area, agent, flags).await
        }
        ["roster", "answer", pair, answer] => {
            let pair = pair.parse().map_err(|_| Error::Usage)?;
            let answer = people::Answer::parse(answer).ok_or(Error::Usage)?;
            Ok(people::answer(&mut owner_store().await?, pair, answer).await?)
        }
        ["roster", "split", c, a] => Ok(people::split(&mut owner_store().await?, c, a).await?),
        ["reembed"] => {
            let store = Store::connect(&required("LINA_STORE_DSN")?, 2).await?;
            let model = magpie()?.recording(store.clone());
            lina_core::memory::reembed::run(
                &mut owner_client().await?,
                &store,
                &model.embedding(),
                lina_core::world::read::served,
            )
            .await
            .map_err(|error| Error::Storage(error.to_string()))
        }
        ["routine", "set", agent, name, flags @ ..] => routine_set(agent, name, flags).await,
        ["secrets", "check", flags @ ..] => secrets_check(flags).await,
        ["serve", flags @ ..] => serve(flags).await,
        ["storage", "backup", folder, flags @ ..] => storage_backup::run(folder, flags).await,
        ["storage", "check", flags @ ..] => storage_check::run(flags).await,
        ["storage", "list", folder] => storage_list(Path::new(folder)),
        ["storage", "reapply", folder] => storage_reapply(Path::new(folder)).await,
        ["storage", "restore", folder, day, flags @ ..] => {
            storage_restore::run(folder, day, flags).await
        }
        ["storage", "schedule", args @ ..] => storage_schedule::run(args).await,
        ["storage", "withdrawals", folder] => storage_withdrawals(Path::new(folder)).await,
        ["goal", "receipt", id] => {
            let id = Uuid::parse_str(id).map_err(|_| Error::Usage)?;
            let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
            let receipt = lina_core::serve::goal_receipt(&store, lina_core::goals::GoalId(id))
                .await?
                .ok_or(Error::NoGoal(id))?;
            println!("{receipt}");
            Ok(())
        }
        ["intake", "file", agent, flags @ ..] => intake_file(agent, flags).await,
        ["intake", "status", flags @ ..] => intake_status(flags).await,
        ["intake", "eval", flags @ ..] => intake_eval(flags).await,
        ["intake", "record", report] => intake_record(Path::new(report)).await,
        ["consult", "open", specialist, flags @ ..] => consult_open(specialist, flags).await,
        ["consult", "revise", id, flags @ ..] => consult_revise(id, flags).await,
        ["consult", "follow-up", id, flags @ ..] => consult_follow_up(id, flags).await,
        ["consult", "answer", id, flags @ ..] => consult_answer(id, flags).await,
        ["consult", "cancel", id, flags @ ..] => consult_cancel(id, flags).await,
        ["consult", "status", flags @ ..] => consult_status(flags).await,
        ["consult", "recheck", id] => consult_recheck(id).await,
        ["forge", "recheck", id] => {
            let id = Uuid::parse_str(id).map_err(|_| Error::Usage)?;
            let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
            let run = lina_core::goals::RunId(id);
            let unsent = store
                .shared(async |tx| {
                    let asked = lina_core::forge::ci::rerun(tx, run).await?;
                    let last = lina_core::forge::ci::newest(tx, run).await?;
                    Ok(if asked { Ok(()) } else { Err(last) })
                })
                .await?;
            unsent.map_err(|last| match last {
                Some(last) => Error::UnsentOutsideCheck(Box::new(last)),
                None => Error::NoOutsideCheck(id),
            })
        }
        ["turn", "failure", id] => turn_failure(&owner_client().await?, id).await,
        ["review", "validate", args @ ..] => review_validate(args).await,
        ["review", "score", args @ ..] => review_score(args).await,
        ["voice", "blind", "prepare", args @ ..] => voice_blind_prepare(args).await,
        ["voice", "blind", "score", args @ ..] => voice_blind_score(args).await,
        ["voice", "check", args @ ..] => voice_check(args).await,
        _ => Err(Error::Usage),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    panics::abort_on_panic();
    let args: Option<Vec<String>> = env::args_os()
        .skip(1)
        .map(|a| a.into_string().ok())
        .collect();
    if let Some([flag, name, id, deadline]) = args.as_deref()
        && flag == "--routine-check"
    {
        use lina_core::scheduler::{Decision, supervised_check};
        return match (id.parse(), deadline.parse()) {
            (Ok(id), Ok(deadline))
                if supervised_check(name, id, deadline).await == Decision::Skip =>
            {
                ExitCode::SUCCESS
            }
            _ => ExitCode::FAILURE,
        };
    }
    if let Some([flag, name, id, deadline]) = args.as_deref()
        && flag == "--duty-check"
    {
        let (Ok(id), Ok(deadline)) = (id.parse(), deadline.parse()) else {
            return ExitCode::FAILURE;
        };
        let checked = lina_core::scheduler::supervised_duty_check(name, id, deadline).await;
        let (said, code) = match &checked {
            Ok(output) => (output.as_slice(), ExitCode::SUCCESS),
            Err(why) => (why.as_bytes(), ExitCode::FAILURE),
        };
        return match std::io::Write::write_all(&mut std::io::stdout(), said) {
            Ok(()) => code,
            Err(_) => ExitCode::FAILURE,
        };
    }
    let res = match args {
        Some(args) => run(&args.iter().map(String::as_str).collect::<Vec<_>>()).await,
        None => Err(Error::Usage),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // tokio-postgres keeps the server's message in the source chain.
            let msg = iter::successors(error.source(), |&c| c.source())
                .fold(error.to_string(), |m, c| format!("{m}: {c}"));
            eprintln!("lina-core: {msg}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[rustfmt::skip]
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

    struct Cleanup { dir: PathBuf, pids: Vec<i32> }

    impl Drop for Cleanup {
        fn drop(&mut self) {
            for &pid in &self.pids {
                if !gone(pid) && let Some(pid) = Pid::from_raw(pid) { let _ = kill_process(pid, Signal::KILL); }
            }
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn gone(pid: i32) -> bool {
        let zombie = fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|s| s.rsplit(')').next().is_some_and(|r| r.trim_start().starts_with('Z')));
        zombie || test_kill_process(Pid::from_raw(pid).unwrap()).is_err()
    }

    #[test]
    fn secrets_are_on_only_with_the_vault_and_its_token() {
        for (vault, token, missing) in [
            (None, Some("a-token"), "no --secrets"),
            (None, None, "no --secrets"),
            (Some("vault"), None, "no LINA_SECRETS_TOKEN"),
            (Some("vault"), Some(""), "no LINA_SECRETS_TOKEN"),
        ] {
            let expected = format!("lina-core: {missing}: every secrets operation answers secrets_off");
            assert_eq!(account(vault, token.map(str::to_owned)).err(), Some(expected.as_str()));
        }
        assert_eq!(account(Some("vault"), Some("a-token".into())).unwrap().vault, "vault");
    }

    #[tokio::test]
    async fn losing_core_lock_terminates_running_engine_trees() {
        let dir = std::env::temp_dir().join(format!("lina-core-lock-loss-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let home = dir.join("home");
        fs::create_dir_all(&home).unwrap();
        let pid_file = dir.join("child.pid");
        let mut cleanup = Cleanup { dir: dir.clone(), pids: Vec::new() };
        let mut launch = Launch::new(PathBuf::from("/bin/sh"), dir, home);
        launch.args = vec![
            "-c".into(),
            "sleep 60 </dev/null >/dev/null 2>&1 & printf '%s\\n' \"$!\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\" && printf '{\"type\":\"hello\",\"version\":1}\\n' && printf '{\"type\":\"line\",\"line\":\"ready\"}\\n' && while IFS= read -r _; do :; done".into(),
            "dummy-engine".into(), pid_file.clone().into_os_string(),
        ];
        let open = Open {
            system_prompt: String::new(), subagent_prompt: None, tools: vec![], models: vec![], model: String::new(),
            effort: Effort::None, session: "lock-loss-test".into(), mcp_servers: vec![],
            tool_limit: 60, result_max: 1_000, env: CommandEnv::default(), write: None, round_limit: None,
            subagents: lina_core::talk::subagent::LIMITS, agents: vec![], edit: Default::default(), compaction: false, worker_activity: false, worker_commands: false, browser: None, request_ids: false, async_jobs: false, code_kernel: None, takes_over: false,
        };
        let (handle, mut reports) = start(open, Vec::new(), launch).unwrap();
        let engine_pid = i32::try_from(handle.pid().expect("engine pid")).unwrap();
        cleanup.pids.push(engine_pid);

        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(report) = reports.recv().await {
                match report {
                    Report::Event(Event::Line(l)) if l == "ready" => return,
                    Report::Event(_) => {}
                    Report::End(end) => panic!("engine ended before lock loss: {}", end.name()),
                }
            }
            panic!("engine emits ready line");
        }).await.expect("engine did not become ready in time");

        let child_pid: i32 = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(text) = fs::read_to_string(&pid_file) && let Ok(pid) = text.trim().parse() { return pid; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("child pid file did not appear in time");
        cleanup.pids.push(child_pid);
        assert!(!gone(engine_pid) && !gone(child_pid));

        let result = serve_until_stop(
            future::pending::<std::io::Result<()>>(),
            future::ready(StoreError::LockLost),
            future::pending::<Option<()>>(),
            future::pending::<Option<()>>(),
        ).await;
        assert!(matches!(result, Err(Error::Store(StoreError::LockLost))), "expected LockLost error, got {result:?}");

        let by = Instant::now() + Duration::from_secs(2);
        while !(gone(engine_pid) && gone(child_pid)) && Instant::now() < by {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(gone(engine_pid), "engine {engine_pid} survived CoreLock loss");
        assert!(gone(child_pid), "engine child {child_pid} survived CoreLock loss");
        drop(handle);
    }
}
