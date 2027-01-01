// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The to-dos of the owner: their own and the items of an external tracker.

use crate::Error;
pub use lina_contract::goals::TodoContent;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TodoEnd {
    /// The words of the owner. Empty when they only ticked it off.
    Owner(String),
    /// Its tracker closed it.
    Tracker,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Todo {
    content: TodoContent,
    end: Option<TodoEnd>,
}

impl Todo {
    pub fn new(content: TodoContent) -> Self {
        let end = (content.closed == Some(true)).then_some(TodoEnd::Tracker);
        Self { content, end }
    }

    pub fn content(&self) -> &TodoContent {
        &self.content
    }

    pub fn end(&self) -> Option<&TodoEnd> {
        self.end.as_ref()
    }

    /// Any other delivery is old or repeats one, and changes nothing.
    pub fn is_revised_by(&self, content: &TodoContent) -> bool {
        content.revision > self.content.revision
    }

    /// It follows the tracker only when the state there moved, so what the owner ended or opened
    /// again stays so.
    pub fn revise(&mut self, content: TodoContent) {
        if content.closed != self.content.closed {
            match content.closed {
                Some(true) if self.end.is_none() => self.end = Some(TodoEnd::Tracker),
                Some(false) if self.end == Some(TodoEnd::Tracker) => self.end = None,
                _ => {}
            }
        }
        self.content = content;
    }

    pub fn answer(&mut self, words: String) -> Result<(), Error> {
        if self.end.is_some() {
            return Err(Error::Closed);
        }
        self.end = Some(TodoEnd::Owner(words));
        Ok(())
    }

    pub fn can_be_reopened(&self) -> bool {
        matches!(self.end, Some(TodoEnd::Owner(_)))
    }

    /// Takes the answer of the owner back.
    pub fn reopen(&mut self) -> Result<(), Error> {
        if !self.can_be_reopened() {
            return Err(Error::NotReady);
        }
        self.end = None;
        Ok(())
    }
}
