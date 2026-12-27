// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! How far a statement can be trusted. A grade goes down and never up.

use std::fmt;

use crate::holder::Actor;

/// Ordered from the weakest to the strongest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EvidenceGrade {
    External,
    Agent,
    Owner,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvidenceError {
    /// The new grade is above the one the evidence has.
    Raised {
        from: EvidenceGrade,
        to: EvidenceGrade,
    },
    /// A conclusion names nothing it rests on.
    NoBasis,
}

impl fmt::Display for EvidenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EvidenceError::Raised { from, to } => {
                write!(f, "evidence of grade {from:?} cannot be raised to {to:?}")
            }
            EvidenceError::NoBasis => f.write_str("a conclusion needs evidence to rest on"),
        }
    }
}

impl std::error::Error for EvidenceError {}

/// The grade of one record. It is set by the source, so no caller can choose a higher one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    grade: EvidenceGrade,
}

impl Evidence {
    pub fn from_source(source: &Actor) -> Self {
        Self {
            grade: source.grade(),
        }
    }

    /// A conclusion is as strong as the weakest evidence it rests on. More evidence of the same
    /// grade does not raise it.
    pub fn concluded_from<'a>(
        basis: impl IntoIterator<Item = &'a Evidence>,
    ) -> Result<Self, EvidenceError> {
        let grade = basis.into_iter().map(|e| e.grade).min();
        grade
            .map(|grade| Self { grade })
            .ok_or(EvidenceError::NoBasis)
    }

    pub fn grade(&self) -> EvidenceGrade {
        self.grade
    }

    pub fn lower(&mut self, to: EvidenceGrade) -> Result<(), EvidenceError> {
        if to > self.grade {
            return Err(EvidenceError::Raised {
                from: self.grade,
                to,
            });
        }
        self.grade = to;
        Ok(())
    }
}
