//! The node registry, part of the shared core platform (ARCHITECTURE.md, core domain rules): hashed invite codes and
//! tokens, polls, reported tools and facts, failing tools, sign-in and restart asks, the node list and the machine
//! roster. It owns `public.nodes`, `public.node_asks`, `public.node_probes` and `public.machine_roster`, and reaches a domain only through that domain's code.
//! Which node a run goes to is goals' dispatch (`goals::run_claim`).

pub mod baseline;
pub mod copies;
pub mod outbound;
mod probe;
pub mod roster;
pub(crate) mod window;
pub(crate) mod withdrawn;

pub use probe::{
    GivenProbe, PROBE_WAIT, ProbeError, ProbeId, ProbeOutcome, ProbeReport, probe, probe_ask,
    probe_end, probe_give, probe_outcome,
};

use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use serde::Serialize;
use tokio_postgres::types::ToSql;

use crate::events;
use crate::goals::{self, activity::privacy};
use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::{Notice, incident_known, incident_open, incident_over, notice_add};

const ASKED_OF: &str =
    "SELECT m.node_id, jsonb_typeof(m.tools) = 'object' AND (m.tools ? $2 OR m.failing ? $2)
    FROM public.nodes m WHERE m.name = $1 AND m.removed_at IS NULL";
const ASK: &str = "INSERT INTO public.node_asks (ask_id, node_id, action, target, dispatched_at)
    VALUES ($1, $2, $3, $4, CASE WHEN $5 THEN statement_timestamp() END)
    ON CONFLICT (node_id, action, target) WHERE ended_at IS NULL DO NOTHING";
/// Invalid states match no row instead of failing a CHECK constraint, which would log raw target/state text.
const END: &str = "UPDATE public.node_asks a SET state = $4, ended_at = now()
    FROM public.nodes m
    WHERE m.node_id = a.node_id AND m.name = $1 AND m.removed_at IS NULL
      AND a.action = $2 AND a.target = $3 AND a.ended_at IS NULL
      AND $4 ~ '^[a-z_]{1,32}$' AND $4 <> 'started'
    RETURNING a.node_id";
const INVITE: &str =
    "INSERT INTO public.nodes (node_id, name, keeper, join_code_sha256, join_until)
    VALUES ($1, $2, $3, sha256(convert_to($4, 'UTF8')), now() + make_interval(secs => $5))
    ON CONFLICT (name) WHERE removed_at IS NULL DO UPDATE SET keeper = EXCLUDED.keeper,
        join_code_sha256 = EXCLUDED.join_code_sha256, join_until = EXCLUDED.join_until
    WHERE public.nodes.token_sha256 IS NULL
    RETURNING node_id";
const PENDING: &str = "SELECT node_id FROM public.nodes
    WHERE join_code_sha256 = sha256(convert_to($1, 'UTF8')) AND join_until > now() AND removed_at IS NULL";
const JOIN: &str = "UPDATE public.nodes
    SET join_code_sha256 = NULL, join_until = NULL, token_sha256 = sha256(convert_to($2, 'UTF8')),
        seen_current = false
    WHERE join_code_sha256 = sha256(convert_to($1, 'UTF8')) AND join_until > now() AND removed_at IS NULL
    RETURNING node_id, name";
const SEEN: &str = "UPDATE public.nodes m SET seen_at = CASE WHEN $3 THEN now() ELSE m.seen_at END,
        seen_current = $3 OR m.seen_current, tools = report.tools,
        contact_at = CASE WHEN $3 THEN now() ELSE m.contact_at END,
        last_live = CASE WHEN $3 THEN $4 ELSE m.last_live END
    FROM (SELECT coalesce(jsonb_object_agg(tool, '{}'::jsonb), '{}') AS tools
          FROM unnest($2::text[]) AS tool) AS report
    WHERE m.node_id = $1 AND ($3 OR m.tools IS DISTINCT FROM report.tools)";
/// What an offline node still shows after a core restart, for a live report whose contact is not stored: at most one write
/// in five minutes, since a node polls every few seconds and the running core holds the newest report in memory. Whether
/// a node is silent is counted from `seen_at` alone.
const LAST_LIVE: &str = "UPDATE public.nodes SET last_live = $2, contact_at = now()
    WHERE node_id = $1 AND (contact_at IS NULL OR contact_at <= now() - interval '5 minutes')";
const NAME: &str = "SELECT name FROM public.nodes WHERE node_id = $1";
/// Whether the newest roster has an entry for the node `$node` that meets the condition.
macro_rules! in_roster {
    ($node:literal, $($holds:literal),+) => {
        concat!(
            "EXISTS (SELECT FROM (SELECT machines FROM public.machine_roster ORDER BY rev DESC LIMIT 1) newest,
                jsonb_array_elements(newest.machines) entry
            WHERE entry->>'name' = ",
            $node,
            ".name AND ",
            $($holds),+,
            ")"
        )
    };
}

/// Only the helper controls the screen of a user computer (docs/ARCHITECTURE.md, Services), so the node beside the
/// server there offers no screen rights to runs, whatever the OS granted it.
const FACTS: &str = concat!(
    "UPDATE public.nodes n SET facts = told.facts
    FROM (SELECT $2::jsonb || CASE WHEN ",
    in_roster!("n", "entry->'roles' ? 'user_computer'"),
    " THEN '{\"permissions\": []}'::jsonb ELSE '{}'::jsonb END AS facts
        FROM public.nodes n WHERE n.node_id = $1) told
    WHERE n.node_id = $1 AND n.facts IS DISTINCT FROM told.facts"
);
/// Preserves existing `since`; call before `machine_seen` so `tools` still reflects previously working tools.
const FAILING: &str = "WITH next AS (
        SELECT m.node_id, m.failing AS was, m.tools AS working, (
            SELECT coalesce(jsonb_object_agg(f->>'tool', jsonb_build_object(
                'kind', f->'kind', 'exit_code', f->'exit_code', 'tail', f->'tail',
                'since', coalesce(m.failing->(f->>'tool')->'since',
                                  to_jsonb(floor(extract(epoch FROM now()))::bigint)))), '{}')
            FROM jsonb_array_elements($2) AS f) AS failing
        FROM public.nodes m WHERE m.node_id = $1)
    UPDATE public.nodes m SET failing = next.failing FROM next
    WHERE m.node_id = next.node_id AND m.failing IS DISTINCT FROM next.failing
    RETURNING m.name, m.keeper, (
        SELECT coalesce(jsonb_agg(jsonb_build_object(
            'tool', t.key, 'kind', t.value->'kind', 'exit_code', t.value->'exit_code',
            'since', t.value->'since') ORDER BY t.key), '[]')
        FROM jsonb_each(next.failing) AS t
        WHERE NOT next.was ? t.key AND next.working ? t.key)";
