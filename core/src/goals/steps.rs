//! A goal as a multi-step run (lina#675, docs/design/multi-step-execution.md): the saved plan versions, the typed
//! outputs of a step, the condition a later step starts on, and what holds a step. Whether a step may start is one
//! SQL rule, `goals.step_blocks` and `goals.step_ready`, which every path that starts a run asks.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::{
    GoalId, NewTask, RunId, StartedBy, TaskId, TaskNeeds, artifact, exec, exists, query_col,
    query_map, query_opt_col,
};
use crate::artifacts;
use crate::forge::Git;
use crate::permissions::redact;
use crate::store::{Store, StoreError, Transaction};

/// The file a step writes its declared outputs to.
pub const OUTPUTS_FILE: &str = "outputs.json";
const MAX_OUTPUTS: usize = 16;
const MAX_OUTPUTS_BYTES: i64 = 64 * 1024;
const MAX_TEXT_CHARS: usize = 200;

const SAVE_VERSION: &str = "INSERT INTO goals.plan_versions (goal_id, version, graph, turn_id)
    SELECT $1, coalesce(max(version), 0) + 1, goals.plan_graph($1), $2 FROM goals.plan_versions WHERE goal_id = $1";
const BIND: &str = "SELECT goals.bind_step_inputs($1)";
const REBIND: &str =
    "SELECT goals.bind_step_inputs(goal_id, task_id) FROM goals.tasks WHERE task_id = $1";
const KEEP_INPUTS: &str =
    "INSERT INTO goals.run_inputs (run_id, after_n, source_task, source_run, name, sha256)
    SELECT r.run_id, i.after_n, i.source_task, i.source_run, a.name, a.sha256
    FROM goals.runs r JOIN goals.step_inputs i ON i.task_id = r.task_id
    JOIN goals.artifacts a ON a.run_id = i.source_run WHERE r.run_id = $1";
const BLOCKED: &str = "SELECT string_agg(why, '; ' ORDER BY after_n NULLS FIRST, kind DESC) FROM goals.step_blocks($1, $2)";
const RUN_HELD: &str = "SELECT 1 FROM goals.run_blocks($1) LIMIT 1";
const CURRENT: &str = "SELECT c.task_id, c.n, c.title,
        (SELECT string_agg(b.why, '; ' ORDER BY b.kind DESC) FROM goals.step_blocks(c.task_id, true) b WHERE b.after_n IS NULL)
    FROM goals.tasks t JOIN goals.tasks c ON c.task_id = goals.step_current(t.goal_id, t.n)
    WHERE t.task_id = $1";
const PLANNED: &str =
    "SELECT task_id, n, title, state, needs, after FROM goals.tasks WHERE goal_id = $1 ORDER BY n";
const DECLARED: &str = "SELECT t.needs FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE r.run_id = $1 AND r.state = 'checking' AND r.outputs IS NULL AND t.needs ? 'outputs'";
const KEEP_OUTPUTS: &str =
    "UPDATE goals.runs SET outputs = $2 WHERE run_id = $1 AND state = 'checking'";
const OUTPUTS_MISSING: &str = "SELECT r.outputs IS NULL AND t.needs ? 'outputs'
    FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE r.run_id = $1";
const EVIDENCE: &str = "SELECT r.attempt, r.plan_version, r.definition_why, r.outputs,
        ARRAY(SELECT i.after_n || '/' || i.name || ' sha256 ' || encode(i.sha256, 'hex') || ' from run ' || i.source_run
              FROM goals.run_inputs i WHERE i.run_id = r.run_id ORDER BY i.after_n, i.name)
    FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE t.goal_id = $1 AND t.n = $2 ORDER BY r.attempt";

/// The kind the plan named. `goals.tasks.kind` tells only code from the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlannedKind {
    Code,
    Research,
    Operations,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputType {
    Boolean,
    Integer,
    String,
}

/// One field a step promises in [`OUTPUTS_FILE`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: OutputType,
    /// The only texts a `string` may hold; any when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
}

impl Output {
    fn refuses(&self, value: &Value) -> Option<String> {
        let name = &self.name;
        match (self.kind, value) {
            (OutputType::Boolean, Value::Bool(_)) => None,
            (OutputType::Integer, Value::Number(n)) if n.as_i64().is_some() => None,
            (OutputType::String, Value::String(text)) => {
                if !self.values.is_empty() && !self.values.contains(text) {
                    Some(format!("{name} must be one of: {}", self.values.join(", ")))
                } else if text.chars().count() > MAX_TEXT_CHARS {
                    Some(format!("{name} is over {MAX_TEXT_CHARS} characters"))
                } else if redact::stored(text) != *text {
                    Some(format!("{name} holds a secret"))
                } else {
                    None
                }
            }
            _ => Some(format!("{name} must be {}", self.describe())),
        }
    }

