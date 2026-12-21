use super::{Exited, Exits};
use crate::{mac_slot, owner, slot};
use serde::{Deserialize, Serialize};
use std::{path::Path, process::Command};
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize)]
pub(super) enum Slot {
    Host,
    Container {
        node: String,
        runtime: Option<String>,
    },
    Account {
        node: String,
    },
}

#[derive(Deserialize, Serialize)]
pub(super) struct Launch {
    pub assignment: Exited,
    pub boot: Option<Uuid>,
    pub slot: Slot,
}

pub(super) fn boot_id() -> Option<Uuid> {
    #[cfg(target_os = "macos")]
    let bytes = {
        let output = Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.bootsessionuuid"])
            .output()
            .ok()?;
        output.status.success().then_some(output.stdout)?
    };
    #[cfg(not(target_os = "macos"))]
    let bytes = std::fs::read("/proc/sys/kernel/random/boot_id").ok()?;
    Uuid::parse_str(std::str::from_utf8(&bytes).ok()?.trim())
        .ok()
        .filter(|id| !id.is_nil())
}

impl Launch {
    pub(super) fn in_batch(&self, batch: &[Exited]) -> bool {
        batch.iter().any(|exit| {
            exit.run == self.assignment.run && exit.claim_hash == self.assignment.claim_hash
        })
    }
}

impl Exits {
    pub(super) fn sweep_and_reconcile(
        &mut self,
        root: &Path,
        container: Option<&slot::ContainerConfig>,
        account: Option<&mac_slot::MacAccountConfig>,
    ) {
        let node = owner::node_id_for_folder(root);
        let runtime = container.and_then(|cfg| cfg.resolve_runtime().ok());
        let mut removed = Vec::new();
        let active = std::collections::HashSet::new();
        let now = slot::unix_now();
        if container.is_some() {
            let report = slot::sweep_once(root, runtime.as_ref(), &active, now);
            for error in report.errors {
                eprintln!("lina-node: sweep: {error}");
            }
            self.slot = Slot::Container {
                node: node.clone(),
                runtime: runtime.as_ref().map(runtime_id),
            };
        } else if let Some(cfg) = account {
            let report = mac_slot::sweep_once(root, cfg, &active, now);
            for error in report.errors {
                eprintln!("lina-node: mac sweep: {error}");
            }
            removed = report.removed_accounts;
            self.slot = Slot::Account { node: node.clone() };
        } else {
            let host_rt = if slot::ledger_has_oci_objects(root) {
                slot::default_runtime()
            } else {
                None
            };
            let report = slot::sweep_once_with_assignments(
                root,
                host_rt.as_ref(),
                false,
                &|_, _| false,
                &crate::reclaim::OsProcessTable,
                now,
            );
            for error in report.errors {
                eprintln!("lina-node: host sweep: {error}");
            }
        }

        for launch in &self.launches {
            if launch.in_batch(&self.pending) {
                continue;
            }
            let run = launch.assignment.run;
            // A missing leader says nothing about children in its process group.
            let rebooted = launch
                .boot
                .zip(self.boot)
                .is_some_and(|(old, new)| old != new);
            let confirmed = rebooted
                || match &launch.slot {
                    Slot::Host => false,
                    Slot::Account { node: old } => {
                        *old == node && removed.contains(&mac_slot::account_name(&node, run))
                    }
                    Slot::Container {
                        node: old,
                        runtime: saved,
                    } => {
                        *old == node
                            && runtime.as_ref().is_some_and(|rt| {
                                saved.as_ref() == Some(&runtime_id(rt))
                                    && container_gone(rt, &node, run)
                            })
                    }
                };
            if confirmed {
                self.pending.push(Exited {
                    run,
                    claim_hash: launch.assignment.claim_hash.clone(),
                });
                self.unsaved = true;
            }
        }
    }
}

fn runtime_id(runtime: &owner::Runtime) -> String {
    lina_core::goals::contract::resume::hash(runtime.binary.as_os_str().as_encoded_bytes())
}

fn container_gone(runtime: &owner::Runtime, node: &str, run: Uuid) -> bool {
    // Sweep discovery intentionally treats query errors as empty. Exit proof cannot.
    Command::new(&runtime.binary)
        .args([
            "ps",
            "-aq",
            "--filter",
            &format!("label={}={node}", owner::NODE_LABEL),
            "--filter",
            &format!("label={}={run}", owner::RUN_LABEL),
        ])
        .output()
        .is_ok_and(|out| out.status.success() && out.stdout.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        protocol::Held,
        test_support::{TempDir, script},
    };

    #[test]
    fn only_a_successful_empty_query_on_the_original_runtime_confirms_exit() {
        let dir = TempDir::new("launch");
        let root = dir.path();
        let held = Held {
            run: Uuid::new_v4(),
            claim: Uuid::new_v4(),
        };
        let config = |name: &str| slot::ContainerConfig {
            image: "worker".into(),
            runtime: Some(root.join(name)),
            memory_mib: 512,
            cpus: 1.0,
        };
        let open = |name| Exits::open(root, Some(&config(name)), None).unwrap();
        script(root, "runtime", "#!/bin/sh\nexit 1\n");
        open("runtime").launch(held).unwrap();
        assert!(open("runtime").pending().is_empty());
        script(root, "other", "#!/bin/sh\nexit 0\n");
        assert!(open("other").pending().is_empty());
        script(root, "runtime", "#!/bin/sh\necho still-running\n");
        assert!(open("runtime").pending().is_empty());
        let node = owner::node_id_for_folder(root);
        script(
            root,
            "runtime",
            &format!(
                "#!/bin/sh\n[ \"$*\" = 'ps -aq --filter label=lina.node={node} --filter label=lina.run={}' ]\n",
                held.run
            ),
        );
        assert_eq!(open("runtime").pending()[0].run, held.run);
        let mut replay = open("runtime");
        assert_eq!(replay.pending().len(), 1);
        replay.acknowledged().unwrap();
        assert!(open("runtime").pending().is_empty());
    }
}
