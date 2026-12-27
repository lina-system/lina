// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use std::{
    error::Error,
    fmt,
    path::{Path, PathBuf},
};

use crate::{LinaDomain, ProductSchemaRegistry, ProductSchemas, SchemaHooks};

/// The `agents/product/` folder of one LINA installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductFolder(PathBuf);

impl ProductFolder {
    pub fn under(root: &Path) -> Self {
        Self(root.join("agents").join("product"))
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

/// Reads the product definition as a whole. An unknown file or field is an error, as in Psyche.
pub trait ProductDefinitionLoader {
    type Definition;
    type Error;

    fn load(&mut self, folder: &ProductFolder) -> Result<Self::Definition, Self::Error>;
}

/// Why LINA did not connect.
#[derive(Debug, PartialEq, Eq)]
pub enum ConnectError<L, R> {
    ProductDefinition(L),
    /// The host rejected the set because it could not register this schema.
    Schema {
        domain: LinaDomain,
        error: R,
    },
}

impl<L: fmt::Display, R: fmt::Display> fmt::Display for ConnectError<L, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProductDefinition(error) => {
                write!(f, "cannot load the product definition: {error}")
            }
            Self::Schema { domain, error } => {
                write!(f, "cannot register {}: {error}", domain.schema_name())
            }
        }
    }
}

impl<L: Error, R: Error> Error for ConnectError<L, R> {}

/// Serve requests only in `Connected`. There is no state for a partial connection.
#[derive(Debug, PartialEq, Eq)]
pub enum SlotState<D, L, R> {
    Disconnected,
    Connected(D),
    Failed(ConnectError<L, R>),
}

/// The Psyche core slot as LINA sees it.
#[derive(Debug)]
pub struct CoreSlot<D, L, R> {
    state: SlotState<D, L, R>,
}

impl<D, L, R> Default for CoreSlot<D, L, R> {
    fn default() -> Self {
        Self {
            state: SlotState::Disconnected,
        }
    }
}

impl<D, L, R> CoreSlot<D, L, R> {
    pub fn state(&self) -> &SlotState<D, L, R> {
        &self.state
    }

    /// Load the product definition, then register every schema.
    ///
    /// One slot represents one connection attempt. Repeated calls observe its
    /// settled state without reloading or registering the product twice.
    #[must_use = "the connection may have failed"]
    pub fn connect<H: SchemaHooks>(
        &mut self,
        folder: &ProductFolder,
        loader: &mut impl ProductDefinitionLoader<Definition = D, Error = L>,
        registry: &mut impl ProductSchemaRegistry<
            Extension = ProductSchemas<H>,
            Error = (LinaDomain, R),
        >,
        schemas: ProductSchemas<H>,
    ) -> &SlotState<D, L, R> {
        if matches!(self.state, SlotState::Disconnected) {
            self.state = match attempt(folder, loader, registry, schemas) {
                Ok(definition) => SlotState::Connected(definition),
                Err(error) => SlotState::Failed(error),
            };
        }
        &self.state
    }
}

fn attempt<D, L, R, H: SchemaHooks>(
    folder: &ProductFolder,
    loader: &mut impl ProductDefinitionLoader<Definition = D, Error = L>,
    registry: &mut impl ProductSchemaRegistry<Extension = ProductSchemas<H>, Error = (LinaDomain, R)>,
    schemas: ProductSchemas<H>,
) -> Result<D, ConnectError<L, R>> {
    let definition = loader
        .load(folder)
        .map_err(ConnectError::ProductDefinition)?;
    registry
        .register(schemas)
        .map_err(|(domain, error)| ConnectError::Schema { domain, error })?;
    Ok(definition)
}
