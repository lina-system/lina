// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Whose name a worker's commits carry, checked before a push (#1841).

use std::collections::BTreeMap;
use std::fmt;

use crate::grant::{Asker, GrantError, owner_only};
use crate::id::RepositoryId;

/// The bot user of the organisation's GitHub App. GitHub credits a commit by its author email.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerBot {
    pub email: String,
}

/// The author of one commit, read from the repository and not from the worker's report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub id: String,
    pub author_name: String,
    pub author_email: String,
}

/// The first commit whose author is not the one set for the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushRefusal {
    pub commit: Commit,
    pub expected_name: String,
    pub expected_email: String,
}

impl fmt::Display for PushRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Quoted, so an odd name in a commit cannot break the line.
        write!(
            f,
            "push refused: commit {:?} is by {:?} <{:?}>, and this repository expects {:?} <{:?}>",
            self.commit.id,
            self.commit.author_name,
            self.commit.author_email,
            self.expected_name,
            self.expected_email,
        )
    }
}

impl std::error::Error for PushRefusal {}

/// The setting of each repository. One without a setting is off and its commits are not checked.
#[derive(Clone, Debug, Default)]
pub struct CommitAuthors {
    bots: BTreeMap<RepositoryId, WorkerBot>,
}

impl CommitAuthors {
    pub fn turn_on(
        &mut self,
        by: &Asker,
        repository: RepositoryId,
        bot: WorkerBot,
    ) -> Result<(), GrantError> {
        owner_only(by)?;
        self.bots.insert(repository, bot);
        Ok(())
    }

    pub fn turn_off(&mut self, by: &Asker, repository: &RepositoryId) -> Result<(), GrantError> {
        owner_only(by)?;
        self.bots.remove(repository);
        Ok(())
    }

    /// Checks every commit a push would add. Each must have the bot's email and the name of the
    /// agent that did the work.
    pub fn check_push(
        &self,
        repository: &RepositoryId,
        agent_name: &str,
        commits: &[Commit],
    ) -> Result<(), PushRefusal> {
        let Some(bot) = self.bots.get(repository) else {
            return Ok(());
        };
        let wrong = commits
            .iter()
            .find(|commit| commit.author_email != bot.email || commit.author_name != agent_name);
        match wrong {
            None => Ok(()),
            Some(commit) => Err(PushRefusal {
                commit: commit.clone(),
                expected_name: agent_name.to_owned(),
                expected_email: bot.email.clone(),
            }),
        }
    }
}