    fn describe(&self) -> String {
        match self.kind {
            OutputType::Boolean => "true or false".to_owned(),
            OutputType::Integer => "a whole number".to_owned(),
            OutputType::String if self.values.is_empty() => "a text".to_owned(),
            OutputType::String => format!("one of: {}", self.values.join(", ")),
        }
    }
}

/// The step starts only when `field` of the outputs of step `task` equals `equals`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RunWhen {
    pub task: i32,
    pub field: String,
    pub equals: Value,
}

/// Refuses outputs no file could satisfy.
pub(crate) fn check_outputs(outputs: &[Output]) -> Result<(), String> {
    if outputs.len() > MAX_OUTPUTS {
        return Err(format!("a task declares at most {MAX_OUTPUTS} outputs"));
    }
    let mut names = HashSet::new();
    for output in outputs {
        let name = output.name.as_str();
        let plain = name.starts_with(|c: char| c.is_ascii_lowercase())
            && name.len() <= 40
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !plain {
            return Err(format!(
                "an output is named in lowercase letters, digits and _, starting with a letter, and '{name}' is not"
            ));
        }
        if !names.insert(name) {
            return Err(format!("the output {name} is declared twice"));
        }
        if !output.values.is_empty() && output.kind != OutputType::String {
            return Err(format!(
                "only a string output takes values, and {name} is not one"
            ));
        }
    }
    Ok(())
}

/// What the brief tells the worker about the outputs it must record.
pub(super) fn outputs_note(outputs: &[Output]) -> String {
    let fields: Vec<String> = outputs
        .iter()
        .map(|o| format!("\n- {}: {}", o.name, o.describe()))
        .collect();
    format!(
        "\nOutputs to record: write {OUTPUTS_FILE}, one JSON object with exactly these fields, and name it in `artifacts`. \
         A missing, extra or mistyped field sends the work back.{}",
        fields.concat()
    )
}

fn parse(outputs: &[Output], bytes: &[u8]) -> Result<Value, String> {
    let Ok(Value::Object(mut given)) = serde_json::from_slice(bytes) else {
        return Err("it is not a JSON object".to_owned());
    };
    let mut kept = Map::new();
    for output in outputs {
        let value = given
            .remove(&output.name)
            .ok_or_else(|| format!("{} is missing", output.name))?;
        if let Some(why) = output.refuses(&value) {
            return Err(why);
        }
        kept.insert(output.name.clone(), value);
    }
    match given.keys().next() {
        Some(extra) => Err(format!(
            "{} is not a declared output",
            redact::stored(extra)
        )),
        None => Ok(Value::Object(kept)),
    }
}

/// The declared outputs of a run in `checking`, read from its upload.
pub(super) enum Recorded {
    Valid(Value),
    /// The file breaks what the task declared.
    Invalid(String),
    /// The core could not read the file, which says nothing about it.
    Unread(String),
}

/// `None` when the task declares no outputs or the run's are kept already. Reads the file outside every transaction.
pub(super) async fn read_outputs(
    store: &Store,
    home: &Path,
    run: RunId,
    forge: Option<&Git>,
) -> Result<Option<Recorded>, StoreError> {
    let found = store
        .shared(async |tx| {
            let Some(needs) = query_opt_col::<Json<TaskNeeds>>(tx, DECLARED, &[&run.0]).await?
            else {
                return Ok(None);
            };
            let file = artifact::artifact(tx, run, OUTPUTS_FILE).await?;
            Ok(Some((needs.0.outputs, file)))
        })
        .await?;
    let Some((outputs, file)) = found else {
        return Ok(None);
    };
    let Some(file) = file else {
        return Ok(Some(Recorded::Invalid("it was not uploaded".to_owned())));
    };
    if file.large || file.bytes > MAX_OUTPUTS_BYTES {
        return Ok(Some(Recorded::Invalid("it is over 64 KiB".to_owned())));
    }
    let read = artifacts::read_settled(store, home, forge, run, OUTPUTS_FILE, &file).await?;
    Ok(Some(match read {
        Ok(bytes) => match parse(&outputs, &bytes) {
            Ok(values) => Recorded::Valid(values),
            Err(why) => Recorded::Invalid(why),
        },
        Err(unread) => Recorded::Unread(unread.to_string()),
    }))
}

