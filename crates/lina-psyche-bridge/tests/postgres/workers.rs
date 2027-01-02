// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A core that gives work to a real worker, with the journal and the hub's ledger in PostgreSQL.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use lina_api::Server;
use lina_api::backend::*;
use lina_api::client::Client;
use lina_psyche_bridge::{Database, JournalStore, SendLedger, Workers, worker};

use crate::common::{Host, Script, TOKEN, config, eventually};
use crate::machines::Machines;
use crate::support::TestDb;
use crate::withdrawal::rows_with;

/// Writes down each start. What is to hang does so until it is ended.
const TOOL: &str = "#!/bin/sh
read -r brief
echo \"$brief\" >> \"${0%/*}/starts\"
case \"$brief\" in hang*) exec sleep 60 ;; esac
echo \"result of $brief\"
";

struct Place {
    folder: tempfile::TempDir,
    script: Script,
}

impl Place {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let tool = folder.path().join("tool");
        fs::write(&tool, TOOL).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            folder,
            script: Script::default(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    /// A core at `listen` for workers, and the address and an invitation for the next one.
    fn host(
        &self,
        database: &Arc<Database>,
        listen: &str,
        silence: Duration,
    ) -> (Host, String, String) {
        let mut workers = Workers::on_database(database.clone(), silence).unwrap();
        let address = workers.listen(listen, &self.path("cert")).unwrap();
        let invitation = workers.invite("demo").unwrap();
        let ledger = SendLedger::new(self.path("ledger"), self.path("data"));
        let server = Server::start(
            "127.0.0.1:0",
            TOKEN.into(),
            config(),
            Box::new(JournalStore::new(database.clone(), ledger)),
            Box::new(MemoryChannels::default()),
            Box::new(self.script.clone()),
            Box::new(workers),
        )
        .unwrap();
        let client = Client::new(&format!("http://{}", server.addr()), TOKEN).unwrap();
        let host = Host {
            server,
            client,
            machines: Machines::default(),
        };
        eventually(|| host.get("/health/ready").status == 200);
        (host, address.to_string(), invitation)
    }

    fn starts(&self) -> String {
        fs::read_to_string(self.path("starts")).unwrap_or_default()
    }

    fn worker(&self) -> Worker {
        Worker::start(&self.path("worker"), &self.path("tool"))
    }
}

struct Worker {
    quit: Option<Sender<()>>,
    work: Option<JoinHandle<Result<(), lina_api::backend::Fault>>>,
}

impl Worker {
    fn start(folder: &Path, tool: &Path) -> Self {
        let (quit, asked) = channel::<()>();
        let (folder, tool) = (folder.to_owned(), tool.to_owned());
        let work = thread::spawn(move || {
            worker::work(&folder, &tool, move || {
                let _ = asked.recv();
            })
        });
        Self {
            quit: Some(quit),
            work: Some(work),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.quit.take());
        self.work.take().unwrap().join().unwrap().unwrap();
    }
}

#[test]
fn a_worker_does_the_work_of_a_goal_once_and_stays_known_after_a_restart() {
    let (test, place) = (TestDb::new(), Place::new());
    let (owner, database) = (test.owner(), test.open());
    let long = Duration::from_secs(60);
    let (host, address, invitation) = place.host(&database, "127.0.0.1:0", long);
    let url = format!("https://{address}");
    worker::join(&place.path("worker"), &url, &invitation, "a").unwrap();
    let _worker = place.worker();
    host.say("work sort the photos");
    eventually(|| host.goal().0 == "done");
    assert!(host.answers()[1].ends_with("result of sort the photos"));
    drop(host);

    let (host, ..) = place.host(&database, &address, long);
    assert_eq!(host.answers().len(), 2);
    host.say("work sort the songs");
    eventually(|| host.goal().0 == "done");
    assert_eq!(host.answers().len(), 4);
    assert_eq!(place.starts(), "sort the photos\nsort the songs\n");
    // Done work leaves the hub. What the owner sees comes from the journal.
    let left = || rows_with(&owner, "sort the");
    eventually(|| !left().iter().any(|row| row.starts_with("psyche_fleet.")));
    assert!(!left().is_empty());
}

#[test]
fn a_withdrawal_ends_the_work_and_takes_its_text_out_of_the_ledger_of_the_hub() {
    let (test, place) = (TestDb::new(), Place::new());
    let (owner, database) = (test.owner(), test.open());
    let silence = Duration::from_secs(60);
    let (host, address, invitation) = place.host(&database, "127.0.0.1:0", silence);
    let url = format!("https://{address}");
    worker::join(&place.path("worker"), &url, &invitation, "a").unwrap();
    let _worker = place.worker();
    let (done, _) = host.say("work add up the salary");
    eventually(|| host.goal().0 == "done");
    let (running, _) = host.say("work hang over the salary");
    eventually(|| host.goal().0 == "running" && place.starts().lines().count() == 2);
    let (queued, _) = host.say("work print the salary");
    eventually(|| rows_with(&owner, "print the salary").len() > 1);
    for request in [queued, done, running] {
        host.server.withdraw(request).unwrap();
    }
    eventually(|| rows_with(&owner, "salary").is_empty());
    assert!(
        !host
            .history()
            .iter()
            .any(|(.., text)| text.contains("salary"))
    );

    // The machine is free again.
    host.say("work water the garden");
    eventually(|| host.goal().0 == "done");
    assert!(!place.starts().contains("print"));
}

#[test]
fn the_text_of_withdrawn_work_also_goes_when_its_machine_never_comes_back() {
    let (test, place) = (TestDb::new(), Place::new());
    let (owner, database) = (test.owner(), test.open());
    let silence = Duration::from_millis(3000);
    let (host, address, invitation) = place.host(&database, "127.0.0.1:0", silence);
    let url = format!("https://{address}");
    worker::join(&place.path("worker"), &url, &invitation, "a").unwrap();
    // It reports the work as held and is then cut off from the core for good.
    let worker = place.worker();
    let (request, _) = host.say("work hang over the salary");
    eventually(|| host.goal().0 == "running");
    drop(host);
    drop(worker);
    let (host, ..) = place.host(&database, "127.0.0.1:0", silence);
    host.server.withdraw(request).unwrap();
    eventually(|| rows_with(&owner, "salary").is_empty());
}
