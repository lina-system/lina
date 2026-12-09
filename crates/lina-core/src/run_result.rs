//! The run result a run of another kind than code leaves as RESULT.md: header lines `key: value` up to the first blank
//! line, then free text. It is the run's own account of how it ended, which the core's check reads and its report
//! quotes. `result`, `stands` and `next` are required: a result that does not say where the work stands and what is
//! next gives the goal session nothing to plan from, so it is read as no result.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunResult {
    pub result: Outcome,
    pub title: String,
    /// What stands after the run, in a sentence.
    pub stands: String,
    /// What should happen next.
    pub next: String,
    /// The names of the files the run says it produced. RESULT.md is never one: it is the run's report to the core, not
    /// a file for the person, so a run that names it is read as if it had not.
    pub artifacts: Vec<String>,
    /// What a blocked run lacked on its machine, such as `web`; empty when it does not say.
    pub needs: String,
    pub body: String,
}

impl RunResult {
    /// None when the text has no header, its `result` is missing or neither `done` nor `blocked`, or its `stands` or
    /// `next` is missing or empty: a run result the core cannot read verifies nothing, and one without where the work
    /// stands and what is next gives the goal session nothing to plan from.
    pub fn parse(text: &str) -> Option<RunResult> {
        let (header, body) = match text.split_once("\n\n") {
            Some((header, body)) => (header, body),
            None => (text, ""),
        };
        let mut run_result = RunResult {
            result: Outcome::Done,
            title: String::new(),
            stands: String::new(),
            next: String::new(),
            artifacts: Vec::new(),
            needs: String::new(),
            body: body.trim().to_owned(),
        };
        let mut result = None;
        for line in header.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "result" => {
                    result = match value {
                        "done" => Some(Outcome::Done),
                        "blocked" => Some(Outcome::Blocked),
                        _ => return None,
                    }
                }
                "title" => run_result.title = value.to_owned(),
                "stands" => run_result.stands = value.to_owned(),
                "next" => run_result.next = value.to_owned(),
                "needs" => run_result.needs = value.to_owned(),
                "artifacts" => {
                    run_result.artifacts = value
                        .split(',')
                        .map(str::trim)
                        .filter(|name| !name.is_empty() && !is_result_file(name))
                        .map(str::to_owned)
                        .collect();
                }
                _ => {}
            }
        }
        run_result.result = result?;
        if run_result.stands.is_empty() || run_result.next.is_empty() {
            return None;
        }
        Some(run_result)
    }
}

/// Whether `name` is RESULT.md at the top of the run's folder, however it is spelled (`./RESULT.md`).
fn is_result_file(name: &str) -> bool {
    name.split('/')
        .filter(|part| !matches!(*part, "" | "."))
        .eq(["RESULT.md"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_run_result_reads_every_key_and_the_body() {
        let text = "result: done\ntitle: Flights\nstands: Three options found.\nnext: Pick one.\n\
                    artifacts: flights.md, , prices.csv\nunknown: ignored\n\nThe cheapest leaves at 7.\n\nSee the file.\n";
        let run_result = RunResult::parse(text).unwrap();
        assert_eq!(
            run_result,
            RunResult {
                result: Outcome::Done,
                title: "Flights".into(),
                stands: "Three options found.".into(),
                next: "Pick one.".into(),
                artifacts: vec!["flights.md".into(), "prices.csv".into()],
                needs: String::new(),
                body: "The cheapest leaves at 7.\n\nSee the file.".into(),
            }
        );
    }

    #[test]
    fn a_run_result_that_names_itself_as_an_artifact_names_no_such_artifact() {
        let run_result = RunResult::parse(
            "result: done\nstands: Written.\nnext: Read.\nartifacts: RESULT.md, ./RESULT.md, notes.md, docs/RESULT.md\n\nbody",
        )
        .unwrap();
        assert_eq!(run_result.artifacts, ["notes.md", "docs/RESULT.md"]);
    }

    #[test]
    fn a_blocked_run_result_has_its_keys_empty_when_absent() {
        let run_result = RunResult::parse(
            "result: blocked\nstands: Nothing read.\nnext: Grant access.\n\nNo access to the site.",
        )
        .unwrap();
        assert_eq!(run_result.result, Outcome::Blocked);
        assert_eq!(run_result.title, "");
        assert!(run_result.artifacts.is_empty());
        assert_eq!(run_result.body, "No access to the site.");
    }

    #[test]
    fn a_run_result_with_no_result_line_or_a_bad_one_does_not_parse() {
        assert_eq!(RunResult::parse("title: Flights\n\nbody"), None);
        assert_eq!(RunResult::parse("just words"), None);
        assert_eq!(RunResult::parse("result: maybe\n\nbody"), None);
        assert_eq!(
            RunResult::parse("result: done\nnext: Pick one.\n\nbody"),
            None
        );
        assert_eq!(
            RunResult::parse("result: done\nstands: Three options found.\n\nbody"),
            None
        );
    }
}
