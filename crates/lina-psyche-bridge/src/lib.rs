// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! LINA's connection to the Psyche core slot.

/// Register a product schema with the host. Psyche owns storage and migration execution.
pub trait ProductSchemaRegistry {
    type Extension;
    type Error;

    fn register(&mut self, extension: Self::Extension) -> Result<(), Self::Error>;
}
