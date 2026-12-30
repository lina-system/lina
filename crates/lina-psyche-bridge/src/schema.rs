// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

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
