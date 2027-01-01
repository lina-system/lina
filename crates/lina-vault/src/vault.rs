// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The vault: who holds which credential, who may sign in with it, and what was done with it.

use std::collections::BTreeMap;
use std::fmt;
use std::time::SystemTime;

use crate::audit::{AuditEntry, AuditEvent, AuditLog};
use crate::grant::{GrantState, SignInGrant, SignInScope};
use crate::id::{AgentId, CredentialId, GrantId, PersonId, TaskId};
use crate::secret::SignInValues;
use crate::site::Site;

/// Who asks the vault for something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asker {
    /// A person in an authenticated client of their own.
    Person(PersonId),
    Agent(AgentId),
    /// The core itself, when a task ends.
    Core,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialState {
    Active,
    /// Closed for good. The value at its source is the person's to change or delete.
    Retired,
}

/// Stands for a credential wherever one is named. It holds no value and none can be read from it.
#[derive(Clone, Debug)]
pub struct CredentialHandle {
    id: CredentialId,
    holder: PersonId,
    site: Site,
    state: CredentialState,
}

impl CredentialHandle {
    pub fn id(&self) -> &CredentialId {
        &self.id
    }

    pub fn holder(&self) -> &PersonId {
        &self.holder
    }

    pub fn site(&self) -> &Site {
        &self.site
    }

    pub fn state(&self) -> CredentialState {
        self.state
    }
}

/// Fixed reasons only. The text of a source or a page could repeat a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultError {
    /// The person who asks has no such credential. Someone else's looks the same as none.
    NoSuchCredential,
    NoSuchGrant,
    /// The id was used before. Reusing it would bring back what was closed.
    Taken,
    /// Only a person adds, grants, withdraws or retires.
    NotAPerson,
    Retired,
    /// The grant is for another agent or task, or it has ended.
    NotGranted,
    /// The page is not at the site of the credential.
    WrongSite,
    SourceUnavailable,
    FillFailed,
}

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            VaultError::NoSuchCredential => "there is no such credential",
            VaultError::NoSuchGrant => "there is no such sign-in approval",
            VaultError::Taken => "this id was used before",
            VaultError::NotAPerson => "only the person who holds a credential can do this",
            VaultError::Retired => "this credential was retired",
            VaultError::NotGranted => "no approval covers this sign-in",
            VaultError::WrongSite => "the page is not at the site of this credential",
            VaultError::SourceUnavailable => "the password source did not answer",
            VaultError::FillFailed => "the sign-in form did not take the values",
        })
    }
}

impl std::error::Error for VaultError {}

/// The source gave no values. It carries no text, which could repeat one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceUnavailable;

/// The form did not take the values. It carries no text, which could repeat one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FillFailed;

/// Where the values are kept, such as the person's password manager.
pub trait Source {
    fn read(
        &self,
        holder: &PersonId,
        credential: &CredentialId,
    ) -> Result<SignInValues, SourceUnavailable>;
}

/// The sign-in form of an open page. Only an implementation of this sees the values.
pub trait SignInForm {
    /// The address of the page now, from the browser and not from the page's text.
    fn site(&self) -> Option<Site>;
    fn fill(&mut self, values: &SignInValues) -> Result<(), FillFailed>;
}

/// A sign-in that an agent asks for. The core fills in the agent and the task it runs for.
#[derive(Clone, Debug)]
pub struct SignInAttempt {
    pub holder: PersonId,
    pub grant: GrantId,
    pub agent: AgentId,
    pub task: TaskId,
}

/// Every credential, grant and record is kept under the person who holds it, so two people can use
/// the same names and neither learns of the other's.
#[derive(Clone, Debug, Default)]
pub struct Vault(BTreeMap<PersonId, Holdings>);

/// What one person holds.
#[derive(Clone, Debug, Default)]
struct Holdings {
    credentials: BTreeMap<CredentialId, CredentialHandle>,
    grants: BTreeMap<GrantId, SignInGrant>,
    audit: AuditLog,
}

impl Vault {
    /// Adds a credential to the vault of the person who asks.
    pub fn add(
        &mut self,
        at: SystemTime,
        by: &Asker,
        id: CredentialId,
        site: Site,
    ) -> Result<(), VaultError> {
        let holder = person(by)?;
        let own = self.0.entry(holder.clone()).or_default();
        if own.credentials.contains_key(&id) {
            return Err(VaultError::Taken);
        }
        own.audit.add(at, &id, by, AuditEvent::Added);
        let handle = CredentialHandle {
            id: id.clone(),
            holder: holder.clone(),
            site,
            state: CredentialState::Active,
        };
        own.credentials.insert(id, handle);
        Ok(())
    }

    /// Lets an agent sign in within `scope`, which names a credential of the person who asks.
    pub fn grant(
        &mut self,
        at: SystemTime,
        by: &Asker,
        id: GrantId,
        scope: SignInScope,
    ) -> Result<(), VaultError> {
        let own = self.own(by, VaultError::NoSuchCredential)?;
        let handle = own
            .credentials
            .get(&scope.credential)
            .ok_or(VaultError::NoSuchCredential)?;
        if handle.state == CredentialState::Retired {
            return Err(VaultError::Retired);
        }
        if handle.site != scope.site {
            return Err(VaultError::WrongSite);
        }
        if own.grants.contains_key(&id) {
            return Err(VaultError::Taken);
        }
        let event = AuditEvent::Granted(id.clone());
        own.audit.add(at, &scope.credential, by, event);
        own.grants.insert(id, SignInGrant::new(scope));
        Ok(())
    }

