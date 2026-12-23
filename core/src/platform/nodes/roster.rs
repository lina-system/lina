//! The one list of the person's machines (lina#1020), kept as append-only revisions in `public.machine_roster`. A
//! person's edit gives a reason and the revision it was made on. The registry writes its own revisions through
//! `amend`, in the transaction that changes the node, so that a joined node always has an entry.

mod entry;

use std::collections::HashMap;

use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio_postgres::Row;
use tokio_postgres::types::Json;

use super::{Facts, Machine, lock};
use crate::store::{StoreError, Transaction};
pub(crate) use entry::valid_name;
pub use entry::{
    AddOn, DataArea, Drains, Entry, Exception, Fault, Identity, Kept, Level, Lifecycle, Proof,
    Reserved, Role, parse,
};

const NEWEST: &str =
    "SELECT rev, extract(epoch FROM at)::float8, by, reason, base, machines, changes, restores
    FROM public.machine_roster ORDER BY rev DESC LIMIT 1";
const REVISION: &str =
    "SELECT rev, extract(epoch FROM at)::float8, by, reason, base, machines, changes, restores
    FROM public.machine_roster WHERE rev = $1";
const HISTORY: &str =
    "SELECT rev, extract(epoch FROM at)::float8, by, reason, base, machines, changes, restores
    FROM public.machine_roster ORDER BY rev DESC LIMIT $1";
const INSERT: &str =
    "INSERT INTO public.machine_roster (rev, by, reason, base, machines, changes, restores)
    VALUES ($1, $2, $3, $4, $5, $6, $7)
    RETURNING rev, extract(epoch FROM at)::float8, by, reason, base, machines, changes, restores";
/// The node renames after a revision, oldest first, as `renamed` records them.
const RENAMES: &str = "SELECT change->>'from', change->>'to'
    FROM public.machine_roster, jsonb_array_elements(changes) change
    WHERE rev > $1 AND change->>'path' = (change->>'from') || '.name' ORDER BY rev";
const EVENT: &str = "INSERT INTO public.events (source, kind, id) VALUES ('goals', 'machine', $1)";
/// The node that has each name now, or the last one removed.
const NODES: &str = "SELECT DISTINCT ON (name) name,
        CASE WHEN removed_at IS NOT NULL THEN 'removed' WHEN token_sha256 IS NULL THEN 'invited' ELSE 'joined' END
    FROM public.nodes ORDER BY name, removed_at DESC NULLS FIRST";

#[derive(Clone, Debug, Serialize)]
pub struct Revision {
    #[serde(serialize_with = "rev_id")]
    pub rev: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<f64>,
    /// Who made it.
    pub by: Value,
    pub reason: String,
    #[serde(serialize_with = "rev_id")]
    pub base: i32,
    pub changes: Value,
    /// The revision an undo brought back.
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "optional_rev_id"
    )]
    pub restores: Option<i32>,
    #[serde(skip)]
    pub machines: Vec<Entry>,
}

fn rev_id<S: serde::Serializer>(rev: &i32, out: S) -> Result<S::Ok, S::Error> {
    out.collect_str(&format_args!("r{rev}"))
}

fn optional_rev_id<S: serde::Serializer>(rev: &Option<i32>, out: S) -> Result<S::Ok, S::Error> {
    rev_id(&rev.unwrap_or_default(), out)
}

/// `r3` or `3`.
pub fn parse_rev(text: &str) -> Option<i32> {
    let digits = text.strip_prefix(['r', 'R']).unwrap_or(text);
    digits
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| digits.parse().ok())
        .flatten()
}

impl Revision {
    /// The roster before its first edit.
    fn start() -> Self {
        Self {
            rev: 0,
            at: None,
            by: json!({}),
            reason: String::new(),
            base: 0,
            changes: json!([]),
            restores: None,
            machines: Vec::new(),
        }
    }

    fn from_row(row: &Row) -> Self {
        Self {
            rev: row.get(0),
            at: row.get(1),
            by: row.get(2),
            reason: row.get(3),
            base: row.get(4),
            // Through a `Value`: see `AddOn`.
            machines: serde_json::from_value(row.get(5))
                .expect("the roster stores its own entries"),
            changes: row.get(6),
            restores: row.get(7),
        }
    }

    pub fn entry(&self, name: &str) -> Option<&Entry> {
        self.machines.iter().find(|entry| entry.name == name)
    }
}

pub async fn current(tx: &Transaction<'_>) -> Result<Revision, StoreError> {
    Ok(tx
        .query_opt(NEWEST, &[])
        .await?
        .as_ref()
        .map_or_else(Revision::start, Revision::from_row))
}

