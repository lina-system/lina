// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

/// Psyche owns storage and migrations. The host must accept the whole extension
/// or leave its registry unchanged on error.
pub trait ProductSchemaRegistry {
    type Extension;
    type Error;

    fn register(&mut self, extension: Self::Extension) -> Result<(), Self::Error>;
}

/// The LINA domains that own a schema. A Psyche core schema has no value here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinaDomain {
    Identity,
    Talk,
    Goals,
    Channels,
    Capture,
    Permissions,
    Vault,
}

impl LinaDomain {
    /// Every domain, in registration order.
    pub const ALL: [Self; 7] = [
        Self::Identity,
        Self::Talk,
        Self::Goals,
        Self::Channels,
        Self::Capture,
        Self::Permissions,
        Self::Vault,
    ];

    pub const fn schema_name(self) -> &'static str {
        match self {
            Self::Identity => "lina_identity",
            Self::Talk => "lina_talk",
            Self::Goals => "lina_goals",
            Self::Channels => "lina_channels",
            Self::Capture => "lina_capture",
            Self::Permissions => "lina_permissions",
            Self::Vault => "lina_vault",
        }
    }
}

/// What the host calls on one schema. No hook has a default, so a domain cannot leave one out:
///
/// ```compile_fail,E0046
/// struct NoWithdrawal;
///
/// impl lina_psyche_bridge::SchemaHooks for NoWithdrawal {
///     type Backup = ();
///     type Withdrawal = ();
///     type Error = ();
///
///     fn back_up(&self) -> Result<(), ()> {
///         Ok(())
///     }
///     fn restore(&mut self, _: ()) -> Result<(), ()> {
///         Ok(())
///     }
/// }
/// ```
pub trait SchemaHooks {
    type Backup;
    /// Identifies the withdrawn source.
    type Withdrawal: ?Sized;
    type Error;

    fn back_up(&self) -> Result<Self::Backup, Self::Error>;

    /// Restore into an empty schema. Refuse one that holds data.
    fn restore(&mut self, backup: Self::Backup) -> Result<(), Self::Error>;

    /// Remove what came from the withdrawn source. The host may repeat a withdrawal.
    fn withdraw(&mut self, withdrawal: &Self::Withdrawal) -> Result<(), Self::Error>;
}

/// One LINA schema with its hooks. Only [`ProductSchemas`] creates it.
#[derive(Debug)]
pub struct ProductSchemaRegistration<H> {
    domain: LinaDomain,
    hooks: H,
}

impl<H: SchemaHooks> ProductSchemaRegistration<H> {
    pub fn domain(&self) -> LinaDomain {
        self.domain
    }

    pub fn schema_name(&self) -> &'static str {
        self.domain.schema_name()
    }

    pub fn hooks(&self) -> &H {
        &self.hooks
    }

    pub fn hooks_mut(&mut self) -> &mut H {
        &mut self.hooks
    }
}

/// The complete set: one registration for each [`LinaDomain`], none missing or repeated.
#[derive(Debug)]
pub struct ProductSchemas<H>([ProductSchemaRegistration<H>; 7]);

impl<H: SchemaHooks> ProductSchemas<H> {
    pub fn new(mut hooks: impl FnMut(LinaDomain) -> H) -> Self {
        Self(LinaDomain::ALL.map(|domain| ProductSchemaRegistration {
            domain,
            hooks: hooks(domain),
        }))
    }

    pub fn into_registrations(self) -> [ProductSchemaRegistration<H>; 7] {
        self.0
    }
}
