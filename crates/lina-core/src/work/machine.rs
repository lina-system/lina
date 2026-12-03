//! A work machine: invited with a join code, joined when its runner trades the code for a token, seen at each poll,
//! then removed. The store holds only the sha256 of the code and of the token. The owner may ask it for a restart of
//! one of its services or a sign-in of one of its runners: the core cannot reach a machine, so the ask is a row its
//! own runner carries out and ends.

use std::time::Duration;

use uuid::Uuid;

use super::{EndedBy, Kind, MachineId, NewTodo, TodoId, event, lock, todo_close, todo_open};
use crate::store::{AgentId, StoreError, Transaction};

/// The machine an ask names, whether a run of it is running, and whether its runner reports the runner `$2`. A `tools`
/// that is not an object is no list of runners.
const ASKED_OF: &str = "SELECT m.machine_id,
        EXISTS (SELECT 1 FROM work.runs r WHERE r.machine_id = m.machine_id AND r.state = 'running'),
        jsonb_typeof(m.tools) = 'object' AND m.tools ? $2
    FROM work.machines m WHERE m.name = $1 AND m.removed_at IS NULL";

/// The conflict on machine_asks_one_open refuses a second open ask for the same thing.
const ASK: &str =
    "INSERT INTO work.machine_asks (ask_id, machine_id, action, target) VALUES ($1, $2, $3, $4)
    ON CONFLICT (machine_id, action, target) WHERE ended_at IS NULL DO NOTHING";

/// A state that is not one lower-case word, or is `started`, matches no row instead of failing the table's checks: the
/// store's error would quote the whole row, so a sign-in address or code ended with would reach the log.
const END: &str = "UPDATE work.machine_asks a SET state = $4, ended_at = now()
    FROM work.machines m
    WHERE m.machine_id = a.machine_id AND m.name = $1 AND a.action = $2 AND a.target = $3 AND a.ended_at IS NULL
      AND $4 ~ '^[a-z_]{1,32}$' AND $4 <> 'started'
    RETURNING a.machine_id";

const INVITE: &str =
    "INSERT INTO work.machines (machine_id, name, keeper, join_code_sha256, join_until)
    VALUES ($1, $2, $3, sha256(convert_to($4, 'UTF8')), now() + make_interval(secs => $5))";

/// A used code was cleared, so it matches no row.
const JOIN: &str = "UPDATE work.machines
    SET join_code_sha256 = NULL, join_until = NULL, token_sha256 = sha256(convert_to($2, 'UTF8'))
    WHERE join_code_sha256 = sha256(convert_to($1, 'UTF8')) AND join_until > now()
    RETURNING machine_id";

/// The devices view reads the tools as the keys of an object.
const SEEN: &str = "UPDATE work.machines
    SET seen_at = now(),
        tools = (SELECT coalesce(jsonb_object_agg(tool, '{}'::jsonb), '{}') FROM unnest($2::text[]) AS tool)
    WHERE machine_id = $1";

/// Its row count says whether the facts changed.
const FACTS: &str =
    "UPDATE work.machines SET facts = $2 WHERE machine_id = $1 AND facts IS DISTINCT FROM $2";

const KEEPER: &str = "SELECT keeper, name FROM work.machines WHERE machine_id = $1";

const OPEN_TOOL_TODOS: &str =
    "SELECT todo_id FROM work.todos WHERE once_key = ANY($1) AND state = 'open'";

const REMOVE: &str = "UPDATE work.machines
    SET removed_at = now(), join_code_sha256 = NULL, join_until = NULL, token_sha256 = NULL
    WHERE machine_id = $1 AND removed_at IS NULL";

const BY_TOKEN: &str = "SELECT machine_id FROM work.machines
    WHERE token_sha256 = sha256(convert_to($1, 'UTF8')) AND removed_at IS NULL";

