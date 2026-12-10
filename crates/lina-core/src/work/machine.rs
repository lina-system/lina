//! Work machines and paired app devices: hashed codes/tokens, polls, failing tools, and asks.

use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Kind, MachineId, Notice, PairingId, Params, event, exec, exec_hit, lock, lock_exec_event,
    notice_add, query_col, query_map, query_opt_col,
};
use crate::store::{AgentId, StoreError, Transaction};

const ASKED_OF: &str = "SELECT m.machine_id,
        EXISTS (SELECT 1 FROM work.runs r WHERE r.machine_id = m.machine_id AND r.state = 'running'),
        jsonb_typeof(m.tools) = 'object' AND (m.tools ? $2 OR m.failing ? $2)
    FROM work.machines m WHERE m.name = $1 AND m.removed_at IS NULL";
const ASK: &str =
    "INSERT INTO work.machine_asks (ask_id, machine_id, action, target) VALUES ($1, $2, $3, $4)
    ON CONFLICT (machine_id, action, target) WHERE ended_at IS NULL DO NOTHING";
/// Invalid states match no row instead of failing a CHECK constraint, which would log raw target/state text.
const END: &str = "UPDATE work.machine_asks a SET state = $4, ended_at = now()
    FROM work.machines m
    WHERE m.machine_id = a.machine_id AND m.name = $1 AND a.action = $2 AND a.target = $3 AND a.ended_at IS NULL
      AND $4 ~ '^[a-z_]{1,32}$' AND $4 <> 'started'
    RETURNING a.machine_id";
const INVITE: &str =
    "INSERT INTO work.machines (machine_id, name, keeper, join_code_sha256, join_until)
    VALUES ($1, $2, $3, sha256(convert_to($4, 'UTF8')), now() + make_interval(secs => $5))";
const PENDING: &str = "SELECT EXISTS (SELECT 1 FROM work.machines
    WHERE join_code_sha256 = sha256(convert_to($1, 'UTF8')) AND join_until > now())";
const JOIN: &str = "UPDATE work.machines
    SET join_code_sha256 = NULL, join_until = NULL, token_sha256 = sha256(convert_to($2, 'UTF8'))
    WHERE join_code_sha256 = sha256(convert_to($1, 'UTF8')) AND join_until > now()
    RETURNING machine_id";
const SEEN: &str = "UPDATE work.machines SET seen_at = now(),
        tools = (SELECT coalesce(jsonb_object_agg(tool, '{}'::jsonb), '{}') FROM unnest($2::text[]) AS tool)
    WHERE machine_id = $1";
const FACTS: &str =
    "UPDATE work.machines SET facts = $2 WHERE machine_id = $1 AND facts IS DISTINCT FROM $2";
/// Preserves existing `since`; call before `machine_seen` so `tools` still reflects previously working tools.
const FAILING: &str = "WITH next AS (
        SELECT m.machine_id, m.failing AS was, m.tools AS working, (
            SELECT coalesce(jsonb_object_agg(f->>'tool', jsonb_build_object(
                'kind', f->'kind', 'exit_code', f->'exit_code', 'tail', f->'tail',
                'since', coalesce(m.failing->(f->>'tool')->'since',
                                  to_jsonb(floor(extract(epoch FROM now()))::bigint)))), '{}')
            FROM jsonb_array_elements($2) AS f) AS failing
        FROM work.machines m WHERE m.machine_id = $1)
    UPDATE work.machines m SET failing = next.failing FROM next
    WHERE m.machine_id = next.machine_id AND m.failing IS DISTINCT FROM next.failing
    RETURNING m.name, m.keeper, (
        SELECT coalesce(jsonb_agg(jsonb_build_object(
            'tool', t.key, 'kind', t.value->'kind', 'exit_code', t.value->'exit_code',
            'since', t.value->'since') ORDER BY t.key), '[]')
        FROM jsonb_each(next.failing) AS t
        WHERE NOT next.was ? t.key AND next.working ? t.key)";
const REMOVE: &str = "UPDATE work.machines
    SET removed_at = now(), join_code_sha256 = NULL, join_until = NULL, token_sha256 = NULL
    WHERE machine_id = $1 AND removed_at IS NULL";
const BY_TOKEN: &str = "SELECT machine_id FROM work.machines
    WHERE token_sha256 = sha256(convert_to($1, 'UTF8')) AND removed_at IS NULL";

const PAIRING_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const PAIRING_START: &str = "INSERT INTO work.pairings (pairing_id, name, code_sha256, code_until)
    VALUES ($1, $2, sha256(convert_to($3, 'UTF8')), now() + make_interval(secs => $4))";
const PAIRING_PENDING: &str = "SELECT EXISTS (SELECT 1 FROM work.pairings
    WHERE code_sha256 = sha256(convert_to($1, 'UTF8')) AND code_until > now() AND removed_at IS NULL)";
