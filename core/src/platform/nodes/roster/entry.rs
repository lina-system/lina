//! One machine's entry and the strict reading of a whole roster (docs/core/machines.md, The roster). Every fault names
//! the field it is about, as `machines[1].roles[0]`.

use std::collections::HashSet;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::nodes::{Facts, Os, baseline};

/// The path of the offending field and what is wrong with it.
pub type Fault = (String, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    MainCore,
    UserComputer,
    GpuServer,
    LinuxBuildServer,
    MacBuildMachine,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    #[default]
    Preparing,
    Conformed,
    Joined,
    Draining,
    Retired,
}

impl Lifecycle {
    /// Whether the machine is in use, and so one of the person's own machines.
    pub fn active(self) -> bool {
        matches!(self, Self::Joined | Self::Draining)
    }
}

/// What starting the person's own session on the machine empties.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Drains {
    Gpus,
    Node,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reserved {
    pub memory_mib: u64,
    pub cpus: u32,
}

/// Why the machine has it and since when (`YYYY-MM-DD`) are read as empty when missing, so that `check` names the field.
/// Its numbers read only from a `Value`: serde_json's `arbitrary_precision` breaks them in a tagged enum read from text.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AddOn {
    OwnerWindow {
        #[serde(default)]
        reason: String,
        #[serde(default)]
        date: String,
        drains: Drains,
    },
    AttachableAccelerator {
        #[serde(default)]
        reason: String,
        #[serde(default)]
        date: String,
        name: String,
    },
    ExtraService {
        #[serde(default)]
        reason: String,
        #[serde(default)]
        date: String,
        name: String,
        reservation: Reserved,
        /// The name of the service's scoped key, never the key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_name: Option<String>,
    },
    UnsteadyLink {
        #[serde(default)]
        reason: String,
        #[serde(default)]
        date: String,
    },
}

