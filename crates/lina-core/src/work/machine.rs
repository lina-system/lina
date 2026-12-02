//! A work machine: invited with a join code, joined when its runner trades the code for a token, seen at each poll,
//! then removed. The store holds only the sha256 of the code and of the token.

use std::time::Duration;

use uuid::Uuid;

use super::{Kind, MachineId, event, lock};
use crate::store::{AgentId, StoreError, Transaction};

const INVITE: &str =
    "INSERT INTO work.machines (machine_id, name, keeper, join_code_sha256, join_until)
    VALUES ($1, $2, $3, sha256(convert_to($4, 'UTF8')), now() + make_interval(secs => $5))";

/// A used code was cleared, so it matches no row.
const JOIN: &str = "UPDATE work.machines
    SET join_code_sha256 = NULL, join_until = NULL, token_sha256 = sha256(convert_to($2, 'UTF8')), room = $3
    WHERE join_code_sha256 = sha256(convert_to($1, 'UTF8')) AND join_until > now()
    RETURNING machine_id";

/// The devices view reads the tools as the keys of an object.
const SEEN: &str = "UPDATE work.machines
    SET seen_at = now(),
        tools = (SELECT coalesce(jsonb_object_agg(tool, '{}'::jsonb), '{}') FROM unnest($2::text[]) AS tool)
    WHERE machine_id = $1";

const REMOVE: &str = "UPDATE work.machines
    SET removed_at = now(), join_code_sha256 = NULL, join_until = NULL, token_sha256 = NULL
    WHERE machine_id = $1 AND removed_at IS NULL";

const BY_TOKEN: &str = "SELECT machine_id FROM work.machines
    WHERE token_sha256 = sha256(convert_to($1, 'UTF8')) AND removed_at IS NULL";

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

/// Trades a join code for `token` on a machine with `room` slots; a code that is unknown, used or past its time joins
/// nothing.
pub async fn machine_join(
    transaction: &Transaction<'_>,
    code: &str,
    token: &str,
    room: u32,
) -> Result<Option<MachineId>, StoreError> {
    lock(transaction).await?;
    // The column is a signed int; no machine has that many slots.
    let room = i32::try_from(room).unwrap_or(i32::MAX);
    let Some(row) = transaction.query_opt(JOIN, &[&code, &token, &room]).await? else {
        return Ok(None);
    };
    let machine = MachineId(row.get(0));
    event(transaction, Kind::Machine, machine.0).await?;
    Ok(Some(machine))
}

/// Records that the machine polled now with `tools`. A poll moves no state, so it appends no event.
pub async fn machine_seen(
    transaction: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
) -> Result<(), StoreError> {
    lock(transaction).await?;
    transaction.execute(SEEN, &[&machine.0, &tools]).await?;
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
