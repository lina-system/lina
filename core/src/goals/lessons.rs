//! Versioned rated lessons carried from completed goals into later related runs (lina#2001).

use uuid::Uuid;

use super::{GoalId, RunId, TaskId, exec, lock};
use crate::store::{StoreError, Transaction};
use crate::text::one_line;

const HEADING: &str = "Lessons from earlier runs:";
const LESSONS_LIMIT: i64 = 20;
const LESSONS_CAP: usize = 2_000;

const INSERT_LESSON: &str =
    "INSERT INTO goals.lessons (lesson_id, version, agent, goal_id, scope, text, outcome)
    VALUES ($1, $2, $3, $4, $5, $6, $7)
    RETURNING lesson_id, version, agent, goal_id, scope, text, outcome";
const LATEST_BY_ID: &str = "SELECT lesson_id, version, agent, goal_id, scope, text, outcome
    FROM goals.lessons
    WHERE lesson_id = $1 AND agent = $2
    ORDER BY version DESC
    LIMIT 1";
const GOAL_META: &str = "SELECT agent, area FROM goals.goals WHERE goal_id = $1";
const GOAL_REPOS: &str = "SELECT DISTINCT btrim(repo)
    FROM goals.tasks
    WHERE goal_id = $1 AND state <> 'dropped' AND repo IS NOT NULL AND btrim(repo) <> ''
    ORDER BY 1";
const RETRO_EXISTS: &str = "SELECT EXISTS (
    SELECT 1 FROM goals.lessons WHERE goal_id = $1 AND scope = $2 AND text = $3)";
const TASK_SCOPE: &str = "SELECT g.agent, g.goal_id, g.area, t.repo, t.kind
    FROM goals.tasks t
    JOIN goals.goals g USING (goal_id)
    WHERE t.task_id = $1";
const ACTIVE_FOR_RUN: &str = "WITH latest AS (
        SELECT DISTINCT ON (lesson_id)
            lesson_id, version, agent, goal_id, scope, text, outcome, created_at
        FROM goals.lessons
        WHERE agent = $1
        ORDER BY lesson_id, version DESC
    )
    SELECT lesson_id, version, agent, goal_id, scope, text, outcome
    FROM latest
    WHERE scope = ANY($2)
      AND outcome IN ('helpful', 'untested')
    ORDER BY (outcome = 'helpful') DESC, created_at DESC, lesson_id
    LIMIT $3";
const RECORD_RUN: &str = "INSERT INTO goals.run_lessons (run_id, lesson_id, version)
    SELECT $1, l.lesson_id, l.version
    FROM unnest($2::uuid[], $3::integer[]) AS l(lesson_id, version)
    ON CONFLICT (run_id, lesson_id, version) DO NOTHING";
const RECEIVED_BY_RUN: &str = "SELECT lesson_id, version
    FROM goals.run_lessons
    WHERE run_id = $1
    ORDER BY received_at, lesson_id, version";

str_enum!(pub enum Outcome [Clone, Copy, Debug, PartialEq, Eq] {
    Helpful => "helpful",
    Unhelpful => "unhelpful",
    Untested => "untested",
});

