// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The steps of a plan and the proof of a result. What they do to a goal is decided in
//! `lina-goals`.

use std::collections::BTreeMap;

pub type StepId = u64;
pub type Outputs = BTreeMap<String, TypedOutput>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypedOutput {
    Bool(bool),
    Integer(i64),
    Text(String),
    FileHash([u8; 32]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputType {
    Bool,
    Integer,
    Text,
    FileHash,
}

impl TypedOutput {
    pub fn kind(&self) -> OutputType {
        match self {
            Self::Bool(_) => OutputType::Bool,
            Self::Integer(_) => OutputType::Integer,
            Self::Text(_) => OutputType::Text,
            Self::FileHash(_) => OutputType::FileHash,
        }
    }
}

/// Login keys identify tools, permissions identify resources, and program keys
/// identify installations. Steps sharing a dependency declare the same key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    Login(String),
    Permission(String),
    Program(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepKind {
    Worker,
    Delegated(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Condition {
    pub step: StepId,
    pub field: String,
    pub equals: TypedOutput,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub step: StepId,
    pub field: String,
    pub repeat_as: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub id: StepId,
    pub kind: StepKind,
    pub replaces: Option<StepId>,
    pub after: Vec<StepId>,
    pub when: Option<Condition>,
    pub needs: Vec<Access>,
    pub outputs: BTreeMap<String, OutputType>,
    pub uses: Vec<Input>,
}

impl Step {
    pub fn new(id: StepId) -> Self {
        Self {
            id,
            kind: StepKind::Worker,
            replaces: None,
            after: vec![],
            when: None,
            needs: vec![],
            outputs: BTreeMap::new(),
            uses: vec![],
        }
    }

    /// Whether these are exactly the outputs the step declares.
    pub fn accepts(&self, outputs: &Outputs) -> bool {
        self.outputs.len() == outputs.len()
            && outputs
                .iter()
                .all(|(k, v)| self.outputs.get(k) == Some(&v.kind()))
    }
}

/// What a to-do of the owner says. An item of an external tracker also says where it comes from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TodoContent {
    pub text: String,
    /// A day as `YYYY-MM-DD`.
    pub due: Option<String>,
    /// Names the item in its tracker, so that a second delivery finds the same to-do.
    pub once_key: Option<String>,
    /// Orders the deliveries of one item.
    pub revision: Option<i64>,
    /// Its address or key in the tracker.
    pub reference: Option<String>,
    /// Whether it is closed in the tracker.
    pub closed: Option<bool>,
    pub milestone: Option<String>,
    pub labels: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Evidence {
    Verified(String),
    Missing,
    Unreadable,
}

impl Evidence {
    /// What proves the result. A blank reference proves nothing.
    pub fn reference(&self) -> Option<&str> {
        match self {
            Self::Verified(reference) if !reference.trim().is_empty() => Some(reference),
            _ => None,
        }
    }
}
