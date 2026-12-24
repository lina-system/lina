//! The machine roster in the store (lina#1020): who edited it and why, undo, and the entry each node has.

use std::time::Duration;

use lina_core::nodes::roster::{self, Edit, Entry, Lifecycle, Role, Written};
use lina_core::nodes::{self, Gpu, NotInvited, Os};
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};

use crate::{db_init, facts, store};

const LEASE: Duration = Duration::from_secs(60);

async fn current(s: &Store) -> roster::Revision {
    sh! { s, |tx| roster::current(tx).await }
}

async fn entry(s: &Store, name: &str) -> Entry {
    current(s).await.entry(name).unwrap().clone()
}

async fn edit(s: &Store, base: i32, change: Edit<'_>, reason: &str) -> Written {
    let by = json!({"kind": "app", "device": "phone"});
    sh! { s, |tx| roster::edit(tx, base, change, &by, reason).await }
}

async fn replace(s: &Store, base: i32, machines: Value, reason: &str) -> roster::Revision {
    match edit(s, base, Edit::Replace(&machines), reason).await {
        Written::Written(revision) => revision,
        other => panic!("{other:?}"),
    }
}

async fn invite(s: &Store, name: &str) {
    sh! { s, |tx| nodes::machine_invite(tx, name, &AgentId::new("alpha"), name, LEASE).await }
        .unwrap();
}

async fn join(s: &Store, name: &str) -> nodes::MachineId {
    invite(s, name).await;
    let token = format!("token-{name}");
    sh! { s, |tx| nodes::machine_join(tx, name, &token).await }.unwrap()
}

fn laptop() -> Value {
    json!({"name": "laptop", "roles": ["user_computer"], "lifecycle": "joined"})
}

#[tokio::test]
async fn each_edit_keeps_who_made_it_and_why_and_an_undo_adds_a_revision() {
    let db = db_init("machines_history", &["alpha"]);
    let s = store(&db, 2).await;
    let first = replace(&s, 0, json!([laptop()]), " My own laptop ").await;
    eq! { (first.rev, first.base, first.reason.as_str()), (1, 0, "My own laptop") };
    eq! { first.by, json!({"kind": "app", "device": "phone"}) };

    let mut changed = laptop();
    changed["identity"] = json!({"address": "192.0.2.9"});
    let second = replace(&s, 1, json!([changed]), "It moved").await;
    eq! { second.changes, json!([{"path": "laptop.identity.address", "from": null, "to": "192.0.2.9"}]) };

    // An edit made on the first revision has not seen the second.
    let stale = edit(&s, 1, Edit::Replace(&json!([])), "Clear it").await;
    ok! { matches!(&stale, Written::Stale(newest) if newest.rev == 2), "{stale:?}" };
    for reason in ["", "  "] {
        let refused = edit(&s, 2, Edit::Replace(&json!([])), reason).await;
        ok! { matches!(&refused, Written::Invalid(faults) if faults[0].0 == "reason"), "{refused:?}" };
    }

    let Written::Written(undone) = edit(&s, 2, Edit::Undo(None), "Wrong address").await else {
        panic!("the undo was refused")
    };
    eq! { (undone.rev, undone.restores), (3, Some(1)) };
    eq! { undone.machines, first.machines };
    let missing = edit(&s, 3, Edit::Undo(Some(9)), "Back").await;
    ok! { matches!(missing, Written::UnknownRevision), "{missing:?}" };

    let kept = sh! { &s, |tx| roster::history(tx, 10).await };
    let reasons: Vec<_> = kept.iter().map(|r| (r.rev, r.reason.as_str())).collect();
    eq! { reasons, [(3, "Wrong address"), (2, "It moved"), (1, "My own laptop")] };
    eq! { kept[1].machines, second.machines };

    // An edit that changes nothing adds no revision.
    eq! { replace(&s, 3, json!([laptop()]), "Again").await.rev, 3 };
}

