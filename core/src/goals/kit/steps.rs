//! Code kit evidence belongs to a single engine run, including on retries.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde_json::Value;

use crate::permissions::redact;

const FEATURE: [&str; 8] = [
    "1 trace",
    "1 architect",
    "1 throughput items",
    "2 scoped edits",
    "2 arena",
    "3 rebase",
    "3 debloat",
    "3 Opening a PR",
];

pub const MISSING_JOURNAL: &str = "missing completed journal";

pub const REASONS: &[&str] = &[
    "missing Steps",
    "empty Steps",
    "missing step action",
    "open or incomplete step",
    "missing step or detail",
    "invalid playbook skip",
    "unfinished playbook step",
    "duplicate step",
    "invalid journal",
    "no successful playbook read",
    "requested skill and step evidence disagree",
    "missing feature steps",
    "the node owns the pull request",
    "missing architect or debloat read",
    "missing completed edit task",
    MISSING_JOURNAL,
];

const MAX_ENTRY_CHARS: usize = 160;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepError {
    pub reason: &'static str,
    pub entry: Option<String>,
}

impl StepError {
    pub fn reason(reason: &'static str) -> Self {
        Self {
            reason,
            entry: None,
        }
    }

    pub fn at(reason: &'static str, entry: &str) -> Self {
        let entry = clean_entry(entry);
        Self {
            reason,
            entry: (!entry.is_empty()).then_some(entry),
        }
    }

    /// Accepts only a known static reason, optionally followed by `: <entry>`.
    pub fn parse(line: &str) -> Option<Self> {
        let line = line.trim();
        if let Some(&reason) = REASONS.iter().find(|&&r| r == line) {
            return Some(Self::reason(reason));
        }
        let &reason = REASONS.iter().find(|&&r| {
            line.strip_prefix(r)
                .is_some_and(|rest| rest.starts_with(": "))
        })?;
        Some(Self::at(reason, &line[reason.len() + 2..]))
    }
}

impl std::fmt::Display for StepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.entry {
            Some(entry) => write!(f, "{}: {entry}", self.reason),
            None => f.write_str(self.reason),
        }
    }
}

/// The entry as one line, masked before it is cut: a cause keeps it.
fn clean_entry(entry: &str) -> String {
    let cleaned: String = redact::stored(entry)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= MAX_ENTRY_CHARS {
        trimmed.to_owned()
    } else {
        let mut out: String = trimmed.chars().take(MAX_ENTRY_CHARS).collect();
        out.push('…');
        out
    }
}

pub(crate) fn lines(body: &str) -> Result<BTreeMap<&str, bool>, StepError> {
    let mut rows = body.lines();
    if rows.next().map(str::trim) != Some("Steps") {
        return Err(StepError::reason("missing Steps"));
    }
    let mut steps = BTreeMap::new();
    for row in rows {
        let row = row.trim();
        if row == "Not taken" || row == "Question" {
            break;
        }
        if row.is_empty() {
            continue;
        }
        let row = row.strip_prefix("- ").unwrap_or(row);
        let (action, rest) = row
            .split_once(' ')
            .ok_or_else(|| StepError::at("missing step action", row))?;
        let (name, detail) = rest
            .split_once(':')
            .ok_or_else(|| StepError::at("open or incomplete step", row))?;
        if !name.split_once(' ').is_some_and(|(n, step)| {
            n.parse::<u32>().is_ok_and(|n| n > 0) && !step.trim().is_empty()
        }) || detail.trim().is_empty()
        {
            return Err(StepError::at("missing step or detail", row));
        }
        let ran = match action {
            "Ran" => true,
            "Skipped" => {
                let sentence = detail.split_once(". ").map_or(detail, |(first, _)| first);
                let reason = sentence
                    .split_once(',')
                    .map_or(sentence, |(first, _)| first)
                    .trim()
                    .trim_end_matches('.');
                let step = name.split_once(' ').unwrap_or_default().1;
                let allowed = match reason {
                    "not named" => crate::skills::GATED.contains(&step),
                    "outward" => {
                        matches!(step, "Opening a PR" | "push" | "pull request" | "comment")
                    }
                    "absent" => {
                        !matches!(
                            step,
                            "architect"
                                | "trace"
                                | "throughput items"
                                | "scoped edits"
                                | "debloat"
                                | "arena"
                                | "Opening a PR"
                        ) && detail
                            .split_once(',')
                            .or_else(|| detail.split_once(". "))
                            .is_some_and(|(_, why)| !why.trim().is_empty())
                    }
                    "for a person" => matches!(
                        step,
                        "which-skill" | "automate-me" | "ketchup-video" | "recall" | "reflect"
                    ),
                    _ => false,
                };
                if !allowed {
                    return Err(StepError::at("invalid playbook skip", row));
                }
                false
            }
            _ => return Err(StepError::at("unfinished playbook step", row)),
        };
        if steps.insert(name, ran).is_some() {
            return Err(StepError::at("duplicate step", row));
        }
    }
    if steps.is_empty() {
        return Err(StepError::reason("empty Steps"));
    }
    Ok(steps)
}