const REMOVE: &str = "UPDATE public.nodes
    SET withdrawn_tokens = array_remove(array_append(withdrawn_tokens, token_sha256), NULL),
        token_sha256 = NULL, seen_current = false, last_live = NULL, contact_at = NULL,
        join_code_sha256 = sha256(convert_to($2, 'UTF8')),
        join_until = CASE WHEN $2 IS NOT NULL THEN now() + make_interval(secs => $3) END,
        removed_at = CASE WHEN $2 IS NULL THEN now() END
    WHERE name = $1 AND removed_at IS NULL RETURNING node_id, seen_at";
/// The last contact outlives this core, and marks the node as heard under its current token. After a restart the stored
/// report can be newer than the stored contact, and the person is told the newer time.
const QUIET: &str = "UPDATE public.nodes SET seen_at = $2, seen_current = true
    WHERE node_id = $1 AND token_sha256 IS NOT NULL AND removed_at IS NULL
    RETURNING name, keeper, seen_at, greatest(seen_at, contact_at)";
const CONTACT: &str = "SELECT seen_at FROM public.nodes WHERE node_id = $1";
const JOINED: &str = "SELECT node_id FROM public.nodes
    WHERE name = $1 AND token_sha256 IS NOT NULL AND removed_at IS NULL";
const OWN: &str = "SELECT name, coalesce(facts->>'hostname', ''), node_id FROM public.nodes
    WHERE token_sha256 IS NOT NULL AND removed_at IS NULL ORDER BY name";
const BY_TOKEN: &str = "SELECT node_id FROM public.nodes
    WHERE token_sha256 = sha256(convert_to($1, 'UTF8')) AND removed_at IS NULL";

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Facts {
    pub os: Os,
    pub arch: String,
    pub cpus: u32,
    pub memory: u64,
    #[serde(default)]
    pub gpus: Vec<Gpu>,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default, skip_serializing_if = "Grants::unchecked")]
    pub grants: Grants,
    /// None from a node too old to say it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allocation: Option<Allocation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unconfined: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_setup: Vec<String>,
    pub slots: u32,
    #[serde(default = "one_slot")]
    pub gpu_slots: u32,
    pub steady: bool,
    pub fast_link: bool,
    /// The name the machine gives itself, which an `ssh` target may name it by (lina#614); empty from a node too old to
    /// say it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hostname: String,
    /// When true, the node accepts only tasks whose joined needs explicitly require its OS (lina#1059).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub os_only: bool,
    /// When true, the node runs on the machine that hosts the LINA server and watches the person's activity there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub beside_server: bool,
    /// The node has a browser host and can hold signed-in browser profiles (lina#168).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub browser: bool,
}

fn one_slot() -> u32 {
    1
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Apple,
}

