//! The memo a run of another kind than code leaves as RESULT.md: header lines `key: value` up to the first blank
//! line, then free text. It is the run's own account of how it ended, which the core's check reads and its report
//! quotes. `result`, `stands` and `next` are required: a result that does not say where the work stands and what is
//! next gives the goal session nothing to plan from, so it is read as no result.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Memo {
    pub result: Outcome,
    pub title: String,
    /// What stands after the run, in a sentence.
    pub stands: String,
    /// What should happen next.
    pub next: String,
    /// The names of the files the run says it produced.
    pub artifacts: Vec<String>,
    pub body: String,
}

impl Memo {
    /// None when the text has no header, its `result` is missing or neither `done` nor `blocked`, or its `stands` or
    /// `next` is missing or empty: a memo the core cannot read judges nothing, and one without where the work stands
    /// and what is next gives the goal session nothing to plan from.
    pub fn parse(text: &str) -> Option<Memo> {
        let (header, body) = match text.split_once("\n\n") {
            Some((header, body)) => (header, body),
            None => (text, ""),
        };
        let mut memo = Memo {
            result: Outcome::Done,
            title: String::new(),
            stands: String::new(),
            next: String::new(),
            artifacts: Vec::new(),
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
                "title" => memo.title = value.to_owned(),
                "stands" => memo.stands = value.to_owned(),
                "next" => memo.next = value.to_owned(),
                "artifacts" => {
                    memo.artifacts = value
                        .split(',')
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                        .collect();
                }
                _ => {}
            }
        }
        memo.result = result?;
        if memo.stands.is_empty() || memo.next.is_empty() {
            return None;
        }
        Some(memo)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_memo_reads_every_key_and_the_body() {
        let text = "result: done\ntitle: Flights\nstands: Three options found.\nnext: Pick one.\n\
                    artifacts: flights.md, , prices.csv\nunknown: ignored\n\nThe cheapest leaves at 7.\n\nSee the file.\n";
        let memo = Memo::parse(text).unwrap();
        assert_eq!(
            memo,
            Memo {
                result: Outcome::Done,
                title: "Flights".into(),
                stands: "Three options found.".into(),
                next: "Pick one.".into(),
                artifacts: vec!["flights.md".into(), "prices.csv".into()],
                body: "The cheapest leaves at 7.\n\nSee the file.".into(),
            }
        );
    }

    #[test]
    fn a_blocked_memo_has_its_keys_empty_when_absent() {
        let memo = Memo::parse(
            "result: blocked\nstands: Nothing read.\nnext: Grant access.\n\nNo access to the site.",
        )
        .unwrap();
        assert_eq!(memo.result, Outcome::Blocked);
        assert_eq!(memo.title, "");
        assert!(memo.artifacts.is_empty());
        assert_eq!(memo.body, "No access to the site.");
    }

    #[test]
    fn a_memo_with_no_result_line_or_a_bad_one_does_not_parse() {
        assert_eq!(Memo::parse("title: Flights\n\nbody"), None);
        assert_eq!(Memo::parse("just words"), None);
        assert_eq!(Memo::parse("result: maybe\n\nbody"), None);
        assert_eq!(Memo::parse("result: done\nnext: Pick one.\n\nbody"), None);
        assert_eq!(
            Memo::parse("result: done\nstands: Three options found.\n\nbody"),
            None
        );
    }
}
