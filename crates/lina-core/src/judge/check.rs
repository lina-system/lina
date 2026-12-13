//! `lina-core judge check`: runs each point's labelled set against the judge and against the default, and writes for
//! each point the share of right answers of both and the judge's time (docs/core/goals.md).

use std::path::PathBuf;
use std::sync::Arc;
use std::{fs, io};

use serde_json::json;
use tokio::time::Instant;
use uuid::Uuid;

use super::set::{self, SetError};
use super::{Asker, Model, Point, TABLE, millis, read, send};
use crate::model::Magpie;

pub struct Run {
    pub sets: PathBuf,
    pub output: PathBuf,
    pub gateway: Magpie,
    pub model: Model,
}

#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    #[error(transparent)]
    Set(#[from] SetError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

const HEAD: &str = "| Point | Switch | Cases | Judge right | Default right | Judge gave no answer | Median ms | Max ms |\n\
    | --- | --- | --- | --- | --- | --- | --- | --- |\n";

/// Every point is read by the judge itself, whatever its switch says: the table is the evidence a switch moves on.
pub async fn check(run: Run) -> Result<(), CheckError> {
    let mut sets = Vec::new();
    for &point in Point::ALL {
        sets.push((point, set::load(&run.sets, point)?));
    }
    fs::create_dir_all(&run.output)?;
    let (gateway, session) = (Arc::new(run.gateway), Uuid::new_v4().to_string());
    let (mut table, mut lines) = (HEAD.to_owned(), String::new());
    for (point, examples) in sets {
        let row = TABLE[point as usize];
        let (mut judged, mut defaulted, mut silent) = (0, 0, 0);
        let mut times = Vec::new();
        for example in &examples {
            let case = &example.case;
            let began = Instant::now();
            let mut request = send(&gateway, &run.model, &session, case, Asker::default());
            let read = read(case, &mut request, began + row.limit).await;
            let time = millis(began.elapsed());
            // A late request is read to its end before the next case is asked: it leaves its row, also at the end of
            // the run, and takes no time from the next case.
            if !request.is_finished() {
                let _ = request.await;
            }
            times.push(time);
            let mut line = json!({
                "point": point.name(),
                "case": example.name,
                "right": case.answers[example.right],
                "default": case.answers[case.default],
                "ms": time,
            });
            match read {
                Ok(said) => {
                    judged += usize::from(said.answer == example.right);
                    line["judge"] = case.answers[said.answer].as_str().into();
                }
                Err(why) => {
                    silent += 1;
                    line["fallback"] = why.name().into();
                }
            }
            defaulted += usize::from(case.default == example.right);
            lines.push_str(&line.to_string());
            lines.push('\n');
        }
        times.sort_unstable();
        let cases = examples.len();
        let (median, max) = match times.as_slice() {
            [] => (0, 0),
            sorted => (
                (sorted[(cases - 1) / 2] + sorted[cases / 2]) / 2,
                sorted[cases - 1],
            ),
        };
        let switch = if row.on { "on" } else { "off" };
        table.push_str(&format!(
            "| `{point}` | {switch} | {cases} | {judged}/{cases} | {defaulted}/{cases} | {silent} | {median} | {max} |\n"
        ));
    }
    fs::write(run.output.join("cases.jsonl"), lines)?;
    fs::write(run.output.join("table.md"), table)?;
    Ok(())
}