impl AddOn {
    /// What tells it from another of its kind. A machine has at most one of a kind without a name.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::AttachableAccelerator { name, .. } | Self::ExtraService { name, .. } => {
                Some(name)
            }
            Self::OwnerWindow { .. } | Self::UnsteadyLink { .. } => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Identity {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// The machine's public host key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_key: Option<String>,
    /// The name of its model gateway key, never the key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway_key_name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Exception {
    /// The `id` of a baseline item. For an add-on with a name `<id>:<name>`, because two of them share their ids.
    pub item: String,
    pub reason: String,
    /// `YYYY-MM-DD`.
    pub date: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kept {
    Original,
    Rebuildable,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DataArea {
    /// Stays the same when the area moves, so that a backup rule or a lint can name it.
    pub id: String,
    pub kind: Kept,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Declared,
    Partial,
    Proven,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Proof {
    pub capability: String,
    pub level: Level,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// `YYYY-MM-DD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// The last step that passed, for `partial`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Entry {
    pub name: String,
    pub roles: Vec<Role>,
    /// Nobody chose the roles yet: the first report of the machine's node settles them.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub roles_assumed: bool,
    pub lifecycle: Lifecycle,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub add_ons: Vec<AddOn>,
    #[serde(skip_serializing_if = "is_default")]
    pub identity: Identity,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exceptions: Vec<Exception>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub data: Vec<DataArea>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub proofs: Vec<Proof>,
    /// The machine whose read-only check reports for this one, which has neither a node nor the helper.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_by: Option<String>,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

impl Entry {
    pub fn has(&self, role: Role) -> bool {
        self.roles.contains(&role)
    }
}

pub(super) fn reported_roles(facts: &Facts) -> Vec<Role> {
    match facts.os {
        Os::Macos => vec![Role::MacBuildMachine],
        Os::Linux if facts.gpus.is_empty() => vec![Role::LinuxBuildServer],
        Os::Linux => vec![Role::GpuServer, Role::LinuxBuildServer],
    }
}

const INVALID_NAME: &str = "must be 1 to 64 characters with no space around them";

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.trim() == name && name.chars().count() <= 64 && !name.contains('\0')
}

/// Reads the `machines` of an edit. An unknown field, role or add-on is refused, and so is a value a machine reports.
pub fn parse(machines: &Value) -> Result<Vec<Entry>, Vec<Fault>> {
    let mut faults = Vec::new();
    no_nul(machines, "machines", &mut faults);
    if !faults.is_empty() {
        return Err(faults);
    }
    let entries: Vec<Entry> = serde_path_to_error::deserialize(machines).map_err(|error| {
        let path = match error.path().to_string().as_str() {
            "." => "machines".to_owned(),
            path => format!("machines{path}"),
        };
        vec![(path, error.into_inner().to_string())]
    })?;
    let faults = check(&entries);
    if faults.is_empty() {
        Ok(entries)
    } else {
        Err(faults)
    }
}

/// PostgreSQL's jsonb holds no NUL character.
fn no_nul(value: &Value, path: &str, faults: &mut Vec<Fault>) {
    match value {
        Value::String(text) if text.contains('\0') => {
            faults.push((path.to_owned(), "holds a NUL character".to_owned()));
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                no_nul(item, &format!("{path}[{i}]"), faults);
            }
        }
        Value::Object(fields) => {
            for (key, item) in fields {
                no_nul(item, &format!("{path}.{key}"), faults);
            }
        }
        _ => {}
    }
}

struct Faults(Vec<Fault>);

impl Faults {
    fn add(&mut self, path: String, fault: impl Into<String>) {
        self.0.push((path, fault.into()));
    }

    fn filled(&mut self, path: String, text: &str) {
        if text.trim().is_empty() {
            self.add(path, "must not be empty");
        }
    }

    fn date(&mut self, path: String, text: &str) {
        if NaiveDate::parse_from_str(text, "%Y-%m-%d").is_err() {
            self.add(path, "must be a date as YYYY-MM-DD");
        }
    }
}

/// The rules between fields and between machines (docs/core/machines.md, Stacking roles on one machine).
pub(super) fn check(entries: &[Entry]) -> Vec<Fault> {
    let mut faults = Faults(Vec::new());
    let mut names = HashSet::new();
    let mut core: Option<&str> = None;
    for (i, entry) in entries.iter().enumerate() {
        let at = |field: &str| format!("machines[{i}].{field}");
        if !valid_name(&entry.name) {
            faults.add(at("name"), INVALID_NAME);
        } else if !names.insert(entry.name.as_str()) {
            faults.add(at("name"), format!("{} is listed twice", entry.name));
        }
        roles(entry, &at, &mut core, &mut faults);
        add_ons(entry, &at, &mut faults);
        let identity = &entry.identity;
        for (field, text) in [
            ("identity.network_name", &identity.network_name),
            ("identity.address", &identity.address),
            ("identity.host_key", &identity.host_key),
            ("identity.gateway_key_name", &identity.gateway_key_name),
        ] {
            if let Some(text) = text {
                faults.filled(at(field), text);
            }
        }
        for (j, tag) in identity.tags.iter().enumerate() {
            faults.filled(at(&format!("identity.tags[{j}]")), tag);
        }
        for (j, exception) in entry.exceptions.iter().enumerate() {
            faults.filled(at(&format!("exceptions[{j}].item")), &exception.item);
            if let Some(valid) = baseline::misnamed(&exception.item, &entry.add_ons) {
                let fault = if valid.is_empty() {
                    "is an item of an add-on that this machine does not have".to_owned()
                } else {
                    format!("must name one add-on: {}", valid.join(", "))
                };
                faults.add(at(&format!("exceptions[{j}].item")), fault);
            }
            if entry.exceptions[..j]
                .iter()
                .any(|other| other.item == exception.item)
            {
                faults.add(at(&format!("exceptions[{j}].item")), "is listed twice");
            }
            faults.filled(at(&format!("exceptions[{j}].reason")), &exception.reason);
            faults.date(at(&format!("exceptions[{j}].date")), &exception.date);
        }
        let mut areas = HashSet::new();
        for (j, area) in entry.data.iter().enumerate() {
            let path = at(&format!("data[{j}].id"));
            faults.filled(path.clone(), &area.id);
            if !areas.insert(&area.id) {
                faults.add(path, format!("{} is listed twice", area.id));
            }
        }
        proofs(entry, &at, &mut faults);
        if let Some(reader) = &entry.read_by
            && (*reader == entry.name || entries.iter().all(|other| other.name != *reader))
        {
            faults.add(at("read_by"), "must name another machine of the roster");
        }
    }
    faults.0
}

fn roles<'a>(
    entry: &'a Entry,
    at: &impl Fn(&str) -> String,
    core: &mut Option<&'a str>,
    faults: &mut Faults,
) {
    if entry.roles.is_empty() {
        faults.add(at("roles"), "must name at least one role");
    }
    for (j, role) in entry.roles.iter().enumerate() {
        let path = at(&format!("roles[{j}]"));
        if entry.roles[..j].contains(role) {
            faults.add(path, "is listed twice");
            continue;
        }
        match role {
            Role::MainCore => {
                if let Some(first) = core {
                    faults.add(path, format!("{first} already holds main_core"));
                } else {
                    *core = Some(&entry.name);
                }
            }
            Role::UserComputer => {}
            Role::GpuServer | Role::LinuxBuildServer | Role::MacBuildMachine
                if entry.has(Role::UserComputer) =>
            {
                faults.add(path, "user_computer combines only with main_core");
            }
            Role::MacBuildMachine if entry.has(Role::GpuServer) => {
                faults.add(path, "gpu_server runs on Linux only");
            }
            Role::MacBuildMachine if entry.has(Role::LinuxBuildServer) => {
                faults.add(
                    path,
                    "a machine is either linux_build_server or mac_build_machine",
                );
            }
            Role::GpuServer | Role::LinuxBuildServer | Role::MacBuildMachine => {}
        }
    }
}

fn add_ons(entry: &Entry, at: &impl Fn(&str) -> String, faults: &mut Faults) {
    for (j, add_on) in entry.add_ons.iter().enumerate() {
        let field = |name: &str| at(&format!("add_ons[{j}].{name}"));
        let (AddOn::OwnerWindow { reason, date, .. }
        | AddOn::AttachableAccelerator { reason, date, .. }
        | AddOn::ExtraService { reason, date, .. }
        | AddOn::UnsteadyLink { reason, date }) = add_on;
        faults.filled(field("reason"), reason);
        faults.date(field("date"), date);
        let kind = match add_on {
            AddOn::OwnerWindow { .. } => "owner_window",
            AddOn::AttachableAccelerator { .. } => "attachable_accelerator",
            AddOn::ExtraService { .. } => "extra_service",
            AddOn::UnsteadyLink { .. } => "unsteady_link",
        };
        if entry.has(Role::UserComputer) && !entry.has(Role::MainCore) {
            let fault = "needs a node, and a user computer that is not also main_core has none";
            faults.add(field("kind"), format!("{kind} {fault}"));
        }
        let name = add_on.name();
        let twice = entry.add_ons[..j].iter().any(|other| {
            std::mem::discriminant(other) == std::mem::discriminant(add_on) && other.name() == name
        });
        if twice {
            let path = field(if name.is_some() { "name" } else { "kind" });
            faults.add(path, "is listed twice");
        }
        if name.is_some_and(|name| !valid_name(name)) {
            faults.add(field("name"), INVALID_NAME);
        }
        if let AddOn::ExtraService {
            key_name: Some(key),
            ..
        } = add_on
        {
            faults.filled(field("key_name"), key);
        }
    }
}

fn proofs(entry: &Entry, at: &impl Fn(&str) -> String, faults: &mut Faults) {
    for (j, proof) in entry.proofs.iter().enumerate() {
        let field = |name: &str| at(&format!("proofs[{j}].{name}"));
        faults.filled(field("capability"), &proof.capability);
        if entry.proofs[..j]
            .iter()
            .any(|other| other.capability == proof.capability)
        {
            faults.add(field("capability"), "is listed twice");
        }
        if proof.level == Level::Proven {
            faults.filled(field("check"), proof.check.as_deref().unwrap_or_default());
        }
        if proof.level == Level::Partial {
            faults.filled(field("step"), proof.step.as_deref().unwrap_or_default());
        }
        if proof.date.is_some() || proof.level == Level::Proven {
            faults.date(field("date"), proof.date.as_deref().unwrap_or_default());
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn paths(machines: Value) -> Vec<String> {
        parse(&machines)
            .unwrap_err()
            .into_iter()
            .map(|(path, _)| path)
            .collect()
    }

    fn with(field: &str, value: Value) -> Value {
        let mut entry = json!({"name": "box", "roles": ["linux_build_server"]});
        entry[field] = value;
        json!([entry])
    }

    #[test]
    fn a_full_entry_is_read_back_as_it_was_written() {
        let machines = json!([
            {
                "name": "attic", "roles": ["main_core", "gpu_server", "linux_build_server"], "lifecycle": "joined",
                "add_ons": [
                    {"kind": "owner_window", "reason": "Games", "date": "2026-12-01", "drains": "gpus"},
                    {"kind": "attachable_accelerator", "reason": "Shared", "date": "2026-12-02", "name": "dock"},
                    {"kind": "extra_service", "reason": "Answers a club's questions", "date": "2026-12-03",
                     "name": "bot", "reservation": {"memory_mib": 2048, "cpus": 1}, "key_name": "club-bot"},
                    {"kind": "unsteady_link", "reason": "Wireless only", "date": "2026-12-04"}
                ],
                "identity": {"network_name": "attic.example", "address": "192.0.2.7", "tags": ["build"],
                             "host_key": "ssh-ed25519 AAAA", "gateway_key_name": "attic"},
                "exceptions": [{"item": "thermal-log", "reason": "Fan fault", "date": "2026-12-01"}],
                "data": [{"id": "photos", "kind": "original"}, {"id": "cache", "kind": "rebuildable"}],
                "proofs": [{"capability": "network_install", "level": "partial", "step": "boot menu"},
                           {"capability": "gpu", "level": "proven", "check": "gpu-fixture", "date": "2026-12-02"}]
            },
            {"name": "tablet", "roles": ["user_computer"], "lifecycle": "joined", "read_by": "attic"}
        ]);
        let entries = parse(&machines).unwrap();
        assert_eq!(serde_json::to_value(&entries).unwrap(), machines);
    }

    #[test]
    fn a_refused_roster_names_the_offending_field() {
        for (machines, path) in [
            (json!([{"roles": ["gpu_server"]}]), "machines[0].name"),
            (json!([{"name": "box"}]), "machines[0].roles"),
            (
                with("roles", json!(["gpu_server", "mainframe"])),
                "machines[0].roles[1]",
            ),
            (
                with("add_ons", json!([{"kind": "sidecar"}])),
                "machines[0].add_ons[0].kind",
            ),
            (
                json!([{"name": "box", "roles": ["gpu_server"]}, {"name": "box", "roles": ["gpu_server"]}]),
                "machines[1].name",
            ),
            (
                json!([{"name": "a", "roles": ["main_core"]}, {"name": "b", "roles": ["gpu_server", "main_core"]}]),
                "machines[1].roles[1]",
            ),
            (
                with("roles", json!(["user_computer", "linux_build_server"])),
                "machines[0].roles[1]",
            ),
            (
                with("roles", json!(["gpu_server", "user_computer"])),
                "machines[0].roles[0]",
            ),
            (
                with("roles", json!(["linux_build_server", "mac_build_machine"])),
                "machines[0].roles[1]",
            ),
            (
                with("roles", json!(["gpu_server", "mac_build_machine"])),
                "machines[0].roles[1]",
            ),
            (
                with(
                    "exceptions",
                    json!([{"item": "timer", "date": "2026-12-01"}]),
                ),
                "machines[0].exceptions[0].reason",
            ),
            (
                with(
                    "exceptions",
                    json!([{"item": "timer", "reason": "kept", "date": "yesterday"}]),
                ),
                "machines[0].exceptions[0].date",
            ),
            (
                with("exceptions", json!([{"item": "timer", "reason": "kept"}])),
                "machines[0].exceptions[0].date",
            ),
            (
                with(
                    "exceptions",
                    json!([{"item": "timer", "reason": "kept", "date": "2026-12-01"},
                           {"item": "timer", "reason": "kept longer", "date": "2026-12-02"}]),
                ),
                "machines[0].exceptions[1].item",
            ),
            (
                with(
                    "data",
                    json!([{"id": "a", "kind": "original"}, {"id": "a", "kind": "original"}]),
                ),
                "machines[0].data[1].id",
            ),
            (
                with("identity", json!({"host_key": "a\u{0}b"})),
                "machines[0].identity.host_key",
            ),
            (with("read_by", json!("box")), "machines[0].read_by"),
        ] {
            assert_eq!(paths(machines.clone()), [path], "{machines}");
        }
    }

    #[test]
    fn what_a_machine_reports_is_refused_in_an_edit() {
        for field in ["live", "node", "pressure", "allocation"] {
            let faults = parse(&with(field, json!({"avail_cpus": 4}))).unwrap_err();
            assert_eq!(faults[0].0, format!("machines[0].{field}"));
        }
    }

    #[test]
    fn every_add_on_says_why_and_since_when() {
        for add_on in [
            json!({"kind": "owner_window", "drains": "node"}),
            json!({"kind": "attachable_accelerator", "name": "dock"}),
            json!({"kind": "extra_service", "name": "bot", "reservation": {"memory_mib": 1, "cpus": 1}}),
            json!({"kind": "unsteady_link"}),
        ] {
            let mut full = add_on;
            full["reason"] = json!("A club");
            full["date"] = json!("2026-12-01");
            assert!(parse(&with("add_ons", json!([full]))).is_ok(), "{full}");
            for (field, wrong) in [("reason", " "), ("date", "yesterday")] {
                let path = format!("machines[0].add_ons[0].{field}");
                let mut refused = full.clone();
                refused[field] = json!(wrong);
                assert_eq!(paths(with("add_ons", json!([refused]))), [path.as_str()]);
                refused.as_object_mut().unwrap().remove(field);
                assert_eq!(paths(with("add_ons", json!([refused]))), [path.as_str()]);
            }
        }
    }

    #[test]
    fn a_user_computer_without_a_node_takes_no_add_on() {
        for add_on in [
            json!({"kind": "owner_window", "reason": "Games", "date": "2026-12-01", "drains": "node"}),
            json!({"kind": "attachable_accelerator", "reason": "Shared", "date": "2026-12-01", "name": "dock"}),
            json!({"kind": "unsteady_link", "reason": "Wireless", "date": "2026-12-01"}),
            json!({"kind": "extra_service", "reason": "A club", "date": "2026-12-01", "name": "bot",
                   "reservation": {"memory_mib": 1, "cpus": 1}}),
        ] {
            let on = |roles: Value| json!([{"name": "desk", "roles": roles, "add_ons": [add_on]}]);
            let faults = parse(&on(json!(["user_computer"]))).unwrap_err();
            assert_eq!(faults.len(), 1, "{faults:?}");
            assert_eq!(faults[0].0, "machines[0].add_ons[0].kind");
            let kind = add_on["kind"].as_str().unwrap();
            let why = "needs a node, and a user computer that is not also main_core has none";
            assert_eq!(faults[0].1, format!("{kind} {why}"));
            assert!(
                parse(&on(json!(["user_computer", "main_core"]))).is_ok(),
                "{add_on}"
            );
        }
    }

    #[test]
    fn add_ons_of_one_kind_are_told_apart_by_their_names() {
        let service = |name: &str| {
            json!({"kind": "extra_service", "reason": "A club", "date": "2026-12-01", "name": name,
                   "reservation": {"memory_mib": 1, "cpus": 1}})
        };
        let link = json!({"kind": "unsteady_link", "reason": "Wireless", "date": "2026-12-01"});
        assert!(parse(&with("add_ons", json!([service("bot"), service("radio")]))).is_ok());
        for (twice, field) in [
            (json!([service("bot"), service("bot")]), "name"),
            (json!([service("bot"), service("bot ")]), "name"),
            (json!([link, link]), "kind"),
        ] {
            let path = format!("machines[0].add_ons[1].{field}");
            assert_eq!(paths(with("add_ons", twice)), [path.as_str()]);
        }
    }

    #[test]
    fn an_exception_for_a_named_add_on_says_which_one() {
        let faults = |add_ons: &[&str], item: &str| {
            let add_ons: Vec<Value> = add_ons
                .iter()
                .map(|name| {
                    json!({"kind": "extra_service", "reason": "A club", "date": "2026-12-01", "name": name,
                           "reservation": {"memory_mib": 1, "cpus": 1}})
                })
                .collect();
            let mut machines = with("add_ons", json!(add_ons));
            machines[0]["exceptions"] =
                json!([{"item": item, "reason": "Agreed", "date": "2026-12-01"}]);
            parse(&machines).err().unwrap_or_default()
        };
        let path = "machines[0].exceptions[0].item".to_owned();
        let choose = "must name one add-on: extra-service-key:bot, extra-service-key:radio";
        for item in ["extra-service-key", "extra-service-key:tv"] {
            assert_eq!(
                faults(&["bot", "radio"], item),
                [(path.clone(), choose.to_owned())],
                "{item}"
            );
        }
        let none = "is an item of an add-on that this machine does not have";
        assert_eq!(
            faults(&[], "extra-service-key:bot"),
            [(path, none.to_owned())]
        );
        // The last is a service that no baseline lists.
        for item in ["extra-service-key:radio", "host-toolchains", "thermal-log"] {
            assert!(faults(&["bot", "radio"], item).is_empty(), "{item}");
        }
    }

    #[test]
    fn an_extra_service_needs_its_reservation() {
        let faults = parse(&with(
            "add_ons",
            json!([{"kind": "extra_service", "name": "bot", "reason": "A club", "date": "2026-12-01"}]),
        ))
        .unwrap_err();
        assert_eq!(faults[0].0, "machines[0].add_ons[0]");
        assert!(faults[0].1.contains("reservation"), "{faults:?}");
    }

    #[test]
    fn an_installation_may_have_no_main_core_yet() {
        assert!(parse(&json!([])).is_ok());
        assert!(parse(&with("roles", json!(["main_core", "user_computer"]))).is_ok());
        assert!(parse(&with("roles", json!(["linux_build_server"]))).is_ok());
    }
}