#[tokio::test]
async fn a_node_has_an_entry_from_its_invite_until_after_its_removal() {
    let db = db_init("machines_nodes", &["alpha"]);
    let s = store(&db, 2).await;
    invite(&s, "box").await;
    let waiting = current(&s).await;
    eq! { waiting.machines.len(), 1 };
    let entry_ = &waiting.machines[0];
    eq! { (entry_.name.as_str(), entry_.lifecycle, entry_.roles_assumed), ("box", Lifecycle::Preparing, true) };
    ok! { waiting.reason.contains("assumed"), "{}", waiting.reason };

    invite(&s, "box").await;
    eq! { current(&s).await.rev, 1, "a second invite reuses the entry" };
    let id = join(&s, "box").await;
    eq! { entry(&s, "box").await.lifecycle, Lifecycle::Joined };

    // The first report settles the assumed role. A later one leaves it.
    let gpu = Gpu {
        index: 0,
        memory: 24_564,
        vendor: None,
    };
    let seen = facts(Os::Linux, vec![gpu], 1, 16, 65_536);
    sh! { &s, |tx| nodes::machine_seen(tx, id, &[], &seen).await };
    let settled = entry(&s, "box").await;
    eq! { (settled.roles, settled.roles_assumed), (vec![Role::GpuServer, Role::LinuxBuildServer], false) };
    let bare = facts(Os::Linux, vec![], 1, 16, 65_536);
    sh! { &s, |tx| nodes::machine_seen(tx, id, &[], &bare).await };
    ok! { entry(&s, "box").await.has(Role::GpuServer), "a missing GPU is not an edit" };

    let by = json!({"kind": "cli"});
    sh! { &s, |tx| nodes::machine_update(tx, "box", Some("shed"), None, None, &by).await }.unwrap();
    let named = current(&s).await;
    ok! { named.entry("box").is_none() && named.entry("shed").is_some(), "{named:?}" };
    sh! { &s, |tx| nodes::machine_remove(tx, "shed", true).await }.unwrap();
    eq! { entry(&s, "shed").await.lifecycle, Lifecycle::Preparing };
    sh! { &s, |tx| nodes::machine_remove(tx, "shed", false).await }.unwrap();
    eq! { entry(&s, "shed").await.lifecycle, Lifecycle::Retired };
    invite(&s, "shed").await;
    let back = entry(&s, "shed").await;
    eq! { (back.lifecycle, back.has(Role::GpuServer)), (Lifecycle::Preparing, true) };
}

#[tokio::test]
async fn no_edit_or_undo_leaves_a_joined_node_without_its_entry() {
    let db = db_init("machines_orphans", &["alpha"]);
    let s = store(&db, 2).await;
    replace(&s, 0, json!([laptop()]), "My laptop").await;
    join(&s, "box").await;
    let rev = current(&s).await.rev;
    let refused = edit(&s, rev, Edit::Replace(&json!([laptop()])), "Drop box").await;
    ok! { matches!(&refused, Written::Invalid(faults) if faults[0].0 == "machines"), "{refused:?}" };
    let retired = json!([{"name": "box", "roles": ["linux_build_server"], "lifecycle": "retired"}]);
    let refused = edit(&s, rev, Edit::Replace(&retired), "Retire box").await;
    ok! { matches!(&refused, Written::Invalid(faults) if faults[0].0 == "machines[0].lifecycle"), "{refused:?}" };

    // The first revision had only the laptop. The node that joined since keeps its entry.
    let Written::Written(undone) = edit(&s, rev, Edit::Undo(Some(1)), "Start over").await else {
        panic!("the undo was refused")
    };
    eq! { undone.entry("box").unwrap().lifecycle, Lifecycle::Joined };

    // Undoing past a removal does not make the removed machine the person's own again.
    sh! { &s, |tx| nodes::machine_remove(tx, "box", false).await }.unwrap();
    let removed = current(&s).await.rev;
    let undone = edit(&s, removed, Edit::Undo(None), "Undo").await;
    ok! { matches!(&undone, Written::Written(newest) if newest.entry("box").unwrap().lifecycle == Lifecycle::Retired), "{undone:?}" };
}

