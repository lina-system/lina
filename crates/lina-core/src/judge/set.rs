//! A point's labelled set: invented cases, each with its facts, the default's answer and the right answer
//! (docs/core/goals.md).

use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::Deserialize;
use serde_json::Value;

use super::{Case, Misfit, Point};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    cases: Vec<Labelled>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Labelled {
    name: String,
    facts: Value,
    /// The answers open in the case, at a point whose cases list them.
    #[serde(default)]
    choices: Vec<String>,
    /// What the default decides in the case; left out at a point whose default is fixed.
    default: Option<String>,
    answer: String,
}

pub(crate) struct Example {
    pub(crate) name: String,
    pub(crate) case: Case,
    /// The right answer, as its place among the case's answers.
    pub(crate) right: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum SetError {
    #[error("could not read {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{} is not a labelled set", path.display())]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("the case `{name}` does not fit its point: {misfit}")]
    Case { name: String, misfit: Misfit },
}

/// The labelled set of `point` in `folder`, each case built as a caller of the point would build it.
pub(crate) fn load(folder: &Path, point: Point) -> Result<Vec<Example>, SetError> {
    let path = folder.join(format!("{point}.json"));
    let text = fs::read_to_string(&path).map_err(|source| SetError::Read {
        path: path.clone(),
        source,
    })?;
    let file: File =
        serde_json::from_str(&text).map_err(|source| SetError::Parse { path, source })?;
    file.cases
        .into_iter()
        .map(|labelled| {
            let name = labelled.name.clone();
            example(point, labelled).map_err(|misfit| SetError::Case { name, misfit })
        })
        .collect()
}

fn example(point: Point, labelled: Labelled) -> Result<Example, Misfit> {
    let choices: Vec<&str> = labelled.choices.iter().map(String::as_str).collect();
    let case = match (labelled.default.as_deref(), choices.is_empty()) {
        (None, true) => Case::fixed(point, labelled.facts),
        (Some(default), true) => Case::own(point, labelled.facts, default),
        (Some(default), false) => Case::among(point, labelled.facts, &choices, default),
        (None, false) => Err(Misfit::Shape {
            point,
            takes: "its default from the caller",
        }),
    }?;
    let right = case
        .answers
        .iter()
        .position(|answer| *answer == labelled.answer)
        .ok_or(Misfit::Answer {
            point,
            word: labelled.answer,
        })?;
    Ok(Example {
        name: labelled.name,
        case,
        right,
    })
}