pub(super) async fn keep_outputs(
    tx: &Transaction<'_>,
    run: RunId,
    values: &Value,
) -> Result<(), StoreError> {
    exec(tx, KEEP_OUTPUTS, &[&run.0, values]).await
}

/// Whether the run's task declares outputs that the run did not record.
pub(crate) async fn outputs_missing(tx: &Transaction<'_>, run: RunId) -> Result<bool, StoreError> {
    query_col(tx, OUTPUTS_MISSING, &[&run.0]).await
}

/// Keeps the plan as it stands after a change as the goal's next version, in the transaction of the change.
pub(super) async fn save_version(
    tx: &Transaction<'_>,
    goal: GoalId,
    turn: Option<Uuid>,
) -> Result<(), StoreError> {
    exec(tx, SAVE_VERSION, &[&goal.0, &turn]).await
}

/// Binds the goal's waiting steps to the runs of the steps that are done now. A step already bound keeps its binding.
pub(super) async fn bind_inputs(tx: &Transaction<'_>, goal: GoalId) -> Result<(), StoreError> {
    exec(tx, BIND, &[&goal.0]).await
}

/// Moves a step someone asked to retry to the current runs of the steps it comes after.
pub(super) async fn rebind_inputs(tx: &Transaction<'_>, step: TaskId) -> Result<(), StoreError> {
    exec(tx, REBIND, &[&step.0]).await
}

/// Keeps the files the queued attempt is given.
pub(super) async fn keep_inputs(tx: &Transaction<'_>, run: RunId) -> Result<(), StoreError> {
    exec(tx, KEEP_INPUTS, &[&run.0]).await
}

/// Why the plan keeps the step from starting, `None` when nothing does. An attempt the session or the person asked
/// for takes corrected inputs; one the core queues by itself keeps to the recorded ones.
pub(super) async fn blocked(
    tx: &Transaction<'_>,
    step: TaskId,
    started_by: StartedBy,
) -> Result<Option<String>, StoreError> {
    query_col(tx, BLOCKED, &[&step.0, &asked_for(started_by)]).await
}

pub(super) fn asked_for(started_by: StartedBy) -> bool {
    matches!(started_by, StartedBy::Agent | StartedBy::Person)
}

/// Whether the plan holds back the step's queued run: a step it comes after was removed or changed kind, or nobody
/// knows how an act of one ended.
pub(super) async fn run_held(tx: &Transaction<'_>, step: TaskId) -> Result<bool, StoreError> {
    exists(tx, RUN_HELD, &[&step.0]).await
}

/// The saved definition a retry of a step uses: the newest task of its replacement chain.
pub(crate) struct Current {
    pub task: TaskId,
    pub n: i32,
    pub title: String,
    /// Why no retry runs it: it was removed, or its kind changed after the work had started.
    pub held: Option<String>,
}

pub(crate) async fn current(tx: &Transaction<'_>, step: TaskId) -> Result<Current, StoreError> {
    let row = tx.query_one(CURRENT, &[&step.0]).await?;
    Ok(Current {
        task: TaskId(row.get(0)),
        n: row.get(1),
        title: row.get(2),
        held: row.get(3),
    })
}

/// What each attempt at the step started from, as the session reads it.
pub(super) async fn evidence(
    tx: &Transaction<'_>,
    goal: GoalId,
    n: i32,
) -> Result<HashMap<i32, String>, StoreError> {
    let rows = query_map(tx, EVIDENCE, &[&goal.0, &n], |row| {
        let mut parts = Vec::new();
        if let Some(version) = row.get::<_, Option<i32>>(1) {
            parts.push(format!("plan version {version}"));
        }
        parts.extend(row.get::<_, Option<String>>(2));
        if let Some(outputs) = row.get::<_, Option<Value>>(3) {
            parts.push(format!("outputs {outputs}"));
        }
        parts.extend(
            row.get::<_, Vec<String>>(4)
                .into_iter()
                .map(|input| format!("input {input}")),
        );
        (row.get(0), parts.join("; "))
    })
    .await?;
    Ok(rows
        .into_iter()
        .filter(|(_, text)| !text.is_empty())
        .collect())
}