#[tokio::test]
async fn an_undo_gives_a_renamed_node_its_old_name_back() {
    let db = db_init("machines_renamed", &["alpha"]);
    let s = store(&db, 2).await;
    let id = join(&s, "box").await;
    let core = json!([{"name": "box", "roles": ["main_core"], "lifecycle": "joined"}]);
    let named = replace(&s, current(&s).await.rev, core, "The server").await;
    let by = json!({"kind": "cli"});
    let rename = async |from: &str, to: &str| {
        sh! { &s, |tx| nodes::machine_update(tx, from, Some(to), None, None, &by).await }.unwrap();
        current(&s).await
    };
    let node = async |name: &str| sh! { &s, |tx| nodes::joined(tx, name).await };
    let undo = async |rev: Option<i32>| {
        let base = current(&s).await.rev;
        match edit(&s, base, Edit::Undo(rev), "Undo").await {
            Written::Written(newest) => newest,
            other => panic!("{other:?}"),
        }
    };
    let events = async || -> i64 {
        q1! { &s, "SELECT count(*) FROM public.events WHERE kind = 'machine' AND id = $1", id.0.to_string() }
    };

    let renamed = rename("box", "shed").await;
    let before = events().await;
    let undone = undo(None).await;
    eq! { undone.machines, named.machines };
    eq! { undone.changes, json!([{"path": "shed.name", "from": "shed", "to": "box"}]) };
    eq! { (node("box").await, node("shed").await), (Some(id), None) };
    eq! { events().await, before + 1 };

    // The undo is an edit too, so it can be undone.
    eq! { undo(None).await.machines, renamed.machines };
    eq! { (node("box").await, node("shed").await), (None, Some(id)) };

    // Back over two renames and the undo between them, while another edit goes with them.
    let last = rename("shed", "attic").await;
    let mut both = json!(last.machines);
    both.as_array_mut().unwrap().push(laptop());
    replace(&s, last.rev, both, "My laptop").await;
    eq! { undo(Some(named.rev)).await.machines, named.machines };
    eq! { (node("box").await, node("attic").await), (Some(id), None) };

    // Another machine took the old name: nothing is written.
    let away = rename("box", "shed").await;
    invite(&s, "box").await;
    let other = sh! { &s, |tx| nodes::machine_join(tx, "box", "token-other").await }.unwrap();
    let base = current(&s).await.rev;
    let refused = edit(&s, base, Edit::Undo(Some(named.rev)), "Undo").await;
    ok! { matches!(&refused, Written::Invalid(faults) if faults[0].1.contains("the node shed cannot be called box again")), "{refused:?}" };
    eq! { (current(&s).await.rev, node("box").await, node("shed").await), (base, Some(other), Some(id)) };

    // Two nodes whose names moved on: the one that holds the other's old name goes first.
    rename("shed", "barn").await;
    rename("box", "shed").await;
    let back = undo(Some(base)).await;
    ok! { back.entry("box").is_some() && back.entry("shed").is_some() && back.machines.len() == 2, "{back:?}" };
    eq! { (node("box").await, node("shed").await), (Some(other), Some(id)) };

    // A node removed under its new name does not come back in use under the old one.
    sh! { &s, |tx| nodes::machine_remove(tx, "box", false).await }.unwrap();
    rename("shed", "barn").await;
    sh! { &s, |tx| nodes::machine_remove(tx, "barn", false).await }.unwrap();
    let gone = undo(Some(away.rev)).await;
    eq! { gone.entry("shed").unwrap().lifecycle, Lifecycle::Retired };
    eq! { sh! { &s, |tx| nodes::own_hosts(tx).await }, Vec::<String>::new() };
}

#[tokio::test]
async fn an_open_invite_keeps_the_roles_the_person_gave_it() {
    let db = db_init("machines_invited", &["alpha"]);
    let s = store(&db, 2).await;
    let (keeper, by) = (AgentId::new("alpha"), json!({"kind": "cli"}));
    let roles = [Role::UserComputer];
    sh! { &s, |tx| nodes::machine_invite_as(tx, "laptop", &keeper, "code", LEASE, Some(&roles), &by).await }
        .unwrap();
    let refused = edit(&s, 1, Edit::Replace(&json!([])), "Drop it").await;
    ok! { matches!(&refused, Written::Invalid(faults) if faults[0].0 == "machines"), "{refused:?}" };
    let undone = edit(&s, 1, Edit::Undo(None), "Undo").await;
    ok! { matches!(&undone, Written::Written(_)), "{undone:?}" };
    sh! { &s, |tx| nodes::machine_join(tx, "code", "token").await }.unwrap();
    let joined = entry(&s, "laptop").await;
    eq! { (joined.roles, joined.lifecycle), (roles.to_vec(), Lifecycle::Joined) };

    // The invite reuses the entry of a build machine that is gone. An undo before or after the join keeps the new role.
    join(&s, "desk").await;
    sh! { &s, |tx| nodes::machine_remove(tx, "desk", false).await }.unwrap();
    let gone = current(&s).await;
    eq! { gone.entry("desk").unwrap().lifecycle, Lifecycle::Retired };
    sh! { &s, |tx| nodes::machine_invite_as(tx, "desk", &keeper, "code-desk", LEASE, Some(&roles), &by).await }
        .unwrap();
    for lifecycle in [Lifecycle::Preparing, Lifecycle::Joined] {
        let base = current(&s).await.rev;
        let undone = edit(&s, base, Edit::Undo(Some(gone.rev)), "Undo").await;
        ok! { matches!(&undone, Written::Written(_)), "{undone:?}" };
        let desk = entry(&s, "desk").await;
        eq! { (desk.roles, desk.lifecycle), (roles.to_vec(), lifecycle) };
        if lifecycle == Lifecycle::Preparing {
            sh! { &s, |tx| nodes::machine_join(tx, "code-desk", "token-desk").await }.unwrap();
        }
    }
}

