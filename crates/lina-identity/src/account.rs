// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Outside accounts and the people they belong to (#97). Only the owner's answer links the two.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::holder::{Actor, Holder};
use crate::id::InvalidId;

/// An account of an outside service, such as a mail address or a messenger account.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Account {
    service: String,
    name: String,
}

impl Account {
    pub fn new(service: &str, name: &str) -> Result<Self, InvalidId> {
        let valid = |text: &str| {
            !text.is_empty() && text.trim() == text && !text.chars().any(char::is_control)
        };
        if !valid(service) || !valid(name) {
            return Err(InvalidId);
        }
        Ok(Self {
            service: service.to_owned(),
            name: name.to_owned(),
        })
    }

    pub fn service(&self) -> &str {
        &self.service
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

/// What suggests that an account belongs to a person. It is shown with the question and links nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sign {
    SamePhoneNumber,
    SameMailAddress,
    SameName,
    SharedRoom,
}

/// A question for the owner: does this account belong to this holder?
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    pub account: Account,
    pub holder: Holder,
    pub signs: BTreeSet<Sign>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Same,
    /// Remembered, so the same question is not asked again.
    Different,
    NotNow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkError {
    NotOwner,
    /// The account belongs to someone already. The owner splits that link first.
    AlreadyLinked,
    NotLinked,
    /// Nothing suggests that the two belong together.
    NoSign,
    /// The owner has said that these are different people.
    SaidDifferent,
    /// There is no open question about this pair.
    NotAsked,
    /// An account belongs to one person, so a group cannot hold it.
    Group,
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LinkError::NotOwner => "only the owner links or splits an account",
            LinkError::AlreadyLinked => "the account is linked already; split it first",
            LinkError::NotLinked => "the account is not linked",
            LinkError::NoSign => "nothing suggests that this account belongs to this person",
            LinkError::SaidDifferent => "the owner said that these are different people",
            LinkError::NotAsked => "there is no open question about this account and person",
            LinkError::Group => "a group cannot hold an account",
        })
    }
}

impl std::error::Error for LinkError {}

/// Which account belongs to whom.
#[derive(Clone, Debug, Default)]
pub struct Roster {
    links: BTreeMap<Account, Holder>,
    open: BTreeMap<(Account, Holder), BTreeSet<Sign>>,
    different: BTreeSet<(Account, Holder)>,
}

impl Roster {
    /// Opens a question for the owner. Any number of signs still links nothing.
    pub fn propose(&mut self, proposal: Proposal) -> Result<(), LinkError> {
        let Proposal {
            account,
            holder,
            signs,
        } = proposal;
        person_only(&holder)?;
        if signs.is_empty() {
            return Err(LinkError::NoSign);
        }
        if self.links.contains_key(&account) {
            return Err(LinkError::AlreadyLinked);
        }
        let pair = (account, holder);
        if self.different.contains(&pair) {
            return Err(LinkError::SaidDifferent);
        }
        self.open.entry(pair).or_default().extend(signs);
        Ok(())
    }

    /// Closes an open question with the owner's answer.
    pub fn answer(
        &mut self,
        by: &Actor,
        account: &Account,
        holder: &Holder,
        answer: Answer,
    ) -> Result<(), LinkError> {
        owner_only(by)?;
        let pair = (account.clone(), holder.clone());
        if !self.open.contains_key(&pair) {
            return Err(LinkError::NotAsked);
        }
        match answer {
            Answer::Same => return self.link(by, account, holder),
            Answer::Different => {
                self.different.insert(pair.clone());
            }
            Answer::NotNow => {}
        }
        self.open.remove(&pair);
        Ok(())
    }

    /// Links an account because the owner says so, asked or not. It replaces an earlier "different".
    pub fn link(
        &mut self,
        by: &Actor,
        account: &Account,
        holder: &Holder,
    ) -> Result<(), LinkError> {
        owner_only(by)?;
        person_only(holder)?;
        if self.links.contains_key(account) {
            return Err(LinkError::AlreadyLinked);
        }
        self.different.remove(&(account.clone(), holder.clone()));
        self.open.retain(|(asked, _), _| asked != account);
        self.links.insert(account.clone(), holder.clone());
        Ok(())
    }

    pub fn split(&mut self, by: &Actor, account: &Account) -> Result<(), LinkError> {
        owner_only(by)?;
        match self.links.remove(account) {
            Some(_) => Ok(()),
            None => Err(LinkError::NotLinked),
        }
    }

    pub fn holder_of(&self, account: &Account) -> Option<&Holder> {
        self.links.get(account)
    }

    pub fn accounts_of<'a>(&'a self, holder: &'a Holder) -> impl Iterator<Item = &'a Account> {
        self.links
            .iter()
            .filter(move |(_, linked)| *linked == holder)
            .map(|(account, _)| account)
    }

    pub fn open_proposals(&self) -> impl Iterator<Item = Proposal> + '_ {
        self.open.iter().map(|((account, holder), signs)| Proposal {
            account: account.clone(),
            holder: holder.clone(),
            signs: signs.clone(),
        })
    }
}

fn owner_only(by: &Actor) -> Result<(), LinkError> {
    match by {
        Actor::Owner => Ok(()),
        Actor::Agent(_) | Actor::External(_) => Err(LinkError::NotOwner),
    }
}

fn person_only(holder: &Holder) -> Result<(), LinkError> {
    match holder {
        Holder::Owner | Holder::Person(_) => Ok(()),
        Holder::Group(_) => Err(LinkError::Group),
    }
}