/// What a work machine has, sent whole with every poll (docs/design/work-machines.md). The runner reads `os`,
/// `arch`, `cpus` and `memory` from the system at start, and `gpus` and `permissions` before every poll. The person
/// sets `slots`, `gpu_slots`, `steady` and `fast_link` at join, and which GPUs are offered.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Facts {
    pub os: Os,
    /// `x86_64` or `aarch64`, the runner's own build target.
    pub arch: String,
    /// Logical processors.
    pub cpus: u32,
    /// In MiB.
    pub memory: u64,
    /// The offered GPUs whose memory was read. Absent on a poll means none.
    #[serde(default)]
    pub gpus: Vec<Gpu>,
    /// Absent on a poll means none. A runner still sends the list before every poll.
    #[serde(default)]
    pub permissions: Permissions,
    /// The runs the machine drives at once.
    pub slots: u32,
    /// The slots a batch GPU run holds. Absent on a poll reads as 1.
    #[serde(default = "one_slot")]
    pub gpu_slots: u32,
    /// False when the machine may go away or restart without warning.
    pub steady: bool,
    /// False when the machine's link is slow.
    pub fast_link: bool,
}

fn one_slot() -> u32 {
    1
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Gpu {
    /// The GPU's number on its machine.
    pub index: u32,
    /// In MiB.
    pub memory: u64,
}

/// A grant the operating system gives the program that uses it; a task's needs name the same ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    ScreenRecording,
    Accessibility,
}

/// Grants that hold now, `screen_recording` then `accessibility`. Empty when none do.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Os {
    Linux,
    Macos,
}

/// What the owner asks of a machine.
#[derive(Clone, Copy, Debug)]
pub enum Ask<'a> {
    /// A restart of one of its services.
    Restart { service: &'a str },
    /// A sign-in of one of the runners its `tools` names.
    SignIn { runner: &'a str },
}

impl<'a> Ask<'a> {
    /// The row's `action` and `target`.
    fn row(self) -> (&'static str, &'a str) {
        match self {
            Ask::Restart { service } => ("restart", service),
            Ask::SignIn { runner } => ("sign-in", runner),
        }
    }
}

/// What came of an ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    Started,
    /// The same ask is open already; nothing was recorded.
    Open,
    /// No machine of that name that is not removed.
    NoMachine,
    /// A restart while a run of the machine is running.
    RunActive,
    /// A sign-in of a runner the machine does not report.
    NoRunner,
}

/// A machine named `name`, kept by `keeper`, that may join with `code` for `valid`.
pub async fn machine_invite(
    transaction: &Transaction<'_>,
    name: &str,
    keeper: &AgentId,
    code: &str,
    valid: Duration,
) -> Result<MachineId, StoreError> {
    lock(transaction).await?;
    let machine = MachineId(Uuid::new_v4());
    transaction
        .execute(
            INVITE,
            &[
                &machine.0,
                &name,
                &keeper.as_str(),
                &code,
                &valid.as_secs_f64(),
            ],
        )
        .await?;
    event(transaction, Kind::Machine, machine.0).await?;
    Ok(machine)
}

/// Trades a join code for `token`; a code that is unknown, used or past its time joins nothing.
pub async fn machine_join(
    transaction: &Transaction<'_>,
    code: &str,
    token: &str,
) -> Result<Option<MachineId>, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction.query_opt(JOIN, &[&code, &token]).await? else {
        return Ok(None);
    };
    let machine = MachineId(row.get(0));
    event(transaction, Kind::Machine, machine.0).await?;
    Ok(Some(machine))
}

/// Records that the machine polled now with `tools` and `facts`. Facts that differ from the stored ones append one
/// `machine` event; the rest of a poll appends none here.
pub async fn machine_seen(
    transaction: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    facts: &Facts,
) -> Result<(), StoreError> {
    lock(transaction).await?;
    transaction.execute(SEEN, &[&machine.0, &tools]).await?;
    let facts = serde_json::to_value(facts).expect("facts are strings, numbers and booleans");
    if transaction.execute(FACTS, &[&machine.0, &facts]).await? > 0 {
        event(transaction, Kind::Machine, machine.0).await?;
    }
    Ok(())
}

/// A tool whose proof run failed on the machine, with what failed and the next step for the person.
#[derive(Clone, Copy, Debug)]
pub struct FailingTool<'a> {
    pub tool: &'a str,
    pub why: &'a str,
    pub recommend: &'a str,
}