#[tokio::test]
async fn a_new_token_ends_no_drain_and_a_user_computer_stays_in_use_without_its_node() {
    let db = db_init("machines_left", &["alpha"]);
    let s = store(&db, 2).await;
    for name in ["box", "laptop"] {
        join(&s, name).await;
    }
    let machines = json!([
        {"name": "box", "roles": ["linux_build_server"], "lifecycle": "draining"},
        {"name": "laptop", "roles": ["main_core", "user_computer"], "lifecycle": "joined"},
    ]);
    let chosen = replace(&s, current(&s).await.rev, machines, "Empty box").await;
    for name in ["box", "laptop"] {
        sh! { &s, |tx| nodes::machine_remove(tx, name, true).await }.unwrap();
        eq! { current(&s).await.machines, chosen.machines, "{name} was renewed" };
        join(&s, name).await;
        eq! { current(&s).await.machines, chosen.machines, "{name} joined again" };
    }
    sh! { &s, |tx| nodes::machine_remove(tx, "laptop", false).await }.unwrap();
    eq! { entry(&s, "laptop").await.lifecycle, Lifecycle::Joined };
    let own = sh! { &s, |tx| nodes::own_hosts(tx).await };
    ok! { own.contains(&"laptop".to_owned()), "{own:?}" };
    let rev = current(&s).await.rev;
    let undone = edit(&s, rev, Edit::Undo(Some(chosen.rev)), "Undo").await;
    ok! { matches!(&undone, Written::Written(newest) if newest.machines == chosen.machines), "{undone:?}" };
}

#[tokio::test]
async fn the_persons_own_machines_are_those_in_use_daily_devices_included() {
    let db = db_init("machines_own", &["alpha"]);
    let s = store(&db, 2).await;
    let mut device = laptop();
    device["identity"] = json!({"network_name": "laptop.example", "address": "192.0.2.9"});
    let mut old = laptop();
    old["name"] = json!("old");
    old["lifecycle"] = json!("retired");
    let mut coming = laptop();
    coming["name"] = json!("coming");
    coming["lifecycle"] = json!("preparing");
    replace(&s, 0, json!([device, old, coming]), "My devices").await;
    invite(&s, "waiting").await;
    let node = join(&s, "box").await;
    let mut seen = facts(Os::Linux, vec![], 1, 16, 65_536);
    seen.hostname = "box-host".into();
    sh! { &s, |tx| nodes::machine_seen(tx, node, &[], &seen).await };
    let own = sh! { &s, |tx| nodes::own_hosts(tx).await };
    eq! { own, ["laptop", "laptop.example", "192.0.2.9", "box", "box-host"] };
}

#[tokio::test]
async fn an_invite_whose_name_or_roles_the_roster_refuses_writes_nothing() {
    let db = db_init("machines_roles", &["alpha"]);
    let s = store(&db, 2).await;
    let core = json!([{"name": "attic", "roles": ["main_core"], "lifecycle": "joined"}]);
    replace(&s, 0, core, "The server").await;
    let by = json!({"kind": "cli"});
    let invited = async |roles: &[Role]| {
        sh! { &s, |tx| nodes::machine_invite_as(tx, "box", &AgentId::new("alpha"), "box", LEASE, Some(roles), &by).await }
    };
    let refused = invited(&[Role::MainCore]).await;
    ok! { matches!(&refused, Err(NotInvited::Roles(faults)) if faults[0].0 == "machines[1].roles[0]"), "{refused:?}" };
    eq! { current(&s).await.rev, 1 };
    let long = "x".repeat(65);
    for name in [" ", long.as_str()] {
        let refused = sh! { &s, |tx| nodes::machine_invite_as(tx, name, &AgentId::new("alpha"), "box", LEASE, None, &by).await };
        ok! { matches!(&refused, Err(NotInvited::Name)), "{refused:?}" };
    }
    eq! { current(&s).await.rev, 1 };
    eq! { sh! { &s, |tx| nodes::machines(tx).await }.len(), 0 };

    ok! { invited(&[Role::MacBuildMachine]).await.is_ok() };
    let chosen = entry(&s, "box").await;
    eq! { (chosen.roles, chosen.roles_assumed), (vec![Role::MacBuildMachine], false) };
}