pub async fn revision(tx: &Transaction<'_>, rev: i32) -> Result<Option<Revision>, StoreError> {
    if rev == 0 {
        return Ok(Some(Revision::start()));
    }
    Ok(tx
        .query_opt(REVISION, &[&rev])
        .await?
        .as_ref()
        .map(Revision::from_row))
}

pub async fn history(tx: &Transaction<'_>, limit: i64) -> Result<Vec<Revision>, StoreError> {
    Ok(tx
        .query(HISTORY, &[&limit])
        .await?
        .iter()
        .map(Revision::from_row)
        .collect())
}

/// Each entry beside what its node reported, null without a node. Only the entry can be edited.
pub fn view(revision: &Revision, nodes: &[Machine]) -> Vec<Value> {
    revision
        .machines
        .iter()
        .map(|entry| {
            let node = nodes.iter().find(|node| node.name == entry.name);
            json!({"entry": entry, "node": node})
        })
        .collect()
}

pub fn faults_text(faults: &[Fault]) -> String {
    let lines: Vec<_> = faults
        .iter()
        .map(|(path, fault)| format!("{path}: {fault}"))
        .collect();
    lines.join("; ")
}

#[derive(Clone, Copy, Debug)]
pub enum Edit<'a> {
    /// The whole list of machines, as the person sent it.
    Replace(&'a Value),
    /// Brings back a revision, or the one before the newest.
    Undo(Option<i32>),
}

