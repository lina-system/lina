// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What happened to each credential. A record names the credential and never holds its value.

use std::collections::BTreeMap;
use std::time::SystemTime;

use crate::id::{CredentialId, GrantId, PersonId};
use crate::vault::{Asker, VaultError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuditEvent {
    Added,
    Granted(GrantId),
    GrantWithdrawn(GrantId),
    /// The task ended, and its grant with it.
    GrantEnded(GrantId),
    /// Written before the source is asked, so no value is read without a record.
    Read(GrantId),
    /// The form took the values. Whether the site accepted them is not known here.
    Filled(GrantId),
    /// The attempt stopped after `Read`. The values may have been read.
    Stopped(GrantId, VaultError),
    /// A sign-in refused before anything was read.
    Refused(GrantId, VaultError),
    Retired,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditEntry {
    /// Counts from 1 within one person's record, so a missing entry shows.
    pub number: usize,
    pub at: SystemTime,
    pub credential: CredentialId,
    pub by: Asker,
    pub event: AuditEvent,
}

/// One record per person. Entries are added at the end, and nothing here changes or removes one.
#[derive(Clone, Debug, Default)]
pub(crate) struct AuditLog {
    entries: BTreeMap<PersonId, Vec<AuditEntry>>,
}

impl AuditLog {
    pub(crate) fn add(
        &mut self,
        at: SystemTime,
        holder: &PersonId,
        credential: &CredentialId,
        by: &Asker,
        event: AuditEvent,
    ) {
        let entries = self.entries.entry(holder.clone()).or_default();
        entries.push(AuditEntry {
            number: entries.len() + 1,
            at,
            credential: credential.clone(),
            by: by.clone(),
            event,
        });
    }

    pub(crate) fn of(&self, holder: &PersonId) -> &[AuditEntry] {
        self.entries.get(holder).map_or(&[], Vec::as_slice)
    }
}