impl GpuVendor {
    pub fn as_str(self) -> &'static str {
        match self {
            GpuVendor::Nvidia => "nvidia",
            GpuVendor::Amd => "amd",
            GpuVendor::Apple => "apple",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Gpu {
    pub index: u32,
    pub memory: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<GpuVendor>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    ScreenRecording,
    Accessibility,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Permissions(Vec<Grant>);

impl Permissions {
    pub fn new(screen_recording: bool, accessibility: bool) -> Self {
        let mut grants = Vec::new();
        if screen_recording {
            grants.push(Grant::ScreenRecording);
        }
        if accessibility {
            grants.push(Grant::Accessibility);
        }
        Self(grants)
    }
}

/// What the node measured of each permission. None is "not checked", which `Permissions` cannot tell from "denied".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Grants {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_recording: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accessibility: Option<bool>,
    /// A browser that LINA's workers can use on this node. No node measures it yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<bool>,
}

impl Grants {
    fn unchecked(&self) -> bool {
        *self == Self::default()
    }

    pub fn held(self) -> Permissions {
        Permissions::new(
            self.screen_recording == Some(true),
            self.accessibility == Some(true),
        )
    }
}

/// How the node separates the runs it takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Allocation {
    ContainerSlots,
    AccountSlots,
    WholeDevice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Os {
    Linux,
    Macos,
}

impl Os {
    pub fn as_str(self) -> &'static str {
        match self {
            Os::Linux => "linux",
            Os::Macos => "macos",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Ask<'a> {
    Restart { service: &'a str },
    SignIn { tool: &'a str },
    CodexDevice(Uuid),
}

impl<'a> Ask<'a> {
    fn row(self) -> (&'static str, &'a str) {
        match self {
            Ask::Restart { service } => ("restart", service),
            Ask::SignIn { tool } => ("sign-in", tool),
            Ask::CodexDevice(_) => ("sign-in", "codex"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    Started,
    Open,
    NoMachine,
    RunActive,
    NoTool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    NoStart,
    Version,
    Timeout,
    NoToken,
    Sandbox,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Failure {
    #[serde(default)]
    pub kind: FailureKind,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub tail: String,
}

impl Failure {
    /// The most bytes a node keeps of what the tool printed. A node of an older version keeps one to four more.
    pub const TAIL_MAX: usize = 1996;
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct FailingTool {
    pub tool: String,
    #[serde(flatten)]
    pub failure: Failure,
}

/// How long an invite code can be used to join.
pub const INVITE_LIFE: Duration = Duration::from_secs(600);

/// A fresh single-use join code: 16 random bytes in hex.
pub fn invite_code() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system random source");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Why a name got no invite.
#[derive(Debug)]
pub enum NotInvited {
    Name,
    Joined,
    /// The roles given do not stack with the rest of the roster.
    Roles(Vec<roster::Fault>),
}

/// The core's own invite, with no roles given: `None` when it was refused.
pub async fn machine_invite(
    tx: &Transaction<'_>,
    name: &str,
    keeper: &AgentId,
    code: &str,
    valid: Duration,
) -> Result<Option<MachineId>, StoreError> {
    let by = json!({"kind": "core"});
    Ok(machine_invite_as(tx, name, keeper, code, valid, None, &by)
        .await?
        .ok())
}

/// Replaces a pending code, gives a reused name a new node ID, and creates or reuses the name's roster entry. A
/// refused invite writes nothing.
pub async fn machine_invite_as(
    tx: &Transaction<'_>,
    name: &str,
    keeper: &AgentId,
    code: &str,
    valid: Duration,
    roles: Option<&[roster::Role]>,
    by: &Value,
) -> Result<Result<MachineId, NotInvited>, StoreError> {
    let name = name.trim();
    if !roster::valid_name(name) {
        return Ok(Err(NotInvited::Name));
    }
    lock(tx).await?;
    if joined(tx, name).await?.is_some() {
        return Ok(Err(NotInvited::Joined));
    }
    let faults = roster::invited(tx, name, roles, by).await?;
    if !faults.is_empty() {
        return Ok(Err(NotInvited::Roles(faults)));
    }
    let params: [&(dyn ToSql + Sync); 5] = [
        &Uuid::new_v4(),
        &name,
        &keeper.as_str(),
        &code,
        &valid.as_secs_f64(),
    ];
    let machine: Uuid = tx.query_one(INVITE, &params).await?.get(0);
    event(tx, machine).await?;
    Ok(Ok(MachineId(machine)))
}

fn valid_code(code: &str) -> bool {
    (1..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The node an unused join code was made for.
async fn pending(tx: &Transaction<'_>, code: &str) -> Result<Option<MachineId>, StoreError> {
    if !valid_code(code) {
        return Ok(None);
    }
    Ok(tx
        .query_opt(PENDING, &[&code])
        .await?
        .map(|row| MachineId(row.get(0))))
}

/// The node whose join is refused for its version, or `None` for a code that opens nothing. The code stays good, so the
/// same command joins after the upgrade.
pub(crate) async fn machine_join_refused(
    tx: &Transaction<'_>,
    code: &str,
) -> Result<Option<MachineId>, StoreError> {
    let machine = pending(tx, code).await?;
    if let Some(machine) = machine {
        lock(tx).await?;
        event(tx, machine.0).await?;
    }
    Ok(machine)
}

pub async fn machine_join(
    tx: &Transaction<'_>,
    code: &str,
    token: &str,
) -> Result<Option<MachineId>, StoreError> {
    if pending(tx, code).await?.is_none() {
        return Ok(None);
    }
    lock(tx).await?;
    let Some(row) = tx.query_opt(JOIN, &[&code, &token]).await? else {
        return Ok(None);
    };
    let id = row.get(0);
    roster::joined(tx, row.get(1)).await?;
    event(tx, id).await?;
    Ok(Some(MachineId(id)))
}

/// The node of this name, when it has joined and was not removed.
pub async fn joined(tx: &Transaction<'_>, name: &str) -> Result<Option<MachineId>, StoreError> {
    let row = tx.query_opt(JOINED, &[&name.trim()]).await?;
    Ok(row.map(|r| MachineId(r.get(0))))
}

/// One of the person's own machines: the names an `ssh` target may give it, and its node when it has one.
struct Own {
    names: Vec<String>,
    node: Option<MachineId>,
}

async fn own(tx: &Transaction<'_>) -> Result<Vec<Own>, StoreError> {
    let joined: std::collections::HashMap<String, (String, Uuid)> = tx
        .query(OWN, &[])
        .await?
        .iter()
        .map(|r| (r.get(0), (r.get(1), r.get(2))))
        .collect();
    let machines = roster::current(tx).await?.machines;
    Ok(machines
        .into_iter()
        .filter(|entry| entry.lifecycle.active())
        .map(|entry| {
            let node = joined.get(&entry.name);
            let names = [
                Some(entry.name),
                node.map(|(hostname, _)| hostname.clone()),
                entry.identity.network_name,
                entry.identity.address,
            ];
            Own {
                names: names
                    .into_iter()
                    .flatten()
                    .filter(|n| !n.is_empty())
                    .collect(),
                node: node.map(|(_, id)| MachineId(*id)),
            }
        })
        .collect())
}

/// The names an `ssh` target may give one of the person's own machines (lina#614): of each machine in use in the
/// roster, its name, the hostname its node reported, and its network name and address. This says whose the machine is
/// and never what may run on it.
pub async fn own_hosts(tx: &Transaction<'_>) -> Result<Vec<String>, StoreError> {
    Ok(own(tx).await?.into_iter().flat_map(|m| m.names).collect())
}

/// The names among `own_hosts` of the machines with a joined node. A plain copy with `scp` or `rsync` runs without
/// approval only to these (lina#574): on a daily device it could write over the person's files.
pub(crate) async fn node_hosts(tx: &Transaction<'_>) -> Result<Vec<String>, StoreError> {
    let machines = own(tx).await?.into_iter();
    Ok(machines
        .filter(|m| m.node.is_some())
        .flat_map(|m| m.names)
        .collect())
}

pub(crate) async fn ssh_machine(
    tx: &Transaction<'_>,
    host: &str,
) -> Result<Option<MachineId>, StoreError> {
    let mut named = own(tx)
        .await?
        .into_iter()
        .filter(|m| crate::permissions::policy::command::own_host(host, &m.names));
    let first = named.next();
    Ok(first
        .filter(|_| named.next().is_none())
        .and_then(|m| m.node))
}

pub(crate) async fn lock_snapshot_registration(
    tx: &Transaction<'_>,
    machine: MachineId,
) -> Result<(), StoreError> {
    tx.query_one(
        "SELECT node_id FROM public.nodes WHERE node_id=$1 FOR SHARE",
        &[&machine.0],
    )
    .await?;
    Ok(())
}

pub(crate) async fn try_lock_snapshot_cleanup(
    tx: &Transaction<'_>,
    machine: MachineId,
) -> Result<Option<String>, StoreError> {
    let sql = "SELECT keeper FROM public.nodes WHERE node_id=$1 AND removed_at IS NULL
        FOR UPDATE SKIP LOCKED";
    Ok(tx
        .query_opt(sql, &[&machine.0])
        .await?
        .map(|row| row.get(0)))
}

pub(crate) async fn last_polls(
    tx: &Transaction<'_>,
    contacts: Option<&Contacts>,
) -> Result<PollTimes, StoreError> {
    let mut times = PollTimes {
        ids: vec![],
        seen: vec![],
        reported: vec![],
        revoked: vec![],
    };
    let sql = "SELECT node_id, CASE WHEN seen_current THEN seen_at END,
        token_sha256 IS NOT NULL AND removed_at IS NULL FROM public.nodes";
    for row in tx.query(sql, &[]).await? {
        let id = row.get(0);
        if let Some(all) = contacts
            && !row.get::<_, bool>(2)
        {
            if all.contains_key(&id) {
                times.revoked.push(MachineId(id));
            }
            continue;
        }
        let stored: Option<SystemTime> = row.get(1);
        let report = contacts.and_then(|all| all.get(&id));
        times.ids.push(id);
        times.seen.push(match report {
            Some((at, true)) => Some(*at),
            _ => stored,
        });
        times.reported.push(contacts.is_none() || report.is_some());
    }
    Ok(times)
}

pub(crate) type Contacts = std::collections::HashMap<Uuid, (SystemTime, bool)>;

pub(crate) struct PollTimes {
    pub ids: Vec<Uuid>,
    pub seen: Vec<Option<SystemTime>>,
    pub reported: Vec<bool>,
    pub revoked: Vec<MachineId>,
}

pub async fn machine_seen(
    tx: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    facts: &Facts,
) -> Result<(), StoreError> {
    machine_report(tx, machine, tools, facts, None, true, false).await
}

pub(crate) async fn machine_report(
    tx: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    facts: &Facts,
    live: Option<Value>,
    takes: bool,
    news: bool,
) -> Result<(), StoreError> {
    lock(tx).await?;
    let mut stored = serde_json::to_value(facts).expect("facts are strings, numbers and booleans");
    if !takes {
        stored["no_new_work"] = json!(true);
    }
    let last: Option<SystemTime> = tx.query_one(CONTACT, &[&machine.0]).await?.get(0);
    let returned = heard_again(tx, machine, last).await?;
    // Routine live reports stay in memory. The first one of a registration or a core is kept, or a node that falls
    // silent before the core restarts would have no contact to count from. One that changes the node's version limit
    // is news too and is kept with it.
    let keep = live.is_none() || news || returned;
    tx.execute(SEEN, &[&machine.0, &tools, &keep, &live])
        .await?;
    if let Some(live) = live.filter(|_| !keep) {
        tx.execute(LAST_LIVE, &[&machine.0, &live]).await?;
    }
    // A renewed machine can report identical facts, and so can one that gets no new work after an upgrade. Clients
    // still need a refresh.
    if tx.execute(FACTS, &[&machine.0, &stored]).await? > 0 || news {
        let row = tx.query_one(NAME, &[&machine.0]).await?;
        roster::settled(tx, row.get(0), facts).await?;
        event(tx, machine.0).await?;
    }
    Ok(())
}

/// One silence of a node: it is named by the stored contact it began at, which a restart keeps.
fn quiet_key(machine: Uuid, contact: SystemTime) -> String {
    let at = DateTime::<Utc>::from(contact).timestamp_micros();
    format!("node_quiet:{machine}:{at}")
}

/// Ends the incident of the silence that began at `contact`, if one was recorded.
async fn heard_again(
    tx: &Transaction<'_>,
    machine: MachineId,
    contact: Option<SystemTime>,
) -> Result<bool, StoreError> {
    match contact {
        Some(at) => incident_over(tx, &quiet_key(machine.0, at)).await,
        None => Ok(false),
    }
}

/// Records one incident for each joined node, busy or idle, that was last heard longer than `silence` ago.
pub async fn nodes_record_quiet(
    tx: &Transaction<'_>,
    now: SystemTime,
    silence: Duration,
) -> Result<(), StoreError> {
    record_quiet_with_contacts(tx, now, silence, None).await
}

/// `heard` is what this core heard and how long it has listened without a gap. A contact can lie before a time in which
/// no core listened, so this core first misses every node for all of `silence` itself.
pub(crate) async fn record_quiet_with_contacts(
    tx: &Transaction<'_>,
    now: SystemTime,
    silence: Duration,
    heard: Option<(&Contacts, Duration)>,
) -> Result<(), StoreError> {
    lock(tx).await?;
    let times = last_polls(tx, heard.map(|(contacts, _)| contacts)).await?;
    let missed = heard.is_none_or(|(_, listened)| listened > silence);
    for (id, seen) in times.ids.into_iter().zip(times.seen) {
        let Some(contact) = seen.filter(|at| *at + silence < now && missed) else {
            continue;
        };
        if incident_known(tx, &quiet_key(id, contact)).await? {
            continue;
        }
        let Some(row) = tx.query_opt(QUIET, &[&id, &contact]).await? else {
            continue;
        };
        let (name, keeper, contact, heard): (String, String, SystemTime, SystemTime) =
            (row.get(0), row.get(1), row.get(2), row.get(3));
        let sentence = format!(
            "The node {name} has stopped answering. Its last recorded contact was {} UTC. Work that was running on it \
             is recovered separately.",
            DateTime::<Utc>::from(heard).format("%Y-%m-%d %H:%M")
        );
        incident_open(
            tx,
            &AgentId::new(keeper),
            &quiet_key(id, contact),
            &sentence,
        )
        .await?;
    }
    Ok(())
}

/// Records failing tools for a poll; tools that just stopped working emit one keeper notice. Call before `machine_seen`.
pub async fn machine_tools(
    tx: &Transaction<'_>,
    machine: MachineId,
    failing: &[FailingTool],
) -> Result<(), StoreError> {
    lock(tx).await?;
    let mut failing = failing.to_vec();
    for tail in failing.iter_mut().map(|tool| &mut tool.failure.tail) {
        // A node of an older version sends the end of the output as it was printed.
        let cut = tail.len() > Failure::TAIL_MAX;
        *tail = privacy::masked_end(tail, cut, Failure::TAIL_MAX);
    }
    let failing = serde_json::to_value(failing).expect("failures are strings and numbers");
    let Some(row) = tx.query_opt(FAILING, &[&machine.0, &failing]).await? else {
        return Ok(());
    };
    event(tx, machine.0).await?;
    let (name, keeper, began): (String, String, Value) = (row.get(0), row.get(1), row.get(2));
    if began.as_array().is_some_and(|tools| !tools.is_empty()) {
        let data = json!({"machine": name, "tools": began});
        notice_add(tx, &AgentId::new(keeper), Notice::ToolFailing(&data), None).await?;
    }
    Ok(())
}

#[derive(Serialize)]
pub struct NodeInvite<'a> {
    pub name: &'a str,
    pub code: String,
    pub expires_in: u64,
}

#[derive(Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum NodeChange<'a> {
    Removed {
        recovered_runs: usize,
    },
    Renewed {
        recovered_runs: usize,
        invite: NodeInvite<'a>,
    },
}

#[derive(Serialize)]
pub struct NodeDetails {
    name: String,
    keeper: String,
    os_only: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("no node has this name")]
    NotFound,
    #[error("name must be 1 to 64 characters")]
    InvalidName,
    #[error("no agent has this keeper ID")]
    InvalidKeeper,
    #[error("a node or another machine of the roster already has this name")]
    NameExists,
    #[error("supply a name, keeper, or os_only")]
    Empty,
}

pub async fn machine_update(
    tx: &Transaction<'_>,
    name: &str,
    new_name: Option<&str>,
    new_keeper: Option<&AgentId>,
    os_only: Option<bool>,
    by: &Value,
) -> Result<Result<NodeDetails, UpdateError>, StoreError> {
    let new_name = new_name.map(str::trim);
    if new_name.is_none() && new_keeper.is_none() && os_only.is_none() {
        return Ok(Err(UpdateError::Empty));
    }
    if new_name.is_some_and(|s| !roster::valid_name(s)) {
        return Ok(Err(UpdateError::InvalidName));
    }
    lock(tx).await?;
    let active = "SELECT node_id FROM public.nodes WHERE name = $1 AND removed_at IS NULL";
    let Some(row) = tx.query_opt(active, &[&name]).await? else {
        return Ok(Err(UpdateError::NotFound));
    };
    let id: Uuid = row.get(0);
    if let Some(keeper) = new_keeper
        && (keeper.as_str().is_empty()
            || keeper.as_str().contains('\0')
            || !crate::store::within(tx, keeper, async || {
                crate::world::agent::known_in_scope(tx, keeper).await
            })
            .await?)
    {
        return Ok(Err(UpdateError::InvalidKeeper));
    }
    if let Some(next) = new_name
        && next != name
    {
        if tx.query_opt(active, &[&next]).await?.is_some()
            || roster::current(tx).await?.entry(next).is_some()
        {
            return Ok(Err(UpdateError::NameExists));
        }
        roster::renamed(tx, name, next, by).await?;
    }
    let sql = "UPDATE public.nodes
        SET name = coalesce($2, name),
            keeper = coalesce($3, keeper),
            os_only = coalesce($4, os_only)
        WHERE node_id = $1 RETURNING name, keeper, os_only";
    let updated = tx
        .query_one(
            sql,
            &[&id, &new_name, &new_keeper.map(AgentId::as_str), &os_only],
        )
        .await?;
    event(tx, id).await?;
    Ok(Ok(NodeDetails {
        name: updated.get(0),
        keeper: updated.get(1),
        os_only: updated.get(2),
    }))
}

pub async fn machine_remove<'a>(
    tx: &Transaction<'_>,
    name: &'a str,
    renew: bool,
) -> Result<Option<NodeChange<'a>>, StoreError> {
    Ok(remove_with_id(tx, name, renew, &json!({"kind": "cli"}))
        .await?
        .map(|(_, change)| change))
}

pub(crate) async fn remove_with_id<'a>(
    tx: &Transaction<'_>,
    name: &'a str,
    renew: bool,
    by: &Value,
) -> Result<Option<(MachineId, NodeChange<'a>)>, StoreError> {
    lock(tx).await?;
    let code = renew.then(invite_code);
    let Some(row) = tx
        .query_opt(REMOVE, &[&name, &code, &INVITE_LIFE.as_secs_f64()])
        .await?
    else {
        return Ok(None);
    };
    let id = row.get(0);
    heard_again(tx, MachineId(id), row.get(1)).await?;
    let recovered_runs = goals::runs_recover_revoked(tx, MachineId(id)).await?;
    roster::left(tx, name, renew, by).await?;
    event(tx, id).await?;
    Ok(Some((
        MachineId(id),
        match code {
            Some(code) => NodeChange::Renewed {
                recovered_runs,
                invite: NodeInvite {
                    name,
                    code,
                    expires_in: INVITE_LIFE.as_secs(),
                },
            },
            None => NodeChange::Removed { recovered_runs },
        },
    )))
}

pub async fn machine_by_token(
    tx: &Transaction<'_>,
    token: &str,
) -> Result<Option<MachineId>, StoreError> {
    Ok(tx
        .query_opt(BY_TOKEN, &[&token])
        .await?
        .map(|r| r.get(0))
        .map(MachineId))
}

pub(crate) async fn poll_authorized(
    tx: &Transaction<'_>,
    machine: MachineId,
    token: &str,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    Ok(machine_by_token(tx, token).await? == Some(machine))
}

pub async fn machine_ask(
    tx: &Transaction<'_>,
    name: &str,
    ask: Ask<'_>,
) -> Result<Asked, StoreError> {
    lock(tx).await?;
    let (action, target) = ask.row();
    let Some(row) = tx.query_opt(ASKED_OF, &[&name, &target]).await? else {
        return Ok(Asked::NoMachine);
    };
    let (machine, reported): (Uuid, bool) = (row.get(0), row.get(1));
    // Read after the lock, in the same transaction: a run cannot start or end on the node meanwhile.
    let running = goals::runs_running(tx)
        .await?
        .iter()
        .any(|(node, _)| *node == machine);
    match ask {
        Ask::Restart { .. } if running => return Ok(Asked::RunActive),
        Ask::SignIn { .. } | Ask::CodexDevice(_) if !reported => return Ok(Asked::NoTool),
        Ask::SignIn { .. } | Ask::CodexDevice(_) => {
            expire_sign_ins(tx, Some(MachineId(machine))).await?
        }
        _ => {}
    }
    let (id, skip_browser_dispatch) = match ask {
        Ask::CodexDevice(id) => (id, true),
        _ => (Uuid::new_v4(), false),
    };
    if !(tx
        .execute(
            ASK,
            &[&id, &machine, &action, &target, &skip_browser_dispatch],
        )
        .await?
        > 0)
    {
        return Ok(Asked::Open);
    }
    event(tx, machine).await?;
    Ok(Asked::Started)
}

#[derive(Serialize, serde::Deserialize)]
pub struct SignIn {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub device: bool,
    pub ask: Uuid,
    pub tool: String,
}

#[derive(Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignInReport {
    pub outcome: SignInOutcome,
}

#[derive(Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignInOutcome {
    SignedIn,
    CodexVerified,
    ClaudeVerified,
    SignedOut,
    Unverified,
    CheckFailed,
    Cancelled,
    Failed,
}

pub(crate) async fn expire_sign_ins(
    tx: &Transaction<'_>,
    machine: Option<MachineId>,
) -> Result<(), StoreError> {
    if machine.is_none() {
        if tx.query_opt(
            "SELECT 1 FROM public.node_asks WHERE action = 'sign-in' AND ended_at IS NULL
             AND coalesce(dispatched_at, asked_at) <= statement_timestamp() - interval '10 minutes' LIMIT 1",
            &[],
        ).await?.is_none() {
            return Ok(());
        }
        lock(tx).await?;
    }
    for row in tx
        .query(
            "UPDATE public.node_asks SET state = 'expired', ended_at = statement_timestamp()
             WHERE ($1::uuid IS NULL OR node_id = $1) AND action = 'sign-in' AND ended_at IS NULL
             AND coalesce(dispatched_at, asked_at) <= statement_timestamp() - interval '10 minutes'
             RETURNING node_id",
            &[&machine.map(|id| id.0)],
        )
        .await?
    {
        event(tx, row.get(0)).await?;
    }
    Ok(())
}

pub(crate) async fn cancel_sign_in(
    tx: &Transaction<'_>,
    name: &str,
    ask: Uuid,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let changed = tx
        .query_opt(
            "UPDATE public.node_asks a SET state = 'cancelled', ended_at = statement_timestamp()
         FROM public.nodes m WHERE a.node_id = m.node_id AND m.name = $1 AND m.removed_at IS NULL
         AND a.ask_id = $2 AND a.action = 'sign-in' AND a.ended_at IS NULL
         AND coalesce(a.dispatched_at, a.asked_at) > statement_timestamp() - interval '10 minutes'
         RETURNING a.node_id",
            &[&name, &ask],
        )
        .await?;
    let Some(row) = changed else { return Ok(false) };
    event(tx, row.get(0)).await?;
    Ok(true)
}

pub(crate) async fn active_sign_ins(
    tx: &Transaction<'_>,
    machine: MachineId,
) -> Result<Vec<Uuid>, StoreError> {
    Ok(tx
        .query(
            "SELECT ask_id FROM public.node_asks WHERE node_id = $1 AND action = 'sign-in'
                 AND ended_at IS NULL AND dispatched_at IS NOT NULL",
            &[&machine.0],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

pub(crate) async fn sign_in_give(
    tx: &Transaction<'_>,
    machine: MachineId,
    accepts: bool,
) -> Result<Option<SignIn>, StoreError> {
    expire_sign_ins(tx, Some(machine)).await?;
    if !accepts {
        return Ok(None);
    }
    Ok(tx
        .query_opt(
            "UPDATE public.node_asks SET dispatched_at = statement_timestamp()
        WHERE ask_id = (SELECT ask_id FROM public.node_asks WHERE node_id = $1
        AND action = 'sign-in' AND ended_at IS NULL AND dispatched_at IS NULL
        AND asked_at > statement_timestamp() - interval '10 minutes'
        ORDER BY asked_at, ask_id LIMIT 1) AND dispatched_at IS NULL RETURNING ask_id, target",
            &[&machine.0],
        )
        .await?
        .map(|row| SignIn {
            device: false,
            ask: row.get(0),
            tool: row.get(1),
        }))
}

pub(crate) async fn sign_in_end(
    tx: &Transaction<'_>,
    machine: MachineId,
    ask: Uuid,
    outcome: SignInOutcome,
) -> Result<bool, StoreError> {
    let (state, tool) = match outcome {
        SignInOutcome::CodexVerified => ("verified", Some("codex")),
        SignInOutcome::ClaudeVerified => ("verified", Some("claude")),
        SignInOutcome::SignedIn | SignInOutcome::Unverified => ("unverified", None),
        SignInOutcome::SignedOut => ("signed_out", None),
        SignInOutcome::CheckFailed => ("check_failed", None),
        SignInOutcome::Cancelled => ("cancelled", None),
        SignInOutcome::Failed => ("failed", None),
    };
    if tx
        .execute(
            "UPDATE public.node_asks SET state = $3, ended_at = statement_timestamp()
        WHERE node_id = $1 AND ask_id = $2 AND action = 'sign-in' AND ended_at IS NULL
        AND dispatched_at > statement_timestamp() - interval '10 minutes'
        AND ($4::text IS NULL OR target = $4)",
            &[&machine.0, &ask, &state, &tool],
        )
        .await?
        == 0
    {
        return Ok(false);
    }
    event(tx, machine.0).await?;
    Ok(true)
}

pub async fn machine_ask_end(
    tx: &Transaction<'_>,
    name: &str,
    ask: Ask<'_>,
    state: &str,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let (action, target) = ask.row();
    let Some(machine) = tx
        .query_opt(END, &[&name, &action, &target, &state])
        .await?
        .map(|r| r.get(0))
    else {
        return Ok(false);
    };
    event(tx, machine).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_validators_reject_malformed_codes() {
        let long = "a".repeat(65);
        for (code, ok) in [
            ("0123456789abcdef0123456789abcdef", true),
            ("code-1", true),
            ("", false),
            (long.as_str(), false),
            ("bad code", false),
            ("bad/code", false),
            ("bad\ncode", false),
        ] {
            assert_eq!(valid_code(code), ok, "{code:?}");
        }
    }

    #[test]
    fn gpu_without_vendor_deserializes_for_older_nodes() {
        let legacy: Gpu = serde_json::from_value(json!({"index": 0, "memory": 24564})).unwrap();
        assert_eq!(
            legacy,
            Gpu {
                index: 0,
                memory: 24564,
                vendor: None,
            }
        );
        assert_eq!(
            serde_json::to_value(legacy).unwrap(),
            json!({"index": 0, "memory": 24564})
        );

        let facts: Facts = serde_json::from_value(json!({
            "os": "linux",
            "arch": "x86_64",
            "cpus": 16,
            "memory": 65536,
            "gpus": [{"index": 0, "memory": 24564}],
            "slots": 2,
            "steady": true,
            "fast_link": true
        }))
        .unwrap();
        assert_eq!(facts.gpus, vec![legacy]);
    }

    #[test]
    fn gpu_vendor_round_trips_for_nvidia_amd_and_apple() {
        for (vendor, text) in [
            (GpuVendor::Nvidia, "nvidia"),
            (GpuVendor::Amd, "amd"),
            (GpuVendor::Apple, "apple"),
        ] {
            let gpu = Gpu {
                index: 1,
                memory: 16384,
                vendor: Some(vendor),
            };
            let raw = serde_json::to_value(gpu).unwrap();
            assert_eq!(raw, json!({"index": 1, "memory": 16384, "vendor": text}));
            assert_eq!(serde_json::from_value::<Gpu>(raw).unwrap(), gpu);
            assert_eq!(vendor.as_str(), text);
        }
    }

    #[test]
    fn facts_os_only_defaults_false_and_round_trips_when_true() {
        let base = json!({
            "os": "macos",
            "arch": "aarch64",
            "cpus": 12,
            "memory": 32768,
            "slots": 2,
            "steady": true,
            "fast_link": true
        });
        let legacy: Facts = serde_json::from_value(base.clone()).unwrap();
        assert!(!legacy.os_only);
        assert!(
            serde_json::to_value(&legacy)
                .unwrap()
                .get("os_only")
                .is_none()
        );

        let mut restricted = base;
        restricted["os_only"] = json!(true);
        let parsed: Facts = serde_json::from_value(restricted).unwrap();
        assert!(parsed.os_only);
        assert_eq!(
            serde_json::to_value(&parsed).unwrap()["os_only"],
            json!(true)
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MachineId(pub Uuid);

/// A node change reaches clients as before the registry left the goals domain: source `goals`, kind `machine`
/// (`ChangeEvent` in contracts/openapi/platform.yaml).
const EVENT: &str = "INSERT INTO public.events (source, kind, id) VALUES ('goals', 'machine', $1)";

/// Writers queue on the events lock before any row write, as every domain writer does.
async fn lock(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    Ok(())
}

async fn event(tx: &Transaction<'_>, id: Uuid) -> Result<(), StoreError> {
    tx.execute(EVENT, &[&id.to_string()]).await?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct Machine {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live: Option<Value>,
    pub name: String,
    pub keeper: String,
    pub joined: bool,
    pub reported: bool,
    #[serde(rename = "seenAt")]
    pub seen_at: Option<i64>,
    pub cap: i32,
    pub running: i64,
    pub tools: Value,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub cpus: Option<i32>,
    pub memory: Option<i64>,
    pub steady: Option<bool>,
    #[serde(rename = "fastLink")]
    pub fast_link: Option<bool>,
    pub unconfined: Vec<String>,
    #[serde(rename = "userSetup")]
    pub user_setup: Vec<String>,
    pub gpus: Value,
    /// When the node last passed a probe, cleared by a failed or timed-out one.
    #[serde(rename = "provenAt")]
    pub proven_at: Option<i64>,
    /// When true, the node accepts only tasks whose joined needs explicitly require its OS.
    #[serde(rename = "osOnly")]
    pub os_only: bool,
    /// Why the node gets no new work, by the version it last joined or polled with (`window`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
    /// Each permission as true, false or null (not checked).
    pub grants: Value,
    pub allocation: Option<String>,
    /// The newest report the core knows, with its time: the running core's own, else the stored one.
    #[serde(rename = "lastReport", skip_serializing_if = "Option::is_none")]
    pub last_report: Option<Value>,
}

// A room poll survives a restart. A live report belongs only to the running core.
macro_rules! contact_time {
    ($contacts:literal) => {
        $crate::nodes::contact_time!($contacts, "m.seen_current", "m.joined")
    };
    ($contacts:literal, $stored:literal) => {
        $crate::nodes::contact_time!($contacts, $stored, "m.token_sha256 IS NOT NULL")
    };
    ($contacts:literal, $stored:literal, $joined:literal) => {
        concat!(
            "CASE WHEN ",
            $joined,
            " AND ",
            $contacts,
            "::jsonb ? m.node_id::text THEN (",
            $contacts,
            "->>m.node_id::text)::bigint
            WHEN ",
            $stored,
            " AND (",
            $contacts,
            "::jsonb IS NULL OR m.seen_at >= to_timestamp((",
            $contacts,
            "->>'recorded_since')::double precision))
            THEN floor(extract(epoch FROM m.seen_at))::bigint END"
        )
    };
}
pub(crate) use contact_time;

/// The nodes the person has, each with how many runs are running on it and which GPUs they hold: `$1` and `$2`
/// name the node and the GPU of each running run (`goals::runs_running`).
const MACHINES: &str = concat!("SELECT m.name, m.keeper, m.token_sha256 IS NOT NULL, ", contact_time!("$3", "true"), ",
        coalesce((m.facts->>'slots')::int, 0),
        (SELECT count(*) FROM unnest($1::uuid[]) AS r(node) WHERE r.node = m.node_id),
        CASE WHEN jsonb_typeof(m.tools) = 'object' THEN (
            SELECT coalesce(json_agg(jsonb_build_object(
                'name', k,
                'state', CASE WHEN m.tools ? k AND NOT m.failing ? k THEN 'passing' ELSE 'failing' END,
                'failure', CASE WHEN m.failing ? k THEN json_build_object(
                    'kind', m.failing->k->'kind', 'exitCode', m.failing->k->'exit_code',
                    'tail', m.failing->k->'tail', 'since', m.failing->k->'since') END,
                'signIn', CASE last_result.state WHEN 'verified' THEN 'signed_in'
                    WHEN 'signed_in' THEN 'unverified' ELSE last_result.state END,
                'signingIn', pending.ask_id IS NOT NULL)
                || jsonb_strip_nulls(jsonb_build_object('signInRequest', pending.ask_id,
                    'signInChecked', CASE WHEN last_result.state = 'verified' THEN true END,
                    'missing', CASE WHEN NOT (m.tools ? k OR m.failing ? k) THEN true END))
                ORDER BY k), '[]')
            FROM (SELECT jsonb_object_keys(m.tools) UNION SELECT jsonb_object_keys(m.failing)
                UNION SELECT target FROM public.node_asks WHERE node_id = m.node_id
                    AND action = 'sign-in' AND state = 'failed') AS named(k)
            LEFT JOIN public.node_asks pending ON pending.node_id = m.node_id AND pending.action = 'sign-in'
                AND pending.target = k AND pending.ended_at IS NULL
            LEFT JOIN LATERAL (SELECT a.state FROM public.node_asks a
                WHERE a.node_id = m.node_id AND a.action = 'sign-in' AND a.target = k
                AND a.ended_at IS NOT NULL ORDER BY a.ended_at DESC LIMIT 1) AS last_result ON true
            WHERE m.tools ? k OR m.failing ? k OR last_result.state = 'failed')
        ELSE '[]' END,
        m.facts->>'os', m.facts->>'arch', (m.facts->>'cpus')::int, (m.facts->>'memory')::bigint,
        (m.facts->>'steady')::boolean, (m.facts->>'fast_link')::boolean,
        ARRAY(SELECT jsonb_array_elements_text(
            CASE WHEN jsonb_typeof(m.facts->'unconfined') = 'array' THEN m.facts->'unconfined' ELSE '[]' END)),
        ARRAY(SELECT jsonb_array_elements_text(
            CASE WHEN jsonb_typeof(m.facts->'user_setup') = 'array' THEN m.facts->'user_setup' ELSE '[]' END)),
        (SELECT coalesce(json_agg(jsonb_strip_nulls(jsonb_build_object(
                'index', g->'index', 'memory', g->'memory', 'vendor', g->'vendor',
                'busy', EXISTS (SELECT 1 FROM unnest($1::uuid[], $2::bigint[]) AS r(node, gpu)
                                WHERE r.node = m.node_id AND r.gpu = (g->>'index')::bigint)))
                ORDER BY (g->>'index')::bigint), '[]')
            FROM jsonb_array_elements(
                CASE WHEN jsonb_typeof(m.facts->'gpus') = 'array' THEN m.facts->'gpus' ELSE '[]' END) AS g),
        -- A probe past its deadline has failed even when nobody waited for it to end.
        CASE WHEN EXISTS (SELECT 1 FROM public.node_probes p
                          WHERE p.node_id = m.node_id AND p.ended_at IS NULL AND p.deadline_at <= now())
            THEN NULL ELSE floor(extract(epoch FROM m.proven_at))::bigint END,
        (m.os_only OR coalesce((m.facts->>'os_only')::boolean, false)),
        CASE WHEN m.token_sha256 IS NOT NULL THEN $3::jsonb->'live'->m.node_id::text END,
        m.token_sha256 IS NOT NULL AND ((m.seen_current AND m.seen_at IS NOT NULL)
            OR coalesce($3::jsonb ? m.node_id::text, false)),
        $3::jsonb->'refused'->>m.node_id::text,
        -- An older node sends only the permissions it holds, so an absent one is unknown.
        jsonb_build_object(
            'screenRecording', coalesce(m.facts->'grants'->'screen_recording',
                CASE WHEN m.facts->'permissions' ? 'screen_recording' THEN 'true'::jsonb END),
            'accessibility', coalesce(m.facts->'grants'->'accessibility',
                CASE WHEN m.facts->'permissions' ? 'accessibility' THEN 'true'::jsonb END),
            'browser', m.facts->'grants'->'browser'),
        m.facts->>'allocation',
        CASE WHEN m.token_sha256 IS NULL THEN NULL
            WHEN $3::jsonb ? m.node_id::text THEN jsonb_strip_nulls(jsonb_build_object(
                'at', $3::jsonb->m.node_id::text, 'live', $3::jsonb->'live'->m.node_id::text))
            WHEN m.contact_at IS NOT NULL THEN jsonb_strip_nulls(jsonb_build_object(
                'at', floor(extract(epoch FROM m.contact_at))::bigint, 'live', m.last_live)) END
    FROM public.nodes m WHERE m.removed_at IS NULL ORDER BY m.name");

const NAMES: &str = "SELECT node_id, name FROM public.nodes WHERE node_id = ANY($1)";

/// The names of nodes, a removed one's too, so that a run's record still says where it went.
pub async fn names(
    tx: &Transaction<'_>,
    nodes: &[Uuid],
) -> Result<std::collections::HashMap<Uuid, String>, StoreError> {
    Ok(tx
        .query(NAMES, &[&nodes])
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

pub async fn machines(tx: &Transaction<'_>) -> Result<Vec<Machine>, StoreError> {
    machines_with_contacts(tx, None).await
}

pub(crate) async fn machines_with_contacts(
    tx: &Transaction<'_>,
    contacts: Option<&Value>,
) -> Result<Vec<Machine>, StoreError> {
    expire_sign_ins(tx, None).await?;
    let (nodes, gpus): (Vec<Uuid>, Vec<Option<i64>>) =
        goals::runs_running(tx).await?.into_iter().unzip();
    let rows = tx.query(MACHINES, &[&nodes, &gpus, &contacts]).await?;
    Ok(rows
        .iter()
        .map(|r| Machine {
            name: r.get(0),
            keeper: r.get(1),
            joined: r.get(2),
            reported: r.get(19),
            seen_at: r.get(3),
            cap: r.get(4),
            running: r.get(5),
            tools: r.get(6),
            os: r.get(7),
            arch: r.get(8),
            cpus: r.get(9),
            memory: r.get(10),
            steady: r.get(11),
            fast_link: r.get(12),
            unconfined: r.get(13),
            user_setup: r.get(14),
            gpus: r.get(15),
            proven_at: r.get(16),
            os_only: r.get(17),
            live: r.get(18),
            refused: r.get(20),
            grants: r.get(21),
            allocation: r.get(22),
            last_report: r.get(23),
        })
        .collect())
}

/// Whether the roster lets the node `$node` take runs: a build or GPU machine does. A machine that holds only the main
/// core, or a user computer, only reports. When the person works on the computer that hosts the server, the node beside
/// the server takes runs from the server's share, and its pressure closes admission while the person is there.
macro_rules! takes_runs {
    ($node:literal) => {
        in_roster!(
            $node,
            "entry->>'lifecycle' NOT IN ('draining', 'retired')
              AND (entry->'roles' ?| ARRAY['linux_build_server', 'mac_build_machine', 'gpu_server']
                OR (entry->'roles' ?& ARRAY['main_core', 'user_computer']
                    AND coalesce((",
            $node,
            ".facts->>'beside_server')::boolean, false)))"
        )
    };
}

/// `takes_runs` for a query of another module that names the node table `m`.
pub(crate) const M_TAKES_RUNS: &str = takes_runs!("m");

/// Registry projection for matching authenticated offers with eligible tasks.
pub(crate) const ACTIVE_OFFERS: &str = concat!(
    "(SELECT node_id, facts, tools, os_only
    FROM public.nodes n WHERE removed_at IS NULL AND token_sha256 IS NOT NULL AND ",
    takes_runs!("n"),
    ")"
);

/// Whether the last poll of a node with `facts` had a version that gets new work (`window`).
pub(crate) fn takes_new_work_sql(facts: &str) -> String {
    format!("({facts}->'no_new_work' IS NULL)")
}

/// Registry projection for claiming or taking over a run for a specific node id (including unjoined test nodes).
pub(crate) const REGISTRY_FACTS: &str = concat!(
    "(SELECT node_id, facts, os_only FROM public.nodes n WHERE ",
    takes_runs!("n"),
    ")"
);

/// Whether the roster lets this node take work, a run or a check of the Forge.
pub(crate) async fn takes_runs(
    tx: &Transaction<'_>,
    machine: MachineId,
) -> Result<bool, StoreError> {
    let sql = format!("SELECT EXISTS (SELECT FROM {REGISTRY_FACTS} able WHERE node_id = $1)");
    Ok(tx.query_one(&sql, &[&machine.0]).await?.get(0))
}

/// Registry projection for placing a signed-in browser profile: the joined nodes that have a browser host and may take
/// the runs that use it. A node kept for tasks that name its OS refuses most of them. Never a user computer: a profile
/// does not live on the person's own device, and only the helper controls the screen there.
pub(crate) const BROWSER_HOSTS: &str = concat!(
    "(SELECT node_id, name, seen_at, facts FROM public.nodes n
    WHERE removed_at IS NULL AND token_sha256 IS NOT NULL AND (facts->>'browser')::boolean
        AND NOT os_only AND NOT coalesce((facts->>'os_only')::boolean, false) AND ",
    takes_runs!("n"),
    " AND NOT ",
    in_roster!("n", "entry->'roles' ? 'user_computer'"),
    ")"
);

/// Registry projection for telling what went with a removed node.
macro_rules! removed_nodes {
    () => {
        "(SELECT node_id FROM public.nodes WHERE removed_at IS NOT NULL)"
    };
}
pub(crate) use removed_nodes;

/// Registry projection for naming any node, including removed ones.
pub(crate) const NODE_NAMES: &str = "(SELECT node_id, name FROM public.nodes)";

/// Registry projection for naming any node and computing its contact time, including removed ones.
pub(crate) const NODE_CONTACTS: &str = "(SELECT node_id, name, seen_at, seen_current, token_sha256 IS NOT NULL AS joined FROM public.nodes)";

const PROVEN_TOOLS: &str = concat!(
    "SELECT m.name, k, (coalesce(m.facts->'unconfined', '[]'::jsonb) ? k) FROM public.nodes m,
    jsonb_object_keys(CASE WHEN jsonb_typeof(m.tools) = 'object' THEN m.tools ELSE '{}' END) AS k
    WHERE m.removed_at IS NULL AND m.token_sha256 IS NOT NULL AND ",
    takes_runs!("m"),
    " ORDER BY m.name, k"
);

/// Proven tools on the joined nodes that take runs: `(node_name, tool, unconfined)`.
pub(crate) async fn proven_tools(
    tx: &Transaction<'_>,
) -> Result<Vec<(String, String, bool)>, StoreError> {
    Ok(tx
        .query(PROVEN_TOOLS, &[])
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

const FAILING_FOR_TOOLS: &str =
    "SELECT DISTINCT ON (m.name, f.key) format('%s on %s: %s, exit %s, since %s',
        f.key, m.name, f.value->>'kind', coalesce(f.value->>'exit_code', 'none'),
        to_char(to_timestamp((f.value->>'since')::bigint) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI\"Z\"'))
    FROM public.nodes m
    CROSS JOIN LATERAL jsonb_each(m.failing) AS f
    WHERE m.keeper = $1 AND m.removed_at IS NULL AND f.key = ANY($2)
    ORDER BY m.name, f.key";

/// Failing-tool summary lines for active nodes kept by `keeper`, filtered to `tools`.
pub(crate) async fn failing_for_tools(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    tools: &[String],
) -> Result<Vec<String>, StoreError> {
    Ok(tx
        .query(FAILING_FOR_TOOLS, &[&keeper.as_str(), &tools])
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// SQL predicate: whether `node_id_expr` refers to an active (joined, not removed) node
/// satisfying `predicate` on the `pinned` table alias.
pub(crate) fn active_node_exists_sql(node_id_expr: &str, predicate: &str) -> String {
    format!(
        "EXISTS (
            SELECT 1 FROM public.nodes pinned
            WHERE pinned.node_id = {node_id_expr}
              AND pinned.removed_at IS NULL
              AND pinned.token_sha256 IS NOT NULL
              AND {}
              AND {predicate}
        )",
        takes_runs!("pinned")
    )
}