#[derive(Debug)]
pub enum Written {
    /// The newest revision, which is still `base` when the edit changed nothing.
    Written(Revision),
    Stale(Revision),
    UnknownRevision,
    Invalid(Vec<Fault>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Node {
    Invited,
    Joined,
    Removed,
}

async fn nodes(tx: &Transaction<'_>) -> Result<HashMap<String, Node>, StoreError> {
    Ok(tx
        .query(NODES, &[])
        .await?
        .iter()
        .map(|row| {
            let node = match row.get::<_, &str>(1) {
                "joined" => Node::Joined,
                "invited" => Node::Invited,
                _ => Node::Removed,
            };
            (row.get(0), node)
        })
        .collect())
}

/// Writes a person's edit made on revision `base`.
pub async fn edit(
    tx: &Transaction<'_>,
    base: i32,
    edit: Edit<'_>,
    by: &Value,
    reason: &str,
) -> Result<Written, StoreError> {
    let reason = reason.trim();
    if reason.is_empty() || reason.contains('\0') {
        let fault = "say why, in text without a NUL character";
        return Ok(Written::Invalid(vec![("reason".into(), fault.into())]));
    }
    lock(tx).await?;
    let newest = current(tx).await?;
    if newest.rev != base {
        return Ok(Written::Stale(newest));
    }
    let nodes = nodes(tx).await?;
    let (machines, restores) = match edit {
        Edit::Replace(machines) => match replaced(machines, &newest, &nodes) {
            Ok(machines) => (machines, None),
            Err(faults) => return Ok(Written::Invalid(faults)),
        },
        Edit::Undo(rev) => {
            if newest.rev == 0 {
                let fault = "there is no edit to undo yet";
                return Ok(Written::Invalid(vec![("restore".into(), fault.into())]));
            }
            let rev = rev.unwrap_or(newest.base);
            let Some(old) = revision(tx, rev).await? else {
                return Ok(Written::UnknownRevision);
            };
            let mut named = old.machines.clone();
            for row in tx.query(RENAMES, &[&rev]).await? {
                rename(&mut named, row.get(0), row.get(1));
            }
            let back: Vec<_> = named
                .iter()
                .zip(&old.machines)
                .filter(|(now, was)| now.name != was.name)
                .map(|(now, was)| format!("{} to {}", now.name, was.name))
                .collect();
            let machines = restored(named, &newest, &nodes);
            if machines == newest.machines && !back.is_empty() {
                let fault = format!(
                    "an undo does not take back a node's new name: rename the node {}",
                    back.join(", ")
                );
                return Ok(Written::Invalid(vec![("restore".into(), fault)]));
            }
            let faults = entry::check(&machines);
            if !faults.is_empty() {
                return Ok(Written::Invalid(faults));
            }
            (machines, Some(rev))
        }
    };
    if machines == newest.machines {
        return Ok(Written::Written(newest));
    }
    let changes = changes(&newest.machines, &machines);
    let written = insert(tx, &newest, &machines, changes, by, reason, restores).await?;
    tx.execute(EVENT, &[&format!("roster-r{}", written.rev)])
        .await?;
    Ok(Written::Written(written))
}

fn replaced(
    machines: &Value,
    newest: &Revision,
    nodes: &HashMap<String, Node>,
) -> Result<Vec<Entry>, Vec<Fault>> {
    let mut machines = parse(machines)?;
    let mut faults = Vec::new();
    for (name, node) in nodes {
        let listed = machines.iter().position(|entry| entry.name == *name);
        match (node, listed) {
            (Node::Joined, None) => faults.push((
                "machines".to_owned(),
                format!("{name} is a joined node: rename or remove the node, not only its entry"),
            )),
            // Without its entry the machine would join with an assumed role.
            (Node::Invited, None) => faults.push((
                "machines".to_owned(),
                format!("{name} is an invited node: remove the node, not only its entry"),
            )),
            (Node::Joined, Some(i)) if !machines[i].lifecycle.active() => faults.push((
                format!("machines[{i}].lifecycle"),
                format!("{name} is a joined node: it is joined or draining until it is removed"),
            )),
            _ => {}
        }
    }
    if !faults.is_empty() {
        faults.sort();
        return Err(faults);
    }
    for entry in &mut machines {
        // Roles the person changed are chosen, so the next report must not settle them.
        if newest
            .entry(&entry.name)
            .is_none_or(|old| old.roles != entry.roles)
        {
            entry.roles_assumed = false;
        }
    }
    Ok(machines)
}

/// An undo brings back what people wrote. Whether a node was invited, joined or was removed since is a fact it cannot
/// take back: an invited or joined node keeps an entry, and a removed one does not become the person's own machine again.
fn restored(
    mut machines: Vec<Entry>,
    newest: &Revision,
    nodes: &HashMap<String, Node>,
) -> Vec<Entry> {
    for entry in &mut machines {
        let follows_node = entry.lifecycle.active() && !entry.has(Role::UserComputer);
        entry.lifecycle = match nodes.get(&entry.name) {
            Some(Node::Joined) if !entry.lifecycle.active() => Lifecycle::Joined,
            Some(Node::Removed) if follows_node => Lifecycle::Retired,
            Some(Node::Invited) if follows_node && entry.lifecycle == Lifecycle::Joined => {
                Lifecycle::Preparing
            }
            _ => entry.lifecycle,
        };
    }
    for entry in &newest.machines {
        if matches!(nodes.get(&entry.name), Some(Node::Invited | Node::Joined))
            && machines.iter().all(|kept| kept.name != entry.name)
        {
            machines.push(entry.clone());
        }
    }
    machines
}

async fn insert(
    tx: &Transaction<'_>,
    newest: &Revision,
    machines: &[Entry],
    changes: Vec<Value>,
    by: &Value,
    reason: &str,
    restores: Option<i32>,
) -> Result<Revision, StoreError> {
    let row = tx
        .query_one(
            INSERT,
            &[
                &(newest.rev + 1),
                by,
                &reason,
                &newest.rev,
                &Json(machines),
                &Json(changes),
                &restores,
            ],
        )
        .await?;
    Ok(Revision::from_row(&row))
}

fn changes(before: &[Entry], after: &[Entry]) -> Vec<Value> {
    crate::settings::changes(&by_name(before), &by_name(after))
}

/// Keyed by name, so that a change reads `box.roles` wherever the entry stands in the list.
fn by_name(machines: &[Entry]) -> Value {
    let fields = machines.iter().map(|entry| {
        let mut value = serde_json::to_value(entry).expect("an entry is plain data");
        if let Some(fields) = value.as_object_mut() {
            fields.shift_remove("name");
        }
        (entry.name.clone(), value)
    });
    Value::Object(fields.collect::<Map<_, _>>())
}

/// The registry's own edit, beside the change of a node. The caller holds the events lock.
async fn amend(
    tx: &Transaction<'_>,
    by: &Value,
    reason: &str,
    change: impl FnOnce(&mut Vec<Entry>),
) -> Result<(), StoreError> {
    let newest = current(tx).await?;
    let mut machines = newest.machines.clone();
    change(&mut machines);
    if machines != newest.machines {
        let changes = changes(&newest.machines, &machines);
        insert(tx, &newest, &machines, changes, by, reason, None).await?;
    }
    Ok(())
}

fn assumed(name: &str, lifecycle: Lifecycle) -> Entry {
    Entry {
        name: name.to_owned(),
        roles: vec![Role::LinuxBuildServer],
        roles_assumed: true,
        lifecycle,
        ..Entry::default()
    }
}

/// An invite creates the entry of its name or reuses it. Roles the caller gave must stack with the rest of the roster.
pub(super) async fn invited(
    tx: &Transaction<'_>,
    name: &str,
    roles: Option<&[Role]>,
    by: &Value,
) -> Result<Vec<Fault>, StoreError> {
    let newest = current(tx).await?;
    let mut machines = newest.machines.clone();
    let known = machines.iter().position(|entry| entry.name == name);
    let entry = match known {
        Some(i) => &mut machines[i],
        None => {
            machines.push(assumed(name, Lifecycle::Preparing));
            machines.last_mut().expect("an entry was just added")
        }
    };
    if entry.lifecycle == Lifecycle::Retired {
        entry.lifecycle = Lifecycle::Preparing;
    }
    let reason = if let Some(roles) = roles {
        entry.roles = roles.to_vec();
        entry.roles_assumed = false;
        "Invited as a node with these roles"
    } else if known.is_none() {
        "Invited as a node. No role was given, so linux_build_server is assumed until the owner or the node's first \
         report settles it"
    } else {
        "Invited as a node again"
    };
    if roles.is_some() {
        let faults = entry::check(&machines);
        if !faults.is_empty() {
            return Ok(faults);
        }
    }
    if machines != newest.machines {
        let changes = changes(&newest.machines, &machines);
        insert(tx, &newest, &machines, changes, by, reason, None).await?;
    }
    Ok(Vec::new())
}

/// The entry follows its node to `next`, except where the person's word stands.
fn step(machines: &mut Vec<Entry>, name: &str, next: Lifecycle) {
    let Some(entry) = machines.iter_mut().find(|entry| entry.name == name) else {
        machines.push(assumed(name, next));
        return;
    };
    entry.lifecycle = match (entry.lifecycle, next) {
        // Only the person ends a drain. A new token does not.
        (Lifecycle::Draining, Lifecycle::Joined | Lifecycle::Preparing) => Lifecycle::Draining,
        // The person uses a user computer with or without a node on it.
        (now, Lifecycle::Preparing | Lifecycle::Retired) if entry.has(Role::UserComputer) => now,
        _ => next,
    };
}

pub(super) async fn joined(tx: &Transaction<'_>, name: &str) -> Result<(), StoreError> {
    let by = json!({"kind": "node", "node": name});
    amend(tx, &by, "The node joined", |machines| {
        step(machines, name, Lifecycle::Joined);
    })
    .await
}

pub(super) async fn left(
    tx: &Transaction<'_>,
    name: &str,
    renew: bool,
    by: &Value,
) -> Result<(), StoreError> {
    let (reason, lifecycle) = if renew {
        (
            "The node's token was replaced, so it has to join again",
            Lifecycle::Preparing,
        )
    } else {
        ("The node was removed", Lifecycle::Retired)
    };
    amend(tx, by, reason, |machines| step(machines, name, lifecycle)).await
}

pub(super) async fn renamed(
    tx: &Transaction<'_>,
    from: &str,
    to: &str,
    by: &Value,
) -> Result<(), StoreError> {
    let newest = current(tx).await?;
    let mut machines = newest.machines.clone();
    rename(&mut machines, from, to);
    // One change, which an undo to an earlier revision reads back (`RENAMES`).
    let changes = vec![json!({"path": format!("{from}.name"), "from": from, "to": to})];
    insert(
        tx,
        &newest,
        &machines,
        changes,
        by,
        "The node was renamed",
        None,
    )
    .await?;
    Ok(())
}

fn rename(machines: &mut [Entry], from: &str, to: &str) {
    for entry in machines {
        if entry.name == from {
            to.clone_into(&mut entry.name);
        }
        if entry.read_by.as_deref() == Some(from) {
            entry.read_by = Some(to.to_owned());
        }
    }
}

/// A node's first report settles the roles nobody chose.
pub(super) async fn settled(
    tx: &Transaction<'_>,
    name: &str,
    facts: &Facts,
) -> Result<(), StoreError> {
    let by = json!({"kind": "node", "node": name});
    let reason = "The node's first report settled its assumed role";
    amend(tx, &by, reason, |machines| {
        if let Some(entry) = machines
            .iter_mut()
            .find(|entry| entry.name == name && entry.roles_assumed)
        {
            entry.roles = entry::reported_roles(facts);
            entry.roles_assumed = false;
        }
    })
    .await
}
