// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The server that LINA runs itself.

use std::path::PathBuf;

use lina_api::backend::*;
use lina_channels::sdk::{ChannelStore, SourceId};
use lina_psyche_bridge::{Database, JournalStore, MessageStore, Place, SendLedger};

use crate::journal::{asked, key};
use crate::support::product;

#[test]
fn lina_starts_its_own_server_and_finds_its_data_again() {
    let programs = std::env::var("LINA_TEST_PROGRAMS")
        .expect("set LINA_TEST_PROGRAMS, as tests/postgres/main.rs says");
    // The path of a socket is short, so not every temporary folder will do.
    let folder = tempfile::tempdir_in("/tmp").unwrap();
    let place = Place::Local {
        programs: PathBuf::from(programs),
        root: folder.path().join("pg"),
    };
    let data = folder.path().join("data");
    let ledger = SendLedger::new(folder.path().join("ledger"), data);
    let request = Uuid::random().unwrap();
    for start in 0..2 {
        let database = Database::open(&place, &product()).unwrap();
        // Both stores are open in one process.
        let mut store = JournalStore::new(database.clone(), ledger.clone());
        let messages = MessageStore::open(database).unwrap();
        let source = SourceId::new("discord/1").unwrap();
        assert_eq!(messages.cursor(&source), Ok(None));
        assert_eq!(store.open().unwrap().len(), start);
        let place = start as u64;
        store
            .append(key(request, place), request, &asked("one"))
            .unwrap();
    }
    assert!(!folder.path().join("pg/data/postmaster.pid").exists());
}
