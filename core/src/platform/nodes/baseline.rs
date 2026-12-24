//! What must be on a machine and what must not, as shipped data (docs/core/machines.md, Baseline per role): one list
//! for every machine, one per role and one per add-on. The conformance checks, the install path and the manual read
//! these lists. `scripts/ci/check_role_baselines.py` holds the rules between items.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Os;
use super::roster::{AddOn, Exception, Role};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The probe must find it as described.
    Required,
    /// It may be missing. When it is there, it must be as described.
    Optional,
    /// The probe must not find it, except where another item of the machine's list names it.
    Forbidden,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub id: String,
    pub why: String,
    pub state: State,
    /// The systems the item applies to, all when empty. `merged` does not know the machine's system, so it keeps the item.
    /// On another system the check does not apply, which is not a pass.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub os: Vec<Os>,
    /// Only on a forbidden item: whether removing it can lose data, so that the person has to approve it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holds_data: Option<bool>,
    pub check: Check,
    /// The items that must be in place before this one is started. One for another system counts as in place.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    /// The check cannot pass before the machine's node has joined.
    pub needs_join: bool,
    pub probe: Probe,
}

/// What to look at. A service, runtime or container named here also covers the ports its processes listen on,
/// and those the service manager holds for it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Probe {
    Os {
        any: Vec<Os>,
    },
    ClockSynced {},
    /// The address comes from the installation's settings, or from the join command before the join.
    Reach {
        target: Endpoint,
    },
    /// What listens at this address, when the address is this machine's own: its process, service or container. The address
    /// comes from where `Reach` takes it.
    ListensHere {
        target: Endpoint,
    },
    /// The private network's client and the service it runs as. It is present when it is installed, even where the
    /// `tailscale` command is not on the path, and as described when the client answers.
    PrivateNetwork {},
    NodePolling {},
    /// Every port open to other machines belongs to something the machine's list names. Ports that programs shipped with the
    /// operating system open do not count. On a user computer, ports of the person's own apps do not fail it either: the
    /// report lists program and port without a verdict. An undeclared port that LINA or an add-on opened fails there too,
    /// and a process whose program cannot be named is reported as unknown.
    InboundPortsDeclared {},
    /// The floor is the node's own (`--disk-floor`).
    FreeDiskAboveFloor {},
    SecretsReadableByRuns {},
    /// The core takes this machine as one of the person's own devices.
    OwnerDevice {},
    Helper {
        grants: Vec<Grant>,
    },
    ServesOtherMachines {},
    /// Units of the machine's service manager. A unit is present when it is enabled. At least one of those present must run,
    /// and one that waits for a connection counts as running: a socket unit, or SSH on macOS between logins.
    Service {
        units: Vec<String>,
    },
    Container {
        name: String,
    },
    /// The runtime answers, and these units belong to it.
    ContainerRuntime {
        units: Vec<String>,
    },
    /// The base image built from this file of the repository, at the installation's digest. It is never evicted.
    BaseImage {
        recipe: String,
    },
    SeparateWorkVolume {},
    /// The cap is the default. One set on the node wins.
    Cache {
        store: Store,
        cap_gib: u64,
        evict: Evict,
    },
    /// Build runs share this parent group and its joint memory and CPU limits.
    BuildSlice {
        units: Vec<String>,
    },
    LeftByRuns {
        objects: Vec<RunObject>,
    },
    /// Commands on the path of the host's work user.
    Commands {
        names: Vec<String>,
    },
    /// The installed version is the one the installation pinned.
    Pinned {
        what: Tool,
    },
    PackagesApplied {},
    SignsWithoutDialog {},
    AwakeOnPower {},
    PersonalAccounts {},
    /// The driver is the version the passing kit proofs ran on.
    GpuDriverAsProven {},
    GpuContainerRuntime {},
    GpuKitsProven {},
    /// Each area has a scheduled backup and a restore from it that passed.
    Backups {
        areas: Vec<String>,
    },
    OwnerSession {},
    OwnerSessionDrains {},
    AcceleratorReady {},
    ExtraService {},
    ExtraServiceReserved {},
    ExtraServiceKeyScoped {},
    NodeMarks {
        steady: bool,
        fast_link: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Endpoint {
    Core,
    ModelGateway,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    Accessibility,
    ScreenRecording,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Store {
    /// The node's `--warm-root`: build folders and package caches.
    Warm,
    /// `files/` and `tasks/` in the node's folder. A model file that a run fetched is in `files/`. A tool's own model files
    /// are part of its install.
    Files,
    /// The container runtime's images, without the pinned base image.
    Images,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Evict {
    OldestUseFirst,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunObject {
    Account,
    Container,
    Database,
    Folder,
    Port,
    Process,
    Schedule,
    Service,
    Timer,
    Volume,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    Xcode,
    CommandLineTools,
    SimulatorRuntimes,
}

/// One shipped file.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Baseline {
    /// Roles whose items this one has too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub includes: Vec<Role>,
    pub items: Vec<Item>,
}

macro_rules! shipped {
    ($($name:ident = $path:literal;)*) => {
        $(pub static $name: LazyLock<Baseline> = LazyLock::new(|| read(include_str!(concat!("baseline/", $path))));)*

        #[cfg(test)]
        const SHIPPED: &[(&str, &LazyLock<Baseline>)] = &[$(($path, &$name)),*];
    };
}

shipped! {
    COMMON = "common.json";
    MAIN_CORE = "roles/main_core.json";
    USER_COMPUTER = "roles/user_computer.json";
    GPU_SERVER = "roles/gpu_server.json";
    LINUX_BUILD_SERVER = "roles/linux_build_server.json";
    MAC_BUILD_MACHINE = "roles/mac_build_machine.json";
    OWNER_WINDOW = "add_ons/owner_window.json";
    ATTACHABLE_ACCELERATOR = "add_ons/attachable_accelerator.json";
    EXTRA_SERVICE = "add_ons/extra_service.json";
    UNSTEADY_LINK = "add_ons/unsteady_link.json";
}

/// The list an item of a machine comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source<'a> {
    Role(Role),
    AddOn(&'a AddOn),
    Common,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed<'a> {
    /// `<id>`, or `<id>:<name>` for an item of an add-on with a name. Exceptions and reports name the item by it.
    pub id: String,
    /// The item's `after`, by the ids of this list.
    pub after: Vec<String>,
    pub item: &'static Item,
    pub from: Source<'a>,
    /// The machine's exception that names this item. The item stays, so that the deviation can be shown.
    pub excused: Option<&'a Exception>,
}

/// Highest first. The roster refuses the two build roles together, so neither outranks the other.
const PRECEDENCE: [Role; 5] = [
    Role::MainCore,
    Role::UserComputer,
    Role::GpuServer,
    Role::LinuxBuildServer,
    Role::MacBuildMachine,
];

fn of_role(role: Role) -> &'static Baseline {
    match role {
        Role::MainCore => &MAIN_CORE,
        Role::UserComputer => &USER_COMPUTER,
        Role::GpuServer => &GPU_SERVER,
        Role::LinuxBuildServer => &LINUX_BUILD_SERVER,
        Role::MacBuildMachine => &MAC_BUILD_MACHINE,
    }
}

fn of_add_on(add_on: &AddOn) -> &'static Baseline {
    match add_on {
        AddOn::OwnerWindow { .. } => &OWNER_WINDOW,
        AddOn::AttachableAccelerator { .. } => &ATTACHABLE_ACCELERATOR,
        AddOn::ExtraService { .. } => &EXTRA_SERVICE,
        AddOn::UnsteadyLink { .. } => &UNSTEADY_LINK,
    }
}

/// The name within its machine of the item `id`, as the list `from` calls it. Two add-ons of one kind share their items'
/// ids, so their names tell them apart.
fn full_id(id: &str, from: Source<'_>) -> String {
    match from {
        Source::AddOn(add_on) if of_add_on(add_on).items.iter().any(|item| item.id == id) => {
            match add_on.name() {
                Some(name) => format!("{id}:{name}"),
                None => id.to_owned(),
            }
        }
        _ => id.to_owned(),
    }
}

/// For an exception's `item` that means an item of a named add-on but names none of the machine's: the names it could
/// have. Any other text passes, because an exception may also name something no baseline lists.
pub(super) fn misnamed(item: &str, add_ons: &[AddOn]) -> Option<Vec<String>> {
    let id = item.split_once(':').map_or(item, |(id, _)| id);
    let has = |baseline: &Baseline| baseline.items.iter().any(|item| item.id == id);
    if !has(&ATTACHABLE_ACCELERATOR) && !has(&EXTRA_SERVICE) {
        return None;
    }
    let valid: Vec<String> = add_ons
        .iter()
        .filter(|add_on| has(of_add_on(add_on)))
        .filter_map(|add_on| Some(format!("{id}:{}", add_on.name()?)))
        .collect();
    (!valid.iter().any(|name| name == item)).then_some(valid)
}

/// The one list of a machine. Of several items with the same `id` the one of the highest role stays, whole, and any
/// role's outranks the common one. A role also answers for the items it includes. No add-on shares an `id` with a role
/// or the common list, and each add-on brings its own items, so two extra services are checked one by one and excused
/// one by one.
pub fn merged<'a>(
    roles: &[Role],
    add_ons: &'a [AddOn],
    exceptions: &'a [Exception],
) -> Vec<Listed<'a>> {
    let listed = |item: &'static Item, from: Source<'a>| {
        let id = full_id(&item.id, from);
        Listed {
            excused: exceptions.iter().find(|exception| exception.item == id),
            id,
            after: item.after.iter().map(|id| full_id(id, from)).collect(),
            item,
            from,
        }
    };
    let mut list: Vec<Listed<'a>> = Vec::new();
    let mut add = |baseline: &'static Baseline, from: Source<'a>| {
        for item in &baseline.items {
            if list.iter().all(|other| other.item.id != item.id) {
                list.push(listed(item, from));
            }
        }
    };
    for role in PRECEDENCE.into_iter().filter(|role| roles.contains(role)) {
        let baseline = of_role(role);
        add(baseline, Source::Role(role));
        for included in &baseline.includes {
            add(of_role(*included), Source::Role(role));
        }
    }
    add(&COMMON, Source::Common);
    for add_on in add_ons {
        let from = Source::AddOn(add_on);
        list.extend(
            of_add_on(add_on)
                .items
                .iter()
                .map(|item| listed(item, from)),
        );
    }
    list
}