/// Refuses a plan whose new steps come after a step that does not exist or after each other in a ring, or whose
/// conditions name a step or a field the plan does not have. `add` is numbered as [`super::plan_change`] will number
/// it, so the caller holds the writers' lock; `dropped` are the tasks the same call removes.
pub(crate) async fn check_plan(
    tx: &Transaction<'_>,
    goal: GoalId,
    add: &[NewTask],
    dropped: &[TaskId],
) -> Result<Result<(), String>, StoreError> {
    let mut steps: BTreeMap<i32, Step> = BTreeMap::new();
    for row in tx.query(PLANNED, &[&goal.0]).await? {
        let removed = dropped.contains(&TaskId(row.get(0)));
        steps.insert(
            row.get(1),
            Step {
                title: row.get(2),
                waits: row.get::<_, &str>(3) == "planned" && !removed,
                needs: row.get::<_, Json<TaskNeeds>>(4).0,
                after: row.get(5),
            },
        );
    }
    let first = steps.keys().next_back().map_or(1, |n| n + 1);
    for (n, task) in (first..).zip(add) {
        steps.insert(
            n,
            Step {
                title: task.title.clone(),
                waits: true,
                needs: task.needs.clone(),
                after: task.after.clone(),
            },
        );
    }
    Ok(check_steps(&steps, first))
}

struct Step {
    title: String,
    /// Planned, so its condition is still to be read.
    waits: bool,
    needs: TaskNeeds,
    after: Vec<i32>,
}

/// The step that stands for step `n`, as `goals.step_current` finds it.
fn newest(steps: &BTreeMap<i32, Step>, mut n: i32) -> i32 {
    while let Some((newer, _)) = steps
        .range(n + 1..)
        .rev()
        .find(|(_, s)| s.needs.replaces == Some(n))
    {
        n = *newer;
    }
    n
}