    pub fn withdraw(&mut self, at: SystemTime, by: &Asker, id: &GrantId) -> Result<(), VaultError> {
        let own = self.own(by, VaultError::NoSuchGrant)?;
        let grant = own.grants.get_mut(id).ok_or(VaultError::NoSuchGrant)?;
        end_grant(&mut own.audit, at, by, id, grant, GrantState::Withdrawn);
        Ok(())
    }

    /// Ends every grant of a task. The core calls it when the task ends.
    pub fn end_task(&mut self, at: SystemTime, task: &TaskId) {
        for own in self.0.values_mut() {
            own.end_grants(at, &Asker::Core, GrantState::TaskEnded, |scope| {
                scope.task == *task
            });
        }
    }

    /// Closes a credential and every grant on it, for good.
    pub fn retire(
        &mut self,
        at: SystemTime,
        by: &Asker,
        id: &CredentialId,
    ) -> Result<(), VaultError> {
        let own = self.own(by, VaultError::NoSuchCredential)?;
        let handle = own
            .credentials
            .get_mut(id)
            .ok_or(VaultError::NoSuchCredential)?;
        if handle.state == CredentialState::Retired {
            return Err(VaultError::Retired);
        }
        handle.state = CredentialState::Retired;
        own.audit.add(at, id, by, AuditEvent::Retired);
        own.end_grants(at, by, GrantState::CredentialRetired, |scope| {
            scope.credential == *id
        });
        Ok(())
    }

    /// Signs in on a person's behalf. The values go from `source` into `form`, and the
    /// answer says only whether the form took them.
    pub fn sign_in(
        &mut self,
        at: SystemTime,
        attempt: &SignInAttempt,
        source: &dyn Source,
        form: &mut dyn SignInForm,
    ) -> Result<(), VaultError> {
        let SignInAttempt {
            holder,
            grant: id,
            agent,
            task,
        } = attempt;
        let own = self.0.get_mut(holder).ok_or(VaultError::NoSuchGrant)?;
        let grant = own.grants.get(id).ok_or(VaultError::NoSuchGrant)?;
        let scope = grant.scope();
        let by = Asker::Agent(agent.clone());
        let mut record = |event| own.audit.add(at, &scope.credential, &by, event);

        let covered =
            grant.state() == GrantState::Active && scope.agent == *agent && scope.task == *task;
        let refusal = if !covered {
            Some(VaultError::NotGranted)
        } else if form.site().as_ref() != Some(&scope.site) {
            Some(VaultError::WrongSite)
        } else {
            None
        };
        if let Some(why) = refusal {
            record(AuditEvent::Refused(id.clone(), why));
            return Err(why);
        }

        record(AuditEvent::Read(id.clone()));
        let filled = match source.read(holder, &scope.credential) {
            Err(SourceUnavailable) => Err(VaultError::SourceUnavailable),
            // The page may have moved on while the source was asked.
            Ok(_) if form.site().as_ref() != Some(&scope.site) => Err(VaultError::WrongSite),
            Ok(values) => form
                .fill(&values)
                .map_err(|FillFailed| VaultError::FillFailed),
        };
        record(match filled {
            Ok(()) => AuditEvent::Filled(id.clone()),
            Err(why) => AuditEvent::Stopped(id.clone(), why),
        });
        filled
    }

    /// The person's own credentials, retired ones included.
    pub fn credentials_of<'a>(
        &'a self,
        person: &'a PersonId,
    ) -> impl Iterator<Item = &'a CredentialHandle> {
        let own = self.0.get(person).into_iter();
        own.flat_map(|own| own.credentials.values())
    }

    /// The grants on the person's own credentials, ended ones included.
    pub fn grants_of<'a>(
        &'a self,
        person: &'a PersonId,
    ) -> impl Iterator<Item = (&'a GrantId, &'a SignInGrant)> {
        self.0.get(person).into_iter().flat_map(|own| &own.grants)
    }

    /// What was done with the person's own credentials, oldest first.
    pub fn audit_of(&self, person: &PersonId) -> &[AuditEntry] {
        self.0.get(person).map_or(&[], |own| own.audit.entries())
    }

    /// What the person who asks holds, or `none` when nothing was ever added.
    fn own(&mut self, by: &Asker, none: VaultError) -> Result<&mut Holdings, VaultError> {
        self.0.get_mut(person(by)?).ok_or(none)
    }
}

impl Holdings {
    fn end_grants(
        &mut self,
        at: SystemTime,
        by: &Asker,
        state: GrantState,
        which: impl Fn(&SignInScope) -> bool,
    ) {
        for (id, grant) in &mut self.grants {
            if which(grant.scope()) {
                end_grant(&mut self.audit, at, by, id, grant, state);
            }
        }
    }
}

/// Ends a grant and records it, unless it had ended before.
fn end_grant(
    audit: &mut AuditLog,
    at: SystemTime,
    by: &Asker,
    id: &GrantId,
    grant: &mut SignInGrant,
    state: GrantState,
) {
    if grant.end(state) {
        let event = match state {
            GrantState::TaskEnded => AuditEvent::GrantEnded,
            _ => AuditEvent::GrantWithdrawn,
        };
        audit.add(at, &grant.scope().credential, by, event(id.clone()));
    }
}

fn person(by: &Asker) -> Result<&PersonId, VaultError> {
    match by {
        Asker::Person(person) => Ok(person),
        Asker::Agent(_) | Asker::Core => Err(VaultError::NotAPerson),
    }
}
