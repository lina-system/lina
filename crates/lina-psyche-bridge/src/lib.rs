// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! LINA's connection to the Psyche core slot.
//!
//! LINA supplies its product definition and seven schemas. Psyche owns storage, migration
//! execution and its own core tables, which no type here can name.

mod migrations;
mod schema;
mod slot;

pub use migrations::product_schemas;
pub use schema::{
    LinaDomain, ProductSchemaRegistration, ProductSchemaRegistry, ProductSchemas, SchemaHooks,
};
pub use slot::{ConnectError, CoreSlot, ProductDefinitionLoader, ProductFolder, SlotState};