fn read_path(mut path: &str) -> &Path {
    static SELECTOR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^(?:raw|(?:-[0-9]+|[0-9]+(?:-[0-9]*|\+[0-9]+)?)(?:,(?:-[0-9]+|[0-9]+(?:-[0-9]*|\+[0-9]+)?))*)$")
            .expect("read line selectors")
    });
    while let Some((file, suffix)) = path.rsplit_once(':')
        && SELECTOR.is_match(suffix)
    {
        path = file;
    }
    Path::new(path)
}

fn targets<'a>(call: &'a Value, details: &'a Value) -> Vec<&'a Path> {
    if let Some(paths) = details["displayReadTargets"].as_array() {
        // The engine lists failed parts too, even when the overall call succeeded.
        return paths
            .iter()
            .filter_map(Value::as_str)
            .filter(|path| {
                !details["notes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|note| {
                        note.strip_prefix("Could not read ")
                            .and_then(|entry| entry.strip_prefix(*path))
                            .is_some_and(|rest| rest.starts_with(": "))
                    })
            })
            .map(read_path)
            .collect();
    }
    if let Some(path) = details["meta"]["source"]["value"].as_str() {
        return vec![Path::new(path)];
    }
    details["suffixResolution"]["to"]
        .as_str()
        .or_else(|| call["arguments"]["path"].as_str())
        .map(read_path)
        .into_iter()
        .collect()
}

