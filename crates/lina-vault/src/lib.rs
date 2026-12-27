// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Credentials, delegated sign-in and audit records.
//!
//! The vault keeps handles, approvals and records. A value stays with its source, such as a
//! password manager, and goes from there into a sign-in form without passing through a caller.
//! Storage, the source and the form belong to whoever implements [`sdk::Source`] and
//! [`sdk::SignInForm`].

mod audit;
mod grant;
mod id;
mod secret;
mod site;
mod vault;

/// Public operations available to the app API.
pub mod sdk {
    pub use crate::audit::{AuditEntry, AuditEvent};
    pub use crate::grant::{GrantState, SignInGrant, SignInScope};
    pub use crate::id::*;
    pub use crate::secret::{Secret, SignInValues};
    pub use crate::site::{InvalidSite, Site};
    pub use crate::vault::{
        Asker, CredentialHandle, CredentialState, FillFailed, SignInAttempt, SignInForm, Source,
        SourceUnavailable, Vault, VaultError,
    };
}
