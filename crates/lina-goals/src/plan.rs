// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::collections::{BTreeMap, BTreeSet};

use crate::Error;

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
    fn kind(&self) -> OutputType {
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

    pub(crate) fn accepts(&self, outputs: &Outputs) -> bool {
        self.outputs.len() == outputs.len()
            && outputs
                .iter()
                .all(|(k, v)| self.outputs.get(k) == Some(&v.kind()))
    }
}

#[derive(Clone, Debug)]
pub struct PlanVersion {
    pub steps: Vec<Step>,
    // Old references follow replacements without rewriting a saved step.
    pub(crate) current: BTreeMap<StepId, StepId>,
}

impl PlanVersion {
    pub(crate) fn build(history: &[Self], steps: Vec<Step>) -> Result<Self, Error> {
        let previous = history.last();
        let ids: BTreeSet<_> = steps.iter().map(|s| s.id).collect();
        if ids.len() != steps.len() {
            return Err(Error::InvalidPlan);
        }
        let mut current = previous.map(|p| p.current.clone()).unwrap_or_default();
        let mut replaced = BTreeSet::new();
        for step in &steps {
            if let Some(saved) = previous.and_then(|p| p.step(step.id)) {
                if saved != step {
                    return Err(Error::InvalidPlan);
                }
                continue;
            }
            if history.iter().any(|p| p.step(step.id).is_some()) {
                return Err(Error::InvalidPlan);
            }
            if let Some(old) = step.replaces {
                if ids.contains(&old)
                    || !replaced.insert(old)
                    || previous.and_then(|p| p.step(old)).is_none()
                {
                    return Err(Error::InvalidPlan);
                }
                for target in current.values_mut() {
                    if *target == old {
                        *target = step.id;
                    }
                }
            }
            current.insert(step.id, step.id);
        }
        current.retain(|_, id| ids.contains(id));
        // Require dependency order so readiness and skip propagation take a single pass.
        let mut earlier = BTreeMap::<StepId, &Step>::new();
        for step in &steps {
            let source = |id: StepId| {
                if let Some(key) = current.get(&id) {
                    return earlier.get(key).copied();
                }
                // A retained step can still name a dropped prerequisite. Keep its
                // original schema for validation, but never dispatch on its old result.
                previous?.step(step.id)?;
                history.iter().rev().find_map(|p| p.step(id))
            };
            let field_type = |id, field: &str| {
                if !step.after.contains(&id) {
                    return None;
                }
                source(id)?.outputs.get(field)
            };
            if step.after.iter().any(|&id| source(id).is_none())
                || step
                    .when
                    .as_ref()
                    .is_some_and(|c| field_type(c.step, &c.field) != Some(&c.equals.kind()))
                || step.uses.iter().any(|i| {
                    field_type(i.step, &i.field)
                        .is_none_or(|t| step.outputs.get(&i.repeat_as) != Some(t))
                })
            {
                return Err(Error::InvalidPlan);
            }
            earlier.insert(step.id, step);
        }
        Ok(Self { steps, current })
    }

    pub(crate) fn step(&self, id: StepId) -> Option<&Step> {
        self.steps.iter().find(|s| s.id == id)
    }
}
