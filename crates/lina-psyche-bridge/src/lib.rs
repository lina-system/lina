// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! LINA's connection to Psyche, and the only crate that may link its engines.
//!
//! LINA supplies its product definition and seven schemas. Psyche reads the definition, and owns
//! storage, migration execution, backup, restore and withdrawal, and the delivery ledger of the
//! alerts to the owner's Telegram chat. [`SendLedger`] is the part of that ledger which no backup brings back, and
//! has the approved mails too.
//!
//! [`Database`] opens the storage. [`JournalStore`] and [`MessageStore`] keep the core's journal
//! and the messenger messages in it. [`PsycheRuntime`] is the agent. [`Workers`] gives work to the
//! owner's machines, and [`worker`] is what runs on one of them. None of them may be used
//! inside an async runtime, because they wait on their own. [`BackendStore`]
//! keeps the records of Psyche's shared backend. It is opened and dropped outside a runtime and used
//! inside one. [`JoinedStore`] does the same work in a transaction that is already open.

#[cfg(unix)]
mod alerts;
#[cfg(unix)]
mod backend_store;
#[cfg(unix)]
mod codec;
#[cfg(unix)]
mod database;
#[cfg(unix)]
mod journal;
#[cfg(unix)]
mod ledger;
#[cfg(unix)]
mod messages;
mod migrations;
mod product;
#[cfg(unix)]
mod runtime;
mod schema;
#[cfg(unix)]
mod sends;
#[cfg(unix)]
pub mod worker;
#[cfg(unix)]
mod workers;
#[cfg(unix)]
mod writer;

#[cfg(unix)]
pub use backend_store::{BackendStore, JoinedStore};
#[cfg(unix)]
pub use database::{Database, Place};
#[cfg(unix)]
pub use journal::JournalStore;
#[cfg(unix)]
pub use ledger::SendLedger;
#[cfg(unix)]
pub use messages::MessageStore;
pub use migrations::product_schemas;
pub use product::{PRODUCT_ID, PSYCHE_VERSION, read_product};
pub use psyche_system::contract::{Contract, Fault, Feature, Unreadable};
#[cfg(unix)]
pub use runtime::{BrowserSettings, Messages, ModelSettings, PsycheRuntime, RuntimeSettings};
pub use schema::LinaDomain;
#[cfg(unix)]
pub use workers::Workers;