impl Outcome {
    fn from_db(value: &str) -> Self {
        match value {
            "helpful" => Self::Helpful,
            "unhelpful" => Self::Unhelpful,
            _ => Self::Untested,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lesson {
    pub id: Uuid,
    pub version: i32,
    pub agent: String,
    pub goal: Option<GoalId>,
    pub scope: String,
    pub text: String,
    pub outcome: Outcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LessonReceipt {
    pub lesson_id: Uuid,
    pub version: i32,
}

fn from_row(row: &tokio_postgres::Row) -> Lesson {
    Lesson {
        id: row.get(0),
        version: row.get(1),
        agent: row.get(2),
        goal: row.get::<_, Option<Uuid>>(3).map(GoalId),
        scope: row.get(4),
        text: row.get(5),
        outcome: Outcome::from_db(row.get(6)),
    }
}

/// Records version 1 of a lesson with its scope and initial outcome.
pub async fn record(
    tx: &Transaction<'_>,
    agent: &str,
    goal: Option<GoalId>,
    scope: &str,
    text: &str,
    outcome: Outcome,
) -> Result<Lesson, StoreError> {
    lock(tx).await?;
    let row = tx
        .query_one(
            INSERT_LESSON,
            &[
                &Uuid::new_v4(),
                &1_i32,
                &agent.trim(),
                &goal.map(|g| g.0),
                &scope.trim(),
                &text.trim(),
                &outcome.as_str(),
            ],
        )
        .await?;
    Ok(from_row(&row))
}

/// Appends a new version of `lesson_id` with `outcome`, preserving prior versions for run receipts.
pub async fn rate(
    tx: &Transaction<'_>,
    agent: &str,
    lesson_id: Uuid,
    outcome: Outcome,
) -> Result<Option<Lesson>, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(LATEST_BY_ID, &[&lesson_id, &agent]).await? else {
        return Ok(None);
    };
    let prev = from_row(&row);
    if prev.outcome == outcome {
        return Ok(Some(prev));
    }
    let next = tx
        .query_one(
            INSERT_LESSON,
            &[
                &prev.id,
                &(prev.version + 1),
                &prev.agent,
                &prev.goal.map(|g| g.0),
                &prev.scope,
                &prev.text,
                &outcome.as_str(),
            ],
        )
        .await?;
    Ok(Some(from_row(&next)))
}

/// Captures `worked` and `failed` retro lines as `untested` lessons scoped to the goal's area,
/// sole task repository, or owning agent.
pub(crate) async fn record_from_retro(
    tx: &Transaction<'_>,
    goal: GoalId,
    worked: &[String],
    failed: &[String],
) -> Result<Vec<Lesson>, StoreError> {
    let entries: Vec<String> = worked
        .iter()
        .filter_map(|line| format_retro_entry("Worked", line))
        .chain(
            failed
                .iter()
                .filter_map(|line| format_retro_entry("Avoid", line)),
        )
        .collect();
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let Some(meta) = tx.query_opt(GOAL_META, &[&goal.0]).await? else {
        return Ok(Vec::new());
    };
    let agent: String = meta.get(0);
    let area: Option<String> = meta.get(1);
    let scope = match area.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
        Some(a) => format!("area:{a}"),
        None => {
            let repos: Vec<String> = tx
                .query(GOAL_REPOS, &[&goal.0])
                .await?
                .into_iter()
                .map(|r| r.get(0))
                .collect();
            if repos.len() == 1 {
                format!("repo:{}", repos[0])
            } else {
                format!("agent:{agent}")
            }
        }
    };
    let mut created = Vec::new();
    for text in entries {
        let exists: bool = tx
            .query_one(RETRO_EXISTS, &[&goal.0, &scope, &text])
            .await?
            .get(0);
        if exists {
            continue;
        }
        let row = tx
            .query_one(
                INSERT_LESSON,
                &[
                    &Uuid::new_v4(),
                    &1_i32,
                    &agent,
                    &goal.0,
                    &scope,
                    &text,
                    &Outcome::Untested.as_str(),
                ],
            )
            .await?;
        created.push(from_row(&row));
    }
    Ok(created)
}

fn format_retro_entry(label: &str, line: &str) -> Option<String> {
    let trimmed = line.trim();
    (!trimmed.is_empty()).then(|| format!("{label}: {trimmed}"))
}

/// Returns the rendered brief section and receipts for `helpful` or `untested` lessons matching `task`.
pub async fn for_run(
    tx: &Transaction<'_>,
    task: TaskId,
) -> Result<(String, Vec<LessonReceipt>), StoreError> {
    let Some(row) = tx.query_opt(TASK_SCOPE, &[&task.0]).await? else {
        return Ok((String::new(), Vec::new()));
    };
    let agent: String = row.get(0);
    let goal_id: Uuid = row.get(1);
    let area: Option<String> = row.get(2);
    let repo: Option<String> = row.get(3);
    let kind: String = row.get(4);
    let mut scopes = vec![
        format!("goal:{goal_id}"),
        format!("agent:{agent}"),
        format!("kind:{kind}"),
    ];
    if let Some(a) = area.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
        scopes.push(format!("area:{a}"));
    }
    if let Some(r) = repo.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        scopes.push(format!("repo:{r}"));
    }
    let lessons: Vec<Lesson> = tx
        .query(ACTIVE_FOR_RUN, &[&agent, &scopes, &LESSONS_LIMIT])
        .await?
        .iter()
        .map(from_row)
        .collect();
    Ok(render_section(&lessons))
}

/// Records the exact lesson versions delivered to `run`.
pub async fn record_run(
    tx: &Transaction<'_>,
    run: RunId,
    receipts: &[LessonReceipt],
) -> Result<(), StoreError> {
    if receipts.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = receipts.iter().map(|r| r.lesson_id).collect();
    let versions: Vec<i32> = receipts.iter().map(|r| r.version).collect();
    exec(tx, RECORD_RUN, &[&run.0, &ids, &versions]).await
}

/// Lists the lesson versions recorded for `run`.
pub async fn received_by_run(
    tx: &Transaction<'_>,
    run: RunId,
) -> Result<Vec<LessonReceipt>, StoreError> {
    Ok(tx
        .query(RECEIVED_BY_RUN, &[&run.0])
        .await?
        .into_iter()
        .map(|row| LessonReceipt {
            lesson_id: row.get(0),
            version: row.get(1),
        })
        .collect())
}

fn render_section(lessons: &[Lesson]) -> (String, Vec<LessonReceipt>) {
    let mut out = String::from(HEADING);
    let mut receipts = Vec::new();
    for lesson in lessons {
        let line = format!(
            "\n- {} ({})",
            one_line(&lesson.text),
            lesson.outcome.as_str()
        );
        if out.len() + line.len() > LESSONS_CAP {
            break;
        }
        out.push_str(&line);
        receipts.push(LessonReceipt {
            lesson_id: lesson.id,
            version: lesson.version,
        });
    }
    if receipts.is_empty() {
        return (String::new(), Vec::new());
    }
    (out, receipts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: u128, version: i32, text: String, outcome: Outcome) -> Lesson {
        Lesson {
            id: Uuid::from_u128(id),
            version,
            agent: "alpha".into(),
            goal: None,
            scope: "area:album".into(),
            text,
            outcome,
        }
    }

    #[test]
    fn render_section_records_only_lessons_that_fit_the_cap() {
        let first = sample(1, 2, "Keep checks focused".into(), Outcome::Helpful);
        let huge = sample(2, 1, "x".repeat(LESSONS_CAP), Outcome::Untested);
        let (text, receipts) = render_section(&[first.clone(), huge]);
        assert_eq!(
            text,
            "Lessons from earlier runs:\n- Keep checks focused (helpful)"
        );
        assert_eq!(
            receipts,
            vec![LessonReceipt {
                lesson_id: first.id,
                version: 2
            }]
        );
    }

    #[test]
    fn render_section_returns_empty_when_first_lesson_exceeds_cap() {
        let huge = sample(3, 1, "y".repeat(LESSONS_CAP), Outcome::Helpful);
        let (text, receipts) = render_section(&[huge]);
        assert!(text.is_empty());
        assert!(receipts.is_empty());
    }
}
