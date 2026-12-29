// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! LINA's connection to Psyche, and the only crate that may link its engines.
//!
//! LINA supplies its product definition and seven schemas. Psyche reads the definition, and owns
//! storage, migration execution, backup, restore and withdrawal.

mod migrations;
mod product;
mod schema;

pub use migrations::product_schemas;
pub use product::{PRODUCT_ID, PSYCHE_VERSION, read_product};
pub use psys_contract::{Contract, Fault, Feature, Unreadable};
pub use schema::LinaDomain;