/// The key of the one to-do a failing tool holds on a machine.
fn tool_key(machine: MachineId, tool: &str) -> String {
    format!("tool:{}:{tool}", machine.0)
}

/// Keeps the person's to-dos on the machine's tools. A failing tool opens one to-do, kept by the machine's keeper; the
/// open key makes a repeated poll open no second. A tool that passed its proof ends its to-do itself.
pub async fn machine_tools(
    transaction: &Transaction<'_>,
    machine: MachineId,
    passing: &[String],
    failing: &[FailingTool<'_>],
) -> Result<(), StoreError> {
    lock(transaction).await?;
    if !failing.is_empty() {
        let row = transaction.query_one(KEEPER, &[&machine.0]).await?;
        let keeper = AgentId::new(row.get::<_, String>(0));
        let name: String = row.get(1);
        for failed in failing {
            let what = format!("{} on machine {name} failed its proof run", failed.tool);
            let key = tool_key(machine, failed.tool);
            let new = NewTodo {
                goal: None,
                task: None,
                what: &what,
                why: failed.why,
                recommend: failed.recommend,
                material: "",
                awaited: None,
                once_key: Some(&key),
                options: &[],
                due: None,
                judgement: false,
            };
            todo_open(transaction, &keeper, new).await?;
        }
    }
    let keys: Vec<String> = passing.iter().map(|tool| tool_key(machine, tool)).collect();
    for row in transaction.query(OPEN_TOOL_TODOS, &[&keys]).await? {
        let answer = "the tool passed its proof run";
        todo_close(transaction, TodoId(row.get(0)), answer, EndedBy::Core).await?;
    }
    Ok(())
}

/// Removes a machine; its code and token stop working.
pub async fn machine_remove(
    transaction: &Transaction<'_>,
    machine: MachineId,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction.execute(REMOVE, &[&machine.0]).await? == 0 {
        return Ok(false);
    }
    event(transaction, Kind::Machine, machine.0).await?;
    Ok(true)
}

/// The joined machine that holds `token`; a removed machine's token was cleared, so it matches none.
pub async fn machine_by_token(
    transaction: &Transaction<'_>,
    token: &str,
) -> Result<Option<MachineId>, StoreError> {
    let row = transaction.query_opt(BY_TOKEN, &[&token]).await?;
    Ok(row.map(|row| MachineId(row.get(0))))
}

/// Records what the owner asked of the machine named `name`.
pub async fn machine_ask(
    transaction: &Transaction<'_>,
    name: &str,
    ask: Ask<'_>,
) -> Result<Asked, StoreError> {
    lock(transaction).await?;
    let (action, target) = ask.row();
    let Some(row) = transaction.query_opt(ASKED_OF, &[&name, &target]).await? else {
        return Ok(Asked::NoMachine);
    };
    let (machine, running, reported): (Uuid, bool, bool) = (row.get(0), row.get(1), row.get(2));
    match ask {
        Ask::Restart { .. } if running => return Ok(Asked::RunActive),
        Ask::SignIn { .. } if !reported => return Ok(Asked::NoRunner),
        _ => {}
    }
    let inserted = transaction
        .execute(ASK, &[&Uuid::new_v4(), &machine, &action, &target])
        .await?;
    if inserted == 0 {
        return Ok(Asked::Open);
    }
    event(transaction, Kind::Machine, machine).await?;
    Ok(Asked::Started)
}

/// Ends the open ask with `state`, one word such as `done`, `signed_in`, `failed` or `needs_person`; false when no such
/// ask is open or `state` is not one lower-case word (`^[a-z_]{1,32}$`, never `started`).
pub async fn machine_ask_end(
    transaction: &Transaction<'_>,
    name: &str,
    ask: Ask<'_>,
    state: &str,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let (action, target) = ask.row();
    let Some(row) = transaction
        .query_opt(END, &[&name, &action, &target, &state])
        .await?
    else {
        return Ok(false);
    };
    event(transaction, Kind::Machine, row.get(0)).await?;
    Ok(true)
}
