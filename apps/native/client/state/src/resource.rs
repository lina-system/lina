// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One list the core holds, and whether the copy here still matches it.

use crate::freshness::Freshness;
use crate::{LoadStatus, ReadFailure, ReadId};

#[derive(Debug)]
pub(crate) struct Resource<T> {
    pub(crate) data: Option<T>,
    pub(crate) freshness: Freshness,
}

impl<T: PartialEq> Resource<T> {
    pub(crate) fn due() -> Self {
        Self {
            data: None,
            freshness: Freshness::due(),
        }
    }

    pub(crate) fn restored(data: T) -> Self {
        Self {
            data: Some(data),
            freshness: Freshness::fresh(),
        }
    }

    pub(crate) fn status(&self) -> LoadStatus {
        self.freshness.status(self.data.is_some())
    }

    /// Ends `read` if this resource waits for it. True means the UI has something to draw again.
    pub(crate) fn settle(&mut self, read: ReadId, outcome: Result<T, ReadFailure>) -> bool {
        let before = self.status();
        if !self
            .freshness
            .settle(read, outcome.as_ref().map(|_| ()).map_err(|failure| *failure))
        {
            return false;
        }
        let new = outcome.ok().filter(|data| self.data.as_ref() != Some(data));
        let replaced = new.is_some();
        self.data = new.or(self.data.take());
        replaced || self.status() != before
    }

    pub(crate) fn settled(&self) -> Option<&T> {
        self.data.as_ref().filter(|_| self.freshness.is_fresh())
    }
}