fn check_steps(steps: &BTreeMap<i32, Step>, first_new: i32) -> Result<(), String> {
    for (n, step) in steps.range(first_new..) {
        for a in &step.after {
            if a == n || !steps.contains_key(a) {
                return Err(format!(
                    "the task '{}' comes after task {a}, which this plan does not have",
                    step.title
                ));
            }
        }
    }
    // A step that waits on a replaced one waits on its replacement, which can close a ring over saved steps.
    let mut open: Vec<i32> = steps
        .iter()
        .filter(|(_, step)| step.waits)
        .map(|(n, _)| *n)
        .collect();
    loop {
        let left: Vec<i32> = open
            .iter()
            .copied()
            .filter(|n| {
                let after = &steps[n].after;
                after.iter().any(|a| open.contains(&newest(steps, *a)))
            })
            .collect();
        if left.len() == open.len() {
            break;
        }
        open = left;
    }
    if let Some(n) = open.iter().find(|n| **n >= first_new) {
        return Err(format!(
            "the task '{}' waits on itself through its after: put the tasks in an order that can start",
            steps[n].title
        ));
    }
    for (n, step) in steps.iter().filter(|(_, step)| step.waits) {
        let Some(when) = &step.needs.run_when else {
            continue;
        };
        if !step.after.contains(&when.task) {
            return Err(format!(
                "run_when of '{}' reads task {}, so name that task in its after",
                step.title, when.task
            ));
        }
        let source = newest(steps, when.task);
        // A saved condition is read again only when this plan changes the step it reads.
        if *n < first_new && source < first_new {
            continue;
        }
        let declared = &steps[&source].needs.outputs;
        let Some(output) = declared.iter().find(|o| o.name == when.field) else {
            return Err(format!(
                "run_when of '{}' reads {}, which task {source} ('{}') does not declare in outputs",
                step.title, when.field, steps[&source].title
            ));
        };
        if let Some(why) = output.refuses(&when.equals) {
            return Err(format!(
                "run_when of '{}' can never hold: {why}",
                step.title
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn outputs() -> Vec<Output> {
        serde_json::from_value(json!([
            {"name": "approved", "type": "boolean"},
            {"name": "count", "type": "integer"},
            {"name": "verdict", "type": "string", "values": ["ship", "hold"]},
        ]))
        .unwrap()
    }

    #[test]
    fn outputs_hold_exactly_the_declared_fields_with_their_types() {
        let good = json!({"approved": false, "count": 3, "verdict": "hold"});
        assert_eq!(
            parse(&outputs(), good.to_string().as_bytes()),
            Ok(good.clone())
        );
        for (field, value, why) in [
            ("approved", json!("false"), "approved must be true or false"),
            ("count", json!(1.5), "count must be a whole number"),
            ("count", json!(null), "count must be a whole number"),
            (
                "verdict",
                json!("later"),
                "verdict must be one of: ship, hold",
            ),
            ("note", json!("x"), "note is not a declared output"),
        ] {
            let mut bad = good.clone();
            bad[field] = value;
            assert_eq!(
                parse(&outputs(), bad.to_string().as_bytes()),
                Err(why.to_owned())
            );
        }
        assert_eq!(
            parse(&outputs(), br#"{"approved": true, "count": 3}"#),
            Err("verdict is missing".to_owned())
        );
        assert!(parse(&outputs(), b"[true]").is_err());
    }

    #[test]
    fn declared_outputs_are_plain_distinct_names() {
        let named = |name: &str| Output {
            name: name.into(),
            kind: OutputType::Boolean,
            values: Vec::new(),
        };
        assert!(check_outputs(&outputs()).is_ok());
        for bad in ["", "Approved", "1st", "a b", "a.b"] {
            assert!(check_outputs(&[named(bad)]).is_err(), "{bad}");
        }
        assert!(check_outputs(&[named("a"), named("a")]).is_err());
        let listed = Output {
            values: vec!["yes".into()],
            ..named("a")
        };
        assert!(check_outputs(&[listed]).is_err());
    }

    fn step(after: &[i32], needs: TaskNeeds) -> Step {
        Step {
            title: "step".into(),
            waits: true,
            needs,
            after: after.to_vec(),
        }
    }

    fn when(field: &str, equals: Value) -> TaskNeeds {
        TaskNeeds {
            run_when: Some(RunWhen {
                task: 1,
                field: field.into(),
                equals,
            }),
            ..TaskNeeds::default()
        }
    }

    #[test]
    fn a_plan_names_only_steps_and_fields_it_has() {
        let declares = TaskNeeds {
            outputs: outputs(),
            ..TaskNeeds::default()
        };
        let plan = |second: Step| {
            check_steps(
                &BTreeMap::from([(1, step(&[], declares.clone())), (2, second)]),
                1,
            )
        };
        assert_eq!(plan(step(&[1], when("approved", json!(true)))), Ok(()));
        for (second, why) in [
            (step(&[7], TaskNeeds::default()), "comes after task 7"),
            (step(&[2], TaskNeeds::default()), "comes after task 2"),
            (step(&[], when("approved", json!(true))), "in its after"),
            (step(&[1], when("signed", json!(true))), "does not declare"),
            (step(&[1], when("approved", json!("yes"))), "can never hold"),
            (
                step(&[1], when("verdict", json!("later"))),
                "can never hold",
            ),
        ] {
            let refused = plan(second).unwrap_err();
            assert!(refused.contains(why), "{refused}");
        }
        let ring = BTreeMap::from([
            (1, step(&[2], TaskNeeds::default())),
            (2, step(&[1], TaskNeeds::default())),
        ]);
        assert!(
            check_steps(&ring, 1)
                .unwrap_err()
                .contains("waits on itself")
        );
        let replaces = TaskNeeds {
            replaces: Some(1),
            ..TaskNeeds::default()
        };
        let mut removed = step(&[], TaskNeeds::default());
        removed.waits = false;
        let ring = BTreeMap::from([
            (1, removed),
            (2, step(&[1], TaskNeeds::default())),
            (3, step(&[2], replaces)),
        ]);
        assert!(
            check_steps(&ring, 3)
                .unwrap_err()
                .contains("waits on itself")
        );
    }

    #[test]
    fn a_replacement_keeps_the_field_a_waiting_step_reads() {
        let mut steps = BTreeMap::from([
            (
                1,
                step(
                    &[],
                    TaskNeeds {
                        outputs: outputs(),
                        ..TaskNeeds::default()
                    },
                ),
            ),
            (2, step(&[1], when("approved", json!(true)))),
        ]);
        let replaces = |outputs| TaskNeeds {
            replaces: Some(1),
            outputs,
            ..TaskNeeds::default()
        };
        steps.insert(3, step(&[], replaces(Vec::new())));
        assert!(
            check_steps(&steps, 3)
                .unwrap_err()
                .contains("does not declare")
        );
        steps.insert(3, step(&[], replaces(outputs())));
        assert_eq!(check_steps(&steps, 3), Ok(()));
    }
}