/// Through a `Value`: serde_json's `arbitrary_precision` breaks the numbers of a tagged enum read from text.
fn read(text: &str) -> Baseline {
    let value: Value = serde_json::from_str(text).expect("a shipped baseline is JSON");
    serde_json::from_value(value).expect("a shipped baseline holds known items")
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::path::Path;

    use serde_json::json;

    use super::super::roster::{self, Entry, Reserved};
    use super::*;

    /// The state of the machine's item `id` and the list it comes from.
    fn find(roles: &[Role], id: &str) -> Option<(State, Source<'static>)> {
        let list = merged(roles, &[], &[]);
        let mut found = list.iter().filter(|listed| listed.item.id == id);
        let first = found.next().map(|listed| (listed.item.state, listed.from));
        assert_eq!(found.next(), None, "{id} is listed twice for {roles:?}");
        first
    }

    #[test]
    fn every_baseline_file_is_shipped_and_read_whole() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/platform/nodes/baseline");
        let mut files = 0;
        for part in ["", "roles", "add_ons"] {
            files += std::fs::read_dir(folder.join(part))
                .unwrap()
                .filter(|file| file.as_ref().unwrap().path().is_file())
                .count();
        }
        assert_eq!(files, SHIPPED.len());
        for (path, baseline) in SHIPPED {
            let text = std::fs::read_to_string(folder.join(path)).unwrap();
            let written: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(
                serde_json::to_value(&***baseline).unwrap(),
                written,
                "{path}"
            );
        }
    }

    #[test]
    fn a_machine_gets_the_items_of_all_its_roles_and_add_ons() {
        let add_ons: Vec<AddOn> = serde_json::from_value(json!([
            {"kind": "extra_service", "name": "bot", "reason": "A club", "date": "2026-12-01",
             "reservation": {"memory_mib": 2048, "cpus": 1}},
            {"kind": "extra_service", "name": "radio", "reason": "Music", "date": "2026-12-02",
             "reservation": {"memory_mib": 512, "cpus": 1}},
            {"kind": "unsteady_link", "reason": "Wireless only", "date": "2026-12-03"}
        ]))
        .unwrap();
        let roles = [Role::GpuServer, Role::LinuxBuildServer, Role::MainCore];
        let list = merged(&roles, &add_ons, &[]);
        let sources = |id: &str| -> Vec<Source<'_>> {
            let found = list.iter().filter(|listed| listed.item.id == id);
            found.map(|listed| listed.from).collect()
        };
        for (id, expected) in [
            ("database", vec![Source::Role(Role::MainCore)]),
            ("gpu-driver", vec![Source::Role(Role::GpuServer)]),
            ("image-cache", vec![Source::Role(Role::GpuServer)]),
            ("clock-sync", vec![Source::Common]),
            (
                "extra-service",
                vec![Source::AddOn(&add_ons[0]), Source::AddOn(&add_ons[1])],
            ),
            ("link-marks", vec![Source::AddOn(&add_ons[2])]),
            ("helper", vec![]),
            ("xcode", vec![]),
            ("owner-session", vec![]),
        ] {
            assert_eq!(sources(id), expected, "{id}");
        }
        let ids: HashSet<&str> = list.iter().map(|listed| listed.item.id.as_str()).collect();
        for baseline in [
            &MAIN_CORE,
            &GPU_SERVER,
            &LINUX_BUILD_SERVER,
            &COMMON,
            &EXTRA_SERVICE,
            &UNSTEADY_LINK,
        ] {
            for item in &baseline.items {
                assert!(ids.contains(item.id.as_str()), "{} is missing", item.id);
            }
        }
    }

    #[test]
    fn the_highest_role_wins_a_conflict_and_answers_for_the_item() {
        use Role::*;
        use State::*;
        for (roles, id, state, from) in [
            (
                &[LinuxBuildServer][..],
                "node-polling",
                Required,
                Source::Common,
            ),
            (
                &[UserComputer],
                "node-polling",
                Forbidden,
                Source::Role(UserComputer),
            ),
            (
                &[UserComputer, MainCore],
                "node-polling",
                Required,
                Source::Role(MainCore),
            ),
            (
                &[LinuxBuildServer],
                "build-slice",
                Optional,
                Source::Role(LinuxBuildServer),
            ),
            (
                &[LinuxBuildServer, MainCore],
                "build-slice",
                Required,
                Source::Role(MainCore),
            ),
            (
                &[LinuxBuildServer, MainCore],
                "container-runtime",
                Required,
                Source::Role(MainCore),
            ),
            (
                &[GpuServer, MainCore],
                "container-runtime",
                Required,
                Source::Role(MainCore),
            ),
            (
                &[LinuxBuildServer, MainCore],
                "host-toolchains",
                Forbidden,
                Source::Role(MainCore),
            ),
            // The GPU server includes the Linux build server's items, with or without that role beside it.
            (
                &[GpuServer],
                "slot-image",
                Required,
                Source::Role(GpuServer),
            ),
            (
                &[LinuxBuildServer, GpuServer],
                "slot-image",
                Required,
                Source::Role(GpuServer),
            ),
        ] {
            assert_eq!(find(roles, id), Some((state, from)), "{roles:?} {id}");
        }
        // The winner stays whole: the database's runtime does not start after an item of the build server.
        let list = merged(&[LinuxBuildServer, MainCore], &[], &[]);
        let runtime = list
            .iter()
            .find(|listed| listed.item.id == "container-runtime");
        assert_eq!(runtime.unwrap().item.after, Vec::<String>::new());
    }

    #[test]
    fn an_exception_excuses_only_the_item_it_names_and_leaves_it_in_the_list() {
        let service = |name: &str| AddOn::ExtraService {
            reason: "A club".to_owned(),
            date: "2026-12-01".to_owned(),
            name: name.to_owned(),
            reservation: Reserved {
                memory_mib: 1,
                cpus: 1,
            },
            key_name: None,
        };
        let add_ons = [service("bot"), service("radio")];
        let exceptions = [
            "host-toolchains",
            "extra-service-key:radio",
            // The roster refuses it. Here it must not excuse both services.
            "extra-service",
        ]
        .map(|item| Exception {
            item: item.to_owned(),
            reason: "Agreed".to_owned(),
            date: "2026-12-01".to_owned(),
        });
        let roles = [Role::LinuxBuildServer];
        let list = merged(&roles, &add_ons, &exceptions);
        let excused: Vec<_> = list
            .iter()
            .filter_map(|listed| Some((listed.id.as_str(), listed.from, listed.excused?)))
            .collect();
        assert_eq!(
            excused,
            [
                (
                    "host-toolchains",
                    Source::Role(Role::LinuxBuildServer),
                    &exceptions[0]
                ),
                (
                    "extra-service-key:radio",
                    Source::AddOn(&add_ons[1]),
                    &exceptions[1]
                ),
            ]
        );
        assert_eq!(list.len(), merged(&roles, &add_ons, &[]).len());
    }

    #[test]
    fn the_start_order_names_items_as_the_list_does() {
        let accelerator = |name: &str| AddOn::AttachableAccelerator {
            reason: "Shared".to_owned(),
            date: "2026-12-01".to_owned(),
            name: name.to_owned(),
        };
        let add_ons = [accelerator("dock"), accelerator("shelf")];
        let list = merged(&[Role::LinuxBuildServer], &add_ons, &[]);
        let ids: HashSet<&str> = list.iter().map(|listed| listed.id.as_str()).collect();
        assert_eq!(ids.len(), list.len());
        for listed in &list {
            for target in &listed.after {
                assert!(ids.contains(target.as_str()), "{}: {target}", listed.id);
            }
        }
        let proof = list
            .iter()
            .find(|listed| listed.id == "accelerator-proof:shelf");
        assert_eq!(
            proof.unwrap().after,
            ["accelerator-ready:shelf", "node-polling"]
        );
    }

    /// Every set of roles the roster accepts, alone, with each add-on and with all of them.
    fn accepted() -> Vec<Entry> {
        let roles = PRECEDENCE.map(|role| serde_json::to_value(role).unwrap());
        let add_ons = [
            json!({"kind": "owner_window", "reason": "Games", "date": "2026-12-01", "drains": "node"}),
            json!({"kind": "attachable_accelerator", "reason": "Shared", "date": "2026-12-01", "name": "dock"}),
            json!({"kind": "extra_service", "reason": "A club", "date": "2026-12-01", "name": "bot",
                   "reservation": {"memory_mib": 1, "cpus": 1}}),
            json!({"kind": "unsteady_link", "reason": "Wireless", "date": "2026-12-01"}),
        ];
        let mut sets = vec![json!([]), json!(add_ons)];
        sets.extend(add_ons.iter().map(|add_on| json!([add_on])));
        let mut entries = Vec::new();
        for bits in 1..1 << roles.len() {
            let held: Vec<&Value> = (0..roles.len())
                .filter(|i| bits & (1 << i) != 0)
                .map(|i| &roles[i])
                .collect();
            for add_ons in &sets {
                let machines = json!([{"name": "box", "roles": held, "add_ons": add_ons}]);
                entries.extend(roster::parse(&machines).into_iter().flatten());
            }
        }
        entries
    }

    /// Whether the probe can pass on `os` at all.
    fn exists_on(probe: &Probe, os: Os) -> bool {
        match probe {
            Probe::Helper { .. } => os == Os::Macos,
            Probe::Service { units }
            | Probe::ContainerRuntime { units }
            | Probe::BuildSlice { units } => units.iter().any(|unit| {
                let systemd = [".service", ".socket", ".slice"];
                systemd.iter().any(|end| unit.ends_with(end)) == (os == Os::Linux)
            }),
            _ => true,
        }
    }

    #[test]
    fn every_machine_the_roster_accepts_has_a_list_it_can_pass() {
        let entries = accepted();
        // Ten sets of roles with six sets of add-ons each, and the user computer alone, which takes none.
        assert_eq!(entries.len(), 61);
        for entry in &entries {
            let machine = format!("{:?} {:?}", entry.roles, entry.add_ons);
            let list = merged(&entry.roles, &entry.add_ons, &[]);
            let states: HashMap<&str, State> = list
                .iter()
                .map(|listed| (listed.id.as_str(), listed.item.state))
                .collect();
            assert_eq!(states.len(), list.len(), "a repeated id: {machine}");
            for listed in &list {
                for target in &listed.after {
                    let state = states.get(target.as_str());
                    assert!(state.is_some(), "{} after {target}: {machine}", listed.id);
                    assert!(
                        listed.item.state != State::Required || state != Some(&State::Forbidden),
                        "{} waits for the forbidden {target}: {machine}",
                        listed.id
                    );
                }
                if let Probe::LeftByRuns { objects } = &listed.item.check.probe {
                    use RunObject::*;
                    let keeps = [Account, Container, Database, Folder, Volume];
                    assert_eq!(
                        listed.item.holds_data,
                        Some(objects.iter().any(|object| keeps.contains(object))),
                        "{}: {machine}",
                        listed.id
                    );
                }
            }
            let systems: Vec<Os> = [Os::Linux, Os::Macos]
                .into_iter()
                .filter(|os| {
                    list.iter().all(|listed| match &listed.item.check.probe {
                        Probe::Os { any } => any.contains(os),
                        _ => true,
                    })
                })
                .collect();
            assert!(!systems.is_empty(), "no system fits: {machine}");
            for os in systems {
                for item in list.iter().map(|listed| listed.item) {
                    let applies = item.os.is_empty() || item.os.contains(&os);
                    assert!(
                        item.state != State::Required
                            || !applies
                            || exists_on(&item.check.probe, os),
                        "{} cannot pass on {os:?}: {machine}",
                        item.id
                    );
                }
            }
            for id in ["remote-access", "network-access"] {
                assert!(states.contains_key(id), "no {id}: {machine}");
            }
            if entry.has(Role::MainCore) {
                assert!(states.contains_key("local-gateway"), "{machine}");
                let reach = list.iter().find(|listed| listed.id == "core-reach");
                assert!(
                    reach.unwrap().after.contains(&"core-service".to_owned()),
                    "{machine}"
                );
            }
        }
    }
}