/// Match calls to their returned results after journal rewrites have been applied.
pub fn verify(body: &str, journal: &[String], requested: &[String]) -> Result<(), StepError> {
    let steps = lines(body)?;
    let mut skill_reads = std::collections::BTreeSet::new();
    let mut calls = HashMap::new();
    let mut playbooks = std::collections::BTreeSet::new();
    let mut edit = false;
    for line in journal {
        let entry: Value =
            serde_json::from_str(line).map_err(|_| StepError::reason("invalid journal"))?;
        let message = &entry["message"];
        match message["role"].as_str() {
            Some("assistant") => {
                for call in message["content"].as_array().into_iter().flatten() {
                    if call["type"] == "toolCall"
                        && let Some(id) = call["id"].as_str()
                    {
                        calls.insert(id.to_owned(), call.clone());
                    }
                }
            }
            Some("toolResult") if message["isError"] == false => {
                let Some(call) = message["toolCallId"]
                    .as_str()
                    .and_then(|id| calls.remove(id))
                else {
                    continue;
                };
                match call["name"].as_str() {
                    Some("read") => {
                        for path in targets(&call, &message["details"]) {
                            if path.ends_with("SKILL.md")
                                && let Some(skill) = path.parent().and_then(Path::file_name)
                                && let Some(skill) = skill.to_str()
                            {
                                skill_reads.insert(skill.to_owned());
                            }
                            if path
                                .parent()
                                .is_some_and(|p| p.ends_with("follow-playbook/playbooks"))
                                && let Some(file) = path.file_name().and_then(|s| s.to_str())
                                && let Some(book) = file.strip_suffix(".md")
                                && playbooks.insert(book.to_owned())
                                && book == "feature"
                            {
                                // A task from the preceding investigation cannot prove feature edits.
                                edit = false;
                            }
                        }
                    }
                    Some("task") if !playbooks.is_empty() => {
                        edit |= message["details"]["results"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|result| result["exitCode"] == 0 && result["aborted"] == false);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if playbooks.is_empty() {
        return Err(StepError::reason("no successful playbook read"));
    }
    for (name, ran) in &steps {
        let Some((_, skill)) = name.split_once(' ') else {
            continue;
        };
        if crate::skills::GATED.contains(&skill) {
            let named = requested.iter().any(|s| s == skill);
            if *ran != named || (*ran && !skill_reads.contains(skill)) {
                return Err(StepError::at(
                    "requested skill and step evidence disagree",
                    name,
                ));
            }
        }
    }
    if playbooks.contains("feature") {
        let missing: Vec<&str> = FEATURE
            .iter()
            .copied()
            .filter(|name| !steps.contains_key(*name))
            .collect();
        if !missing.is_empty() {
            return Err(StepError::at("missing feature steps", &missing.join(", ")));
        }
        if steps["3 Opening a PR"] {
            return Err(StepError::at(
                "the node owns the pull request",
                "3 Opening a PR",
            ));
        }
        let missing: Vec<&str> = ["architect", "debloat"]
            .into_iter()
            .filter(|skill| !skill_reads.contains(*skill))
            .collect();
        if !missing.is_empty() {
            return Err(StepError::at(
                "missing architect or debloat read",
                &missing.join(", "),
            ));
        }
    }
    if !edit
        && let Some((name, _)) = steps
            .iter()
            .find(|(name, ran)| **ran && name.ends_with("scoped edits"))
    {
        return Err(StepError::at("missing completed edit task", name));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn feature_evidence_requires_successful_reads_and_a_returned_task_on_this_attempt() {
        let memo = "Steps\n- Ran 1 trace: inspected callers\n- Ran 1 architect: read skill\n\
            - Ran 1 throughput items: one edit\n- Ran 2 scoped edits: task changed parser\n\
            - Skipped 2 arena: not named.\n- Skipped 3 rebase: absent, one commit\n\
            - Ran 3 debloat: read skill\n- Skipped 3 Opening a PR: outward.";
        let mut journal = Vec::new();
        for (id, name, path) in [
            ("a", "read", "follow-playbook/playbooks/feature.md"),
            ("b", "read", "architect/SKILL.md"),
            ("c", "task", ""),
            ("d", "read", "debloat/SKILL.md"),
        ] {
            journal.push(
                json!({"message":{"role":"assistant","content":[
                    {"type":"toolCall","id":id,"name":name,"arguments":{"path":path}}
                ]}})
                .to_string(),
            );
            journal.push(
                json!({"message":{"role":"toolResult","toolCallId":id,"isError":false,
                "details":{"results":[{"exitCode":0,"aborted":false}]}}})
                .to_string(),
            );
        }
        let verify = |body: &str, lines: &[String]| super::verify(body, lines, &[]);
        assert_eq!(verify(memo, &journal), Ok(()));
        let explained = memo.replace("outward.", "outward. The runner pushes and opens the PR.");
        assert_eq!(verify(&explained, &journal), Ok(()));
        for reason in ["outwardly", "outward.extra", "small diff", "blocked"] {
            assert!(verify(&explained.replace("outward", reason), &journal).is_err());
        }
        assert!(
            verify(
                &explained.replace(
                    "Ran 3 debloat: read skill",
                    "Skipped 3 debloat: outward. Small diff"
                ),
                &journal
            )
            .is_err()
        );
        let mut choosing = journal.clone();
        choosing.insert(
            0,
            journal[0]
                .replace("feature.md", "investigation.md")
                .replace("\"a\"", "\"choose\""),
        );
        choosing.insert(1, journal[1].replace("\"a\"", "\"choose\""));
        let trace = "Steps\n- Ran 1 trace: inspected callers";
        assert_eq!(verify(memo, &choosing), Ok(()));
        assert!(verify(trace, &choosing).is_err());
        let mut joint = journal.clone();
        let mut paths: Value = serde_json::from_str(&joint[1]).unwrap();
        paths["message"]["details"]["displayReadTargets"] = json!([
            "follow-playbook/playbooks/investigation.md",
            "follow-playbook/playbooks/feature.md"
        ]);
        joint[1] = paths.to_string();
        assert!(verify(trace, &joint).is_err());
        assert_eq!(verify(memo, &joint), Ok(()));
        let requested = ["arena".to_owned()];
        assert!(super::verify(memo, &journal, &requested).is_err());
        let ran = memo.replace(
            "Skipped 2 arena: not named.",
            "Ran 2 arena: read skill and compared candidates.",
        );
        assert!(super::verify(&ran, &journal, &requested).is_err());
        let mut with_arena = journal.clone();
        with_arena.push(
            journal[2]
                .replace("architect/", "arena/")
                .replace("\"b\"", "\"arena-id\""),
        );
        with_arena.push(journal[3].replace("\"b\"", "\"arena-id\""));
        assert_eq!(super::verify(&ran, &with_arena, &requested), Ok(()));
        assert!(verify(&ran, &with_arena).is_err());
        let mut ranged = journal.clone();
        ranged[0] = ranged[0].replace("feature.md", "feature.md:raw:1-6");
        ranged[2] = ranged[2].replace("SKILL.md", "SKILL.md:1-200");
        ranged[6] = ranged[6].replace("SKILL.md", "SKILL.md:raw");
        assert_eq!(verify(memo, &ranged), Ok(()));
        let mut multiple = journal.clone();
        multiple[2] = multiple[2].replace("architect/SKILL.md", "architect/SKILL.md;other.md");
        let mut returned: Value = serde_json::from_str(&multiple[3]).unwrap();
        returned["message"]["details"] = json!({
            "displayReadTargets": ["architect/SKILL.md", "other.md"],
            "notes": ["Note: interpreted as 2 paths: architect/SKILL.md, other.md"]
        });
        multiple[3] = returned.to_string();
        assert_eq!(verify(memo, &multiple), Ok(()));
        returned["message"]["details"]["notes"]
            .as_array_mut()
            .unwrap()
            .push(json!("Could not read architect/SKILL.md: missing"));
        multiple[3] = returned.to_string();
        assert!(verify(memo, &multiple).is_err());
        for i in 0..journal.len() {
            let mut incomplete = journal.clone();
            incomplete.remove(i);
            assert!(verify(memo, &incomplete).is_err(), "missing entry {i}");
        }
        assert!(verify("", &journal).is_err());
        assert!(
            verify(
                &memo.replace("- Ran 1 trace: inspected callers", ""),
                &journal
            )
            .is_err()
        );
        journal[5] = journal[5].replace("\"exitCode\":0", "\"exitCode\":1");
        assert!(verify(memo, &journal).is_err());
    }

    #[test]
    fn step_errors_name_the_failing_entry_and_parse_only_known_reasons() {
        let err = lines("Steps\n- Ran debloat: removed unused helper").unwrap_err();
        assert_eq!(err.reason, "missing step or detail");
        assert_eq!(
            err.entry.as_deref(),
            Some("Ran debloat: removed unused helper")
        );
        assert_eq!(
            err.to_string(),
            "missing step or detail: Ran debloat: removed unused helper"
        );
        assert_eq!(StepError::parse(&err.to_string()), Some(err));
        assert_eq!(
            StepError::parse("missing Steps"),
            Some(StepError::reason("missing Steps"))
        );
        assert_eq!(StepError::parse("arbitrary crash: boom"), None);
        let long = format!("missing step or detail: {}\nnext\0line", "x".repeat(200));
        let parsed = StepError::parse(&long).unwrap();
        let entry = parsed.entry.unwrap();
        assert!(entry.ends_with('…'));
        assert!(!entry.contains('\n') && !entry.contains('\0'));
        let secret = format!("ghp_{}", "a1B2c3".repeat(6));
        let cut = StepError::at(
            "missing step or detail",
            &format!("{} {secret}", ".".repeat(148)),
        );
        assert!(!cut.to_string().contains("a1B2"), "{cut}");
    }
}