const PAIRING_REDEEM: &str = "UPDATE work.pairings
    SET code_sha256 = NULL, code_until = NULL, token_sha256 = sha256(convert_to($2, 'UTF8')), paired_at = now()
    WHERE code_sha256 = sha256(convert_to($1, 'UTF8')) AND code_until > now() AND removed_at IS NULL
    RETURNING pairing_id, name";
const PAIRING_REMOVE: &str = "UPDATE work.pairings
    SET removed_at = now(), code_sha256 = NULL, code_until = NULL, token_sha256 = NULL
    WHERE pairing_id = $1 AND removed_at IS NULL";
const PAIRING_BY_TOKEN: &str = "SELECT pairing_id FROM work.pairings
    WHERE token_sha256 = sha256(convert_to($1, 'UTF8')) AND removed_at IS NULL";
const PAIRED: &str =
    "SELECT pairing_id, name, extract(epoch FROM paired_at)::bigint FROM work.pairings
    WHERE token_sha256 IS NOT NULL AND removed_at IS NULL ORDER BY paired_at, pairing_id";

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unconfined: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_setup: Vec<String>,
    pub slots: u32,
    #[serde(default = "one_slot")]
    pub gpu_slots: u32,
    pub steady: bool,
    pub fast_link: bool,
}

fn one_slot() -> u32 {
    1
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Gpu {
    pub index: u32,
    pub memory: u64,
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
    SignIn { runner: &'a str },
}

impl<'a> Ask<'a> {
    fn row(self) -> (&'static str, &'a str) {
        match self {
            Ask::Restart { service } => ("restart", service),
            Ask::SignIn { runner } => ("sign-in", runner),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    Started,
    Open,
    NoMachine,
    RunActive,
    NoRunner,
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

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct FailingTool {
    pub tool: String,
    #[serde(flatten)]
    pub failure: Failure,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pairing {
    pub id: PairingId,
    pub name: String,
    pub paired_at: i64,
}

async fn insert_code_entity(
    tx: &Transaction<'_>,
    sql: &str,
    params: Params<'_>,
    kind: Kind,
    id: Uuid,
) -> Result<(), StoreError> {
    lock(tx).await?;
    exec(tx, sql, params).await?;
    event(tx, kind, id).await
}

struct Redeem<'a> {
    pending_sql: &'a str,
    redeem_sql: &'a str,
    code: &'a str,
    token: &'a str,
    kind: Kind,
}

async fn redeem_code<T>(
    tx: &Transaction<'_>,
    valid: bool,
    spec: Redeem<'_>,
    map: impl FnOnce(&tokio_postgres::Row) -> (Uuid, T),
) -> Result<Option<T>, StoreError> {
    if !valid || !query_col::<bool>(tx, spec.pending_sql, &[&spec.code]).await? {
        return Ok(None);
    }
    lock(tx).await?;
    let Some(row) = tx
        .query_opt(spec.redeem_sql, &[&spec.code, &spec.token])
        .await?
    else {
        return Ok(None);
    };
    let (id, out) = map(&row);
    event(tx, spec.kind, id).await?;
    Ok(Some(out))
}

pub async fn machine_invite(
    transaction: &Transaction<'_>,
    name: &str,
    keeper: &AgentId,
    code: &str,
    valid: Duration,
) -> Result<MachineId, StoreError> {
    let machine = MachineId(Uuid::new_v4());
    insert_code_entity(
        transaction,
        INVITE,
        &[
            &machine.0,
            &name,
            &keeper.as_str(),
            &code,
            &valid.as_secs_f64(),
        ],
        Kind::Machine,
        machine.0,
    )
    .await?;
    Ok(machine)
}

fn valid_code(code: &str) -> bool {
    (1..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub async fn machine_join(
    transaction: &Transaction<'_>,
    code: &str,
    token: &str,
) -> Result<Option<MachineId>, StoreError> {
    let spec = Redeem {
        pending_sql: PENDING,
        redeem_sql: JOIN,
        code,
        token,
        kind: Kind::Machine,
    };
    redeem_code(transaction, valid_code(code), spec, |row| {
        let id = row.get(0);
        (id, MachineId(id))
    })
    .await
}

pub async fn machine_seen(
    transaction: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    facts: &Facts,
) -> Result<(), StoreError> {
    lock(transaction).await?;
    exec(transaction, SEEN, &[&machine.0, &tools]).await?;
    let facts = serde_json::to_value(facts).expect("facts are strings, numbers and booleans");
    if exec_hit(transaction, FACTS, &[&machine.0, &facts]).await? {
        event(transaction, Kind::Machine, machine.0).await?;
    }
    Ok(())
}

/// Records failing tools for a poll; tools that just stopped working emit one keeper notice. Call before `machine_seen`.
pub async fn machine_tools(
    transaction: &Transaction<'_>,
    machine: MachineId,
    failing: &[FailingTool],
) -> Result<(), StoreError> {
    lock(transaction).await?;
    let failing = serde_json::to_value(failing).expect("failures are strings and numbers");
    let Some(row) = transaction
        .query_opt(FAILING, &[&machine.0, &failing])
        .await?
    else {
        return Ok(());
    };
    event(transaction, Kind::Machine, machine.0).await?;
    let (name, keeper, began): (String, String, Value) = (row.get(0), row.get(1), row.get(2));
    if began.as_array().is_some_and(|tools| !tools.is_empty()) {
        let data = json!({"machine": name, "tools": began});
        notice_add(
            transaction,
            &AgentId::new(keeper),
            Notice::ToolFailing(&data),
            None,
        )
        .await?;
    }
    Ok(())
}

pub async fn machine_remove(
    transaction: &Transaction<'_>,
    machine: MachineId,
) -> Result<bool, StoreError> {
    lock_exec_event(transaction, REMOVE, &[&machine.0], Kind::Machine, machine.0).await
}

pub async fn machine_by_token(
    transaction: &Transaction<'_>,
    token: &str,
) -> Result<Option<MachineId>, StoreError> {
    Ok(query_opt_col(transaction, BY_TOKEN, &[&token])
        .await?
        .map(MachineId))
}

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
    if !exec_hit(
        transaction,
        ASK,
        &[&Uuid::new_v4(), &machine, &action, &target],
    )
    .await?
    {
        return Ok(Asked::Open);
    }
    event(transaction, Kind::Machine, machine).await?;
    Ok(Asked::Started)
}

pub async fn machine_ask_end(
    transaction: &Transaction<'_>,
    name: &str,
    ask: Ask<'_>,
    state: &str,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let (action, target) = ask.row();
    let Some(machine) = query_opt_col(transaction, END, &[&name, &action, &target, &state]).await?
    else {
        return Ok(false);
    };
    event(transaction, Kind::Machine, machine).await?;
    Ok(true)
}

pub async fn pairing_start(
    transaction: &Transaction<'_>,
    name: &str,
    code: &str,
    valid: Duration,
) -> Result<PairingId, StoreError> {
    let pairing = PairingId(Uuid::new_v4());
    insert_code_entity(
        transaction,
        PAIRING_START,
        &[&pairing.0, &name, &code, &valid.as_secs_f64()],
        Kind::Pairing,
        pairing.0,
    )
    .await?;
    Ok(pairing)
}

fn valid_pairing_code(code: &str) -> bool {
    code.len() == 10 && code.bytes().all(|b| PAIRING_ALPHABET.contains(&b))
}

pub async fn pairing_redeem(
    transaction: &Transaction<'_>,
    code: &str,
    token: &str,
) -> Result<Option<(PairingId, String)>, StoreError> {
    let spec = Redeem {
        pending_sql: PAIRING_PENDING,
        redeem_sql: PAIRING_REDEEM,
        code,
        token,
        kind: Kind::Pairing,
    };
    redeem_code(transaction, valid_pairing_code(code), spec, |row| {
        let id = row.get(0);
        (id, (PairingId(id), row.get(1)))
    })
    .await
}

pub async fn pairing_remove(
    transaction: &Transaction<'_>,
    pairing: PairingId,
) -> Result<bool, StoreError> {
    lock_exec_event(
        transaction,
        PAIRING_REMOVE,
        &[&pairing.0],
        Kind::Pairing,
        pairing.0,
    )
    .await
}

pub async fn pairing_by_token(
    transaction: &Transaction<'_>,
    token: &str,
) -> Result<Option<PairingId>, StoreError> {
    Ok(query_opt_col(transaction, PAIRING_BY_TOKEN, &[&token])
        .await?
        .map(PairingId))
}

pub async fn pairings(transaction: &Transaction<'_>) -> Result<Vec<Pairing>, StoreError> {
    query_map(transaction, PAIRED, &[], |row| Pairing {
        id: PairingId(row.get(0)),
        name: row.get(1),
        paired_at: row.get(2),
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::{valid_code, valid_pairing_code};

    #[test]
    fn code_validators_reject_malformed_codes() {
        for code in ["0123456789abcdef0123456789abcdef", "code-1"] {
            assert!(valid_code(code), "{code:?}");
        }
        let long = "a".repeat(65);
        for code in ["", long.as_str(), "bad code", "bad/code", "bad\ncode"] {
            assert!(!valid_code(code), "{code:?}");
        }
        for code in ["ABCDEFGHJK", "23456789AB"] {
            assert!(valid_pairing_code(code), "{code:?}");
        }
        for code in [
            "",
            "ABCDE",
            "ABCDEFGHJKL",
            "abcdefghjk",
            "ABCDE-FGHJ",
            "ABCDEFGH01",
            "ABCDEFGHIO",
        ] {
            assert!(!valid_pairing_code(code), "{code:?}");
        }
    }
}
