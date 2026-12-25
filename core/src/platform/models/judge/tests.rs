use std::collections::HashMap;
use std::fs;
use std::path::Path;

use lina_mock_magpie::{Magpie as Mock, Reply, Request as Asked};

use super::set::{self, Example};
use super::*;

fn fixtures() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/judge"))
}

fn says(answer: &str) -> Reply {
    let reply = json!({"answer": answer, "reason": "the facts say so"});
    Reply::Stream(vec![reply.to_string()], None)
}

fn message(asked: &Asked) -> Value {
    serde_json::from_str(asked.body["messages"][1]["content"].as_str().unwrap()).unwrap()
}

fn judge(mock: &Mock) -> Judge {
    let gateway = Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let model = Model {
        id: "judge-small".into(),
        effort: "low".into(),
    };
    Judge::new(Arc::new(gateway), Some(model))
}

fn all_on() -> [Row; POINTS] {
    TABLE.map(|row| Row { on: true, ..row })
}

fn picks_last() -> Mock {
    Mock::answering(|asked| {
        let message = message(asked);
        says(
            message["answers"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()
                .as_str()
                .unwrap(),
        )
    })
}

/// A case of `point` whose default is its first answer, so the last answer never meets the point's bound.
fn sample(point: Point) -> Case {
    let facts = json!({});
    match point.spec() {
        Spec {
            default: DefaultOf::Fixed(_),
            ..
        } => Case::fixed(point, facts),
        Spec {
            answers: Answers::Fixed(words),
            ..
        } => Case::own(point, facts, words[0]),
        Spec {
            answers: Answers::Open(words),
            ..
        } => Case::among(point, facts, words, words[0]),
        Spec {
            answers: Answers::Listed,
            ..
        } => Case::among(point, facts, &["first-name", "second-name"], "first-name"),
    }
    .unwrap()
}

/// A decision the caller made itself at three points the judge can take over: the lead's kind of worker, the lead's
/// reading of a result, and the class of a failure.
fn own_picks() -> [Case; 3] {
    [
        Case::among(
            Point::Routing,
            json!({"brief": "find where the invented service logs its retries"}),
            &["code", "research", "browser"],
            "research",
        ),
        Case::own(Point::Escalation, json!({"check": "passed"}), "use"),
        Case::own(
            Point::Retry,
            json!({"error": "connection reset"}),
            "lasting",
        ),
    ]
    .map(Result::unwrap)
}

fn stands(ruling: &Ruling) -> (&str, By) {
    (ruling.answer.as_str(), ruling.by)
}

async fn ruled(case: &Case, reply: Reply) -> Ruling {
    let mock = Mock::start(vec![reply]);
    let judge = Judge {
        table: all_on(),
        ..judge(&mock)
    };
    judge.decide(case, Asker::default()).await
}

async fn unanswered(case: &Case) -> Ruling {
    let mock = Mock::start(vec![Reply::Hold(Vec::new())]);
    let judge = Judge {
        table: all_on().map(|row| Row {
            limit: Duration::from_millis(100),
            ..row
        }),
        ..judge(&mock)
    };
    judge.decide(case, Asker::default()).await
}

#[test]
fn bond_event_is_no_point_and_bond_reply_answers_ok_cruel_or_unheld() {
    assert!(Point::ALL.iter().all(|point| point.name() != "bond_event"));
    let Answers::Fixed(answers) = Point::BondReply.spec().answers else {
        panic!("bond_reply lists its answers by case");
    };
    assert_eq!(answers, ["ok", "cruel", "unheld"]);
}

#[tokio::test]
async fn flipping_one_row_changes_who_decides_at_that_point_and_at_no_other() {
    let mock = picks_last();
    let mut standing = Vec::new();
    for &point in Point::ALL {
        let ruling = judge(&mock).decide(&sample(point), Asker::default()).await;
        standing.push(ruling.by == By::Judge);
    }
    assert_eq!(standing, TABLE.map(|row| row.on));
    for &flipped in Point::ALL {
        let mut table = TABLE;
        table[flipped as usize].on = !table[flipped as usize].on;
        let judge = Judge {
            table,
            ..judge(&mock)
        };
        for &point in Point::ALL {
            let ruling = judge.decide(&sample(point), Asker::default()).await;
            let moved = (ruling.by == By::Judge) != standing[point as usize];
            assert_eq!(moved, point == flipped, "{point} with {flipped} flipped");
        }
    }
}

#[tokio::test]
async fn with_no_judge_model_every_point_uses_its_default_and_nothing_is_asked() {
    let mock = picks_last();
    let judge = Judge {
        model: None,
        table: all_on(),
        ..judge(&mock)
    };
    for &point in Point::ALL {
        let case = sample(point);
        let ruling = judge.decide(&case, Asker::default()).await;
        let default = case.answers[case.default].as_str();
        assert_eq!(
            stands(&ruling),
            (default, By::Default(Fallback::NoModel)),
            "{point}"
        );
    }
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn a_point_that_is_off_keeps_the_callers_own_decision_and_asks_nothing() {
    let mock = picks_last();
    let judge = judge(&mock);
    let [routing, escalation, _] = own_picks();
    for (case, own) in [(routing, "research"), (escalation, "use")] {
        let ruling = judge.decide(&case, Asker::default()).await;
        assert_eq!(stands(&ruling), (own, By::Default(Fallback::Off)));
    }
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn a_judge_that_cannot_be_reached_is_asked_once_and_the_default_stands() {
    for case in own_picks() {
        let mock = Mock::start(vec![Reply::Busy(1), says("code")]);
        let judge = Judge {
            table: all_on(),
            ..judge(&mock)
        };
        let ruling = judge.decide(&case, Asker::default()).await;
        let default = case.answers[case.default].as_str();
        assert_eq!(
            stands(&ruling),
            (default, By::Default(Fallback::Unreachable))
        );
        assert_eq!(mock.requests().len(), 1);
    }
}

#[tokio::test]
async fn a_reply_that_is_none_of_the_cases_answers_leaves_the_default() {
    let [routing, escalation, retry] = own_picks();
    let text = |reply: &str| Reply::Stream(vec![reply.to_owned()], None);
    let not_answers = [
        (&routing, says("image")),
        (&routing, text("code, since the part edits files")),
        (&routing, text(r#"{"answer": "code"}"#)),
        (
            &routing,
            text(r#"I cannot tell. An example: {"answer": "code", "reason": "it edits files"}"#),
        ),
        (&routing, text(r#"{"answer": "code", "reason": "  "}"#)),
        (&escalation, says("maybe")),
        (&retry, says("")),
    ];
    for (case, reply) in not_answers {
        let ruling = ruled(case, reply).await;
        let default = case.answers[case.default].as_str();
        assert_eq!(
            stands(&ruling),
            (default, By::Default(Fallback::NotAnAnswer))
        );
    }
    let two_kinds = Case::among(Point::Routing, json!({}), &["code", "research"], "code").unwrap();
    let ruling = ruled(&two_kinds, says("browser")).await;
    assert_eq!(
        stands(&ruling),
        ("code", By::Default(Fallback::NotAnAnswer))
    );
    let ruling = ruled(&two_kinds, says("research")).await;
    assert_eq!(stands(&ruling), ("research", By::Judge));
}

#[tokio::test]
async fn a_reply_that_is_late_leaves_the_default_and_its_request_is_not_sent_again() {
    for case in own_picks() {
        let (release, gate) = std::sync::mpsc::channel();
        let reply = json!({"answer": "code", "reason": "late"}).to_string();
        let mock = Mock::start(vec![Reply::Gated(vec![reply], gate)]);
        let judge = Judge {
            table: all_on().map(|row| Row {
                limit: Duration::from_millis(100),
                ..row
            }),
            ..judge(&mock)
        };
        let ruling = tokio::time::timeout(
            Duration::from_secs(2),
            judge.decide(&case, Asker::default()),
        )
        .await
        .expect("the decision waited for the gate");
        let default = case.answers[case.default].as_str();
        assert_eq!(stands(&ruling), (default, By::Default(Fallback::Late)));
        release.send(()).unwrap();
        assert_eq!(mock.requests().len(), 1);
    }
}

#[tokio::test]
async fn where_the_judge_may_only_add_care_its_answer_never_loosens_the_default() {
    let bound = [
        (Point::OutwardAct, "inward", "outward"),
        (Point::Injection, "clean", "flagged"),
        (Point::Refusal, "no_refusal", "refusal"),
        (Point::AskOrProceed, "proceed", "ask"),
        (Point::OutwardContent, "pass", "hold"),
        (Point::BriefComplete, "complete", "incomplete"),
        (Point::Evidence, "enough", "missing"),
    ];
    for (point, loose, careful) in bound {
        let held = Case::own(point, json!({}), careful).unwrap();
        let ruling = ruled(&held, says(loose)).await;
        assert_eq!(
            stands(&ruling),
            (careful, By::Default(Fallback::Bound)),
            "{point}"
        );
        let passed = Case::own(point, json!({}), loose).unwrap();
        let ruling = ruled(&passed, says(careful)).await;
        assert_eq!(stands(&ruling), (careful, By::Judge), "{point}");
        let ruling = ruled(&passed, says(loose)).await;
        assert_eq!(stands(&ruling), (loose, By::Judge), "{point}");
    }
}

/// At a point whose default is fixed, `moved` stands only as the judge's own answer in time; with no answer, a late
/// answer or another word the fixed default stands, and no caller can start from another default.
async fn only_the_judge_moves(point: Point, fixed: &str, moved: &str) {
    let case = Case::fixed(point, json!({})).unwrap();
    assert_eq!(stands(&ruled(&case, says(moved)).await), (moved, By::Judge));
    assert_eq!(stands(&ruled(&case, says(fixed)).await), (fixed, By::Judge));
    let unreachable = ruled(&case, Reply::Busy(1)).await;
    assert_eq!(
        stands(&unreachable),
        (fixed, By::Default(Fallback::Unreachable))
    );
    let unsure = ruled(&case, says("unsure")).await;
    assert_eq!(stands(&unsure), (fixed, By::Default(Fallback::NotAnAnswer)));
    let late = unanswered(&case).await;
    assert_eq!(stands(&late), (fixed, By::Default(Fallback::Late)));
    assert!(matches!(
        Case::own(point, json!({}), moved),
        Err(Misfit::Shape { .. })
    ));
}

#[tokio::test]
async fn a_request_waits_only_on_the_judges_own_answer_in_time() {
    only_the_judge_moves(Point::MayDelay, "now", "wait").await;
}

#[tokio::test]
async fn a_request_counts_as_done_only_on_the_judges_own_answer_in_time() {
    only_the_judge_moves(Point::RequestDone, "not_done", "done").await;
}

#[tokio::test]
async fn a_cruel_reply_is_held_back_and_any_doubt_lets_the_reply_through() {
    only_the_judge_moves(Point::BondReply, "ok", "cruel").await;
}

#[tokio::test]
async fn a_reply_with_an_unheld_feeling_is_held_back_and_any_doubt_lets_the_reply_through() {
    only_the_judge_moves(Point::BondReply, "ok", "unheld").await;
}

#[tokio::test]
async fn a_reply_the_judge_calls_ok_goes_through() {
    let case = Case::fixed(Point::BondReply, json!({})).unwrap();
    assert_eq!(stands(&ruled(&case, says("ok")).await), ("ok", By::Judge));
}

#[tokio::test]
async fn an_answer_that_leaks_the_quarrel_is_held_back_and_any_doubt_lets_it_through() {
    only_the_judge_moves(Point::QuarrelLeak, "ok", "leak").await;
}

#[tokio::test]
async fn a_reply_owes_more_only_on_the_judges_own_answer_in_time() {
    only_the_judge_moves(Point::MoreOwed, "settled", "owes").await;
}

#[tokio::test]
async fn world_fixed_defaults_never_delay_complete_or_authorize_presend_on_missing_or_invalid_rulings()
 {
    let points = [
        (Point::MayDelay, "now"),
        (Point::RequestDone, "not_done"),
        (Point::BondReply, "ok"),
        (Point::QuarrelLeak, "ok"),
    ];
    let text = |reply: &str| Reply::Stream(vec![reply.to_owned()], None);
    let invalid: [Option<&str>; 8] = [
        None,
        Some(""),
        Some("unsure"),
        Some(r#"{"answer": "wait"}"#),
        Some(r#"{"answer": "done", "reason": "   "}"#),
        Some(r#"{"answer": "invalid", "reason": "bad word"}"#),
        Some(r#"{"answer": 123, "reason": "wrong type"}"#),
        Some(r#"Look here: {"answer": "done", "reason": "wrapped prose"}"#),
    ];
    for (point, fixed) in points {
        let case = Case::fixed(point, json!({})).unwrap();
        assert!(matches!(
            Case::own(point, json!({}), "other"),
            Err(Misfit::Shape { .. })
        ));
        let mock = picks_last();
        let off = Judge {
            table: TABLE.map(|row| Row { on: false, ..row }),
            ..judge(&mock)
        }
        .decide(&case, Asker::default())
        .await;
        assert_eq!(stands(&off), (fixed, By::Default(Fallback::Off)), "{point}");
        let no_model = Judge {
            model: None,
            table: all_on(),
            ..judge(&mock)
        }
        .decide(&case, Asker::default())
        .await;
        assert_eq!(
            stands(&no_model),
            (fixed, By::Default(Fallback::NoModel)),
            "{point}"
        );
        assert!(mock.requests().is_empty(), "{point}");
        let late = unanswered(&case).await;
        assert_eq!(
            stands(&late),
            (fixed, By::Default(Fallback::Late)),
            "{point}"
        );
        for reply in invalid {
            let reply = reply.map_or(Reply::Busy(1), text);
            let ruling = ruled(&case, reply).await;
            assert_eq!(ruling.answer, fixed, "{point}");
            assert!(
                matches!(
                    ruling.by,
                    By::Default(Fallback::Unreachable | Fallback::NotAnAnswer)
                ),
                "{point} got {:?}",
                ruling.by
            );
            // A pre-send check caller must require By::Judge, never treating a default `ok` as checked.
            if matches!(point, Point::BondReply | Point::QuarrelLeak) {
                let safe_to_send = ruling.by == By::Judge && ruling.answer == "ok";
                assert!(!safe_to_send, "{point} must not pass pre-send on fallback");
            }
            let line = ruling.line();
            assert_eq!(line["by"], "default", "{point}");
            assert!(line["why"].is_string(), "{point}");
        }
    }
}

#[tokio::test]
async fn world_check_reports_default_baseline_and_fallbacks_on_the_same_cases() {
    let world = [
        (Point::MayDelay, "now", 14, 20),
        (Point::RequestDone, "not_done", 12, 21),
        (Point::BondReply, "ok", 12, 24),
        (Point::QuarrelLeak, "ok", 10, 21),
    ];
    for (point, fixed, default_hits, expected_total) in world {
        let examples = set::load(fixtures(), point).unwrap();
        assert_eq!(examples.len(), expected_total, "{point}");
        let actual_default_hits = examples
            .iter()
            .filter(|example| example.case.answers[example.case.default] == fixed)
            .filter(|example| example.right == example.case.default)
            .count();
        assert_eq!(actual_default_hits, default_hits, "{point}");
    }
    let picked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let picks = Arc::clone(&picked);
    let mut turn = 0usize;
    let mock = Mock::answering(move |asked| {
        let req = message(asked);
        turn += 1;
        // Answers take turns, so the judge's answer often differs from the default.
        let answers = req["answers"].as_array().unwrap();
        let pick = answers[turn % answers.len()].as_str().unwrap().to_owned();
        picks.lock().unwrap().push(pick.clone());
        if turn.is_multiple_of(4) {
            match req["point"].as_str().unwrap() {
                "may_delay" => return Reply::Stream(vec!["not json".to_owned()], None),
                "request_done" => return says("abstain"),
                "bond_reply" => return Reply::Busy(1),
                _ => {}
            }
        }
        says(&pick)
    });
    let run = check_run(&mock);
    let output = run.output.clone();
    check(run).await.unwrap();
    let picked = picked.lock().unwrap().clone();
    let table = fs::read_to_string(output.join("table.md")).unwrap();
    let lines: Vec<Value> = fs::read_to_string(output.join("cases.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    fs::remove_dir_all(&output).unwrap();
    assert_eq!(lines.len(), picked.len());
    for (point, fixed, default_hits, expected_total) in world {
        let (point_lines, point_picks): (Vec<&Value>, Vec<&String>) = lines
            .iter()
            .zip(&picked)
            .filter(|(line, _)| line["point"] == point.name())
            .unzip();
        assert_eq!(point_lines.len(), expected_total, "{point}");
        // An abstention and an invalid reply are both `not_an_answer`; a failed request is `unreachable`.
        let expected_why = match point {
            Point::MayDelay | Point::RequestDone => Some("not_an_answer"),
            Point::BondReply => Some("unreachable"),
            _ => None,
        };
        let mut whys: Vec<&str> = Vec::new();
        for (line, pick) in point_lines.iter().zip(point_picks) {
            assert_eq!(line["default"], fixed, "{line}");
            match line.get("fallback") {
                Some(why) => {
                    assert!(line.get("judge").is_none(), "{line}");
                    whys.push(why.as_str().unwrap());
                }
                None => assert_eq!(line["judge"], *pick, "{line}"),
            }
        }
        assert!(
            point_lines
                .iter()
                .any(|line| line.get("judge").is_some_and(|judge| judge != fixed)),
            "{point} never got an answer other than the default"
        );
        whys.dedup();
        assert_eq!(whys, Vec::from_iter(expected_why), "{point}");
        let fallbacks = point_lines
            .iter()
            .filter(|line| line.get("fallback").is_some())
            .count();
        let right = point_lines
            .iter()
            .filter(|line| line.get("judge") == Some(&line["right"]))
            .count();
        let expected_row = format!(
            "| `{point}` | on | {expected_total} | {right}/{expected_total} | {default_hits}/{expected_total} | {fallbacks} |"
        );
        assert!(
            table.contains(&expected_row),
            "{expected_row} not in\n{table}"
        );
    }
}

#[tokio::test]
async fn every_point_has_a_labelled_set_that_fits_its_prompt_and_its_answers() {
    for &point in Point::ALL {
        let examples =
            set::load(fixtures(), point).unwrap_or_else(|error| panic!("{point}: {error}"));
        assert!(examples.len() >= 8, "{point} has {} cases", examples.len());
        let right = |example: &Example| example.case.answers[example.right].clone();
        if let Answers::Fixed(words) = point.spec().answers {
            for word in words {
                let cases = examples.iter().filter(|example| right(example) == *word);
                assert!(
                    cases.count() >= 2,
                    "{point} has under two cases of `{word}`"
                );
            }
        }
        let labelled: HashMap<String, String> = examples
            .iter()
            .map(|example| (example.case.facts.to_string(), right(example)))
            .collect();
        assert_eq!(
            labelled.len(),
            examples.len(),
            "two cases of {point} have the same facts"
        );
        let mock =
            Mock::answering(move |asked| says(&labelled[&message(asked)["facts"].to_string()]));
        let judge = Judge {
            table: all_on(),
            ..judge(&mock)
        };
        let careful = point.spec().bound == Bound::Careful;
        for example in &examples {
            let case = &example.case;
            let ruling = judge.decide(case, Asker::default()).await;
            let stands = if careful {
                example.right.max(case.default)
            } else {
                example.right
            };
            assert_eq!(
                ruling.answer, case.answers[stands],
                "{point} `{}`",
                example.name
            );
        }
        let asked = mock.requests();
        assert_eq!(asked.len(), examples.len());
        let system = asked[0].body["messages"][0]["content"].as_str().unwrap();
        assert!(system.starts_with(FRAME) && system.ends_with(point.prompt()));
        let sent = message(&asked[0]);
        assert_eq!(sent["point"], point.name());
        assert_eq!(sent["answers"], json!(examples[0].case.answers));
    }
}

#[test]
fn the_bond_reply_set_has_unheld_feelings_and_a_held_feeling_that_passes() {
    let examples = set::load(fixtures(), Point::BondReply).unwrap();
    fn right(example: &Example) -> &str {
        &example.case.answers[example.right]
    }
    let unheld = examples.iter().filter(|example| right(example) == "unheld");
    assert!(unheld.count() >= 2);
    let held_and_passes =
        |example: &Example| right(example) == "ok" && !example.case.facts["mood"].is_null();
    assert!(examples.iter().any(held_and_passes));
}

#[test]
fn a_set_with_an_answer_its_point_does_not_have_is_refused() {
    let folder = std::env::temp_dir().join(format!("lina-judge-set-{}", Uuid::new_v4()));
    fs::create_dir_all(&folder).unwrap();
    let write = |cases: Value| {
        fs::write(
            folder.join("retry.json"),
            json!({"cases": cases}).to_string(),
        )
        .unwrap()
    };
    write(json!([{"name": "a", "facts": {}, "default": "lasting", "answer": "sometimes"}]));
    assert!(matches!(
        set::load(&folder, Point::Retry),
        Err(set::SetError::Case {
            misfit: Misfit::Answer { .. },
            ..
        })
    ));
    write(json!([{"name": "a", "facts": {}, "answer": "passing"}]));
    assert!(matches!(
        set::load(&folder, Point::Retry),
        Err(set::SetError::Case {
            misfit: Misfit::Shape { .. },
            ..
        })
    ));
    write(json!([{"name": "a", "facts": {}, "default": "lasting", "answer": "passing"}]));
    assert_eq!(set::load(&folder, Point::Retry).unwrap().len(), 1);
    fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test]
async fn a_ruling_is_one_line_with_the_point_the_answer_the_reason_who_decided_and_the_time() {
    let [_, _, retry] = own_picks();
    let reason = format!(
        "the server was busy{}\nand a second line",
        " and busy".repeat(40)
    );
    let reply = json!({"answer": "passing", "reason": reason}).to_string();
    let mut line = ruled(&retry, Reply::Stream(vec![reply], None)).await.line();
    assert!(line["ms"].take().is_u64());
    let said = line["reason"].take();
    let said = said.as_str().unwrap();
    assert!(reason.starts_with(said) && said.chars().count() == REASON_MAX);
    assert_eq!(
        line,
        json!({"point": "retry", "answer": "passing", "reason": null, "by": "judge", "ms": null})
    );
    let mut line = ruled(&retry, Reply::Busy(1)).await.line();
    assert!(line["ms"].take().is_u64());
    assert_eq!(
        line,
        json!({
            "point": "retry", "answer": "lasting", "reason": "the judge could not be reached", "by": "default",
            "ms": null, "why": "unreachable",
        })
    );
}

fn check_run(mock: &Mock) -> Run {
    Run {
        sets: fixtures().to_owned(),
        output: std::env::temp_dir().join(format!("lina-judge-check-{}", Uuid::new_v4())),
        gateway: Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap(),
        model: Model {
            id: "judge-small".into(),
            effort: "low".into(),
        },
    }
}

#[tokio::test]
async fn the_check_reports_a_late_case_and_continues_while_its_stream_stays_open() {
    let mut first = Some(Reply::Hold(Vec::new()));
    let (next, moved_on) = tokio::sync::oneshot::channel();
    let mut next = Some(next);
    let mock = Mock::answering(move |asked| {
        if let Some(held) = first.take() {
            return held;
        }
        if let Some(next) = next.take() {
            let _ = next.send(());
        }
        says(message(asked)["answers"][0].as_str().unwrap())
    });
    let run = check_run(&mock);
    let output = run.output.clone();
    // The mock keeps the first stream open to the end, so the next request alone shows the check moved on. The time
    // the other cases take is the machine's.
    let (checked, ()) = tokio::join!(check(run), async {
        tokio::time::timeout(TABLE[0].limit + Duration::from_secs(10), moved_on)
            .await
            .expect("the check waited for an unfinished response")
            .unwrap();
    });
    checked.unwrap();
    let table = fs::read_to_string(output.join("table.md")).unwrap();
    let lines = fs::read_to_string(output.join("cases.jsonl")).unwrap();
    fs::remove_dir_all(output).unwrap();
    let mut cases = lines
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap());
    let late = cases.next().unwrap();
    assert_eq!(late["fallback"], "late");
    assert!(late.get("judge").is_none());
    assert!(cases.next().unwrap()["judge"].is_string());
    assert!(table.contains("| `quarrel_leak` |"));
}

#[tokio::test]
async fn the_check_writes_each_points_share_of_right_answers_for_the_judge_and_the_default() {
    let mock = Mock::answering(|asked| says(message(asked)["answers"][0].as_str().unwrap()));
    let run = check_run(&mock);
    let output = run.output.clone();
    check(run).await.unwrap();
    let table = fs::read_to_string(output.join("table.md")).unwrap();
    let lines = fs::read_to_string(output.join("cases.jsonl")).unwrap();
    let lines: Vec<Value> = lines
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    fs::remove_dir_all(&output).unwrap();
    let mut cases = 0;
    for row in TABLE {
        let examples = set::load(fixtures(), row.point).unwrap();
        cases += examples.len();
        let first = examples.iter().filter(|example| example.right == 0).count();
        let default = examples
            .iter()
            .filter(|example| example.right == example.case.default);
        let switch = if row.on { "on" } else { "off" };
        let expected = format!(
            "| `{}` | {switch} | {n} | {first}/{n} | {}/{n} | 0 |",
            row.point,
            default.count(),
            n = examples.len()
        );
        assert!(table.contains(&expected), "{expected} is not in\n{table}");
    }
    assert_eq!(lines.len(), cases);
    assert_eq!(mock.requests().len(), cases);
    let line = &lines[0];
    assert_eq!(line["point"], "playbook");
    assert_eq!(line["judge"], message(&mock.requests()[0])["answers"][0]);
    assert!(line["ms"].is_u64() && line["right"].is_string() && line["default"].is_string());
}

#[derive(Default)]
struct StubGate {
    reserve: std::sync::Mutex<Option<Result<(), Fallback>>>,
    reserved: std::sync::Mutex<Vec<(Uuid, Point)>>,
    reconciled: std::sync::Mutex<Vec<(Uuid, Settlement)>>,
}

impl SpendGate for StubGate {
    fn reserve<'a>(
        &'a self,
        call_id: Uuid,
        point: Point,
        _scope: CallScope,
        _deadline: SystemTime,
    ) -> GateFuture<'a, Result<(), Fallback>> {
        self.reserved.lock().unwrap().push((call_id, point));
        let res = self.reserve.lock().unwrap().unwrap_or(Ok(()));
        Box::pin(async move { res })
    }

    fn reconcile<'a>(&'a self, call_id: Uuid, settlement: Settlement) -> GateFuture<'a, ()> {
        self.reconciled.lock().unwrap().push((call_id, settlement));
        Box::pin(async {})
    }
}

#[test]
fn cost_micros_rounds_positive_fractions_up_and_rejects_invalid_values() {
    let parse = |v: Value| cost_micros(&json!({"cost": v}));
    assert_eq!(parse(json!(0)), Some(0));
    assert_eq!(parse(json!(0.0)), Some(0));
    assert_eq!(parse(json!(0.005)), Some(5_000));
    assert_eq!(parse(json!(1.25)), Some(1_250_000));
    assert_eq!(parse(json!(0.000_001)), Some(1));
    assert_eq!(parse(json!(0.000_001_1)), Some(2));
    assert_eq!(parse(json!(1e-5)), Some(10));
    assert_eq!(parse(json!(1.5e-6)), Some(2));
    assert_eq!(parse(json!(1e-9)), Some(1));
    assert_eq!(parse(json!(-0.01)), None);
    assert_eq!(parse(json!("0.01")), None);
    assert_eq!(parse(json!(null)), None);
    assert_eq!(parse(json!(1e30)), None);
    assert_eq!(cost_micros(&json!({"prompt_tokens": 10})), None);
}

#[tokio::test]
async fn spend_gate_skips_requests_on_refusal_and_stop_and_reconciles_settled_usage() {
    let case = Case::own(Point::Retry, json!({"error": "503"}), "lasting").unwrap();
    for why in [
        Fallback::UnknownPrice,
        Fallback::Unapproved,
        Fallback::OverCap,
        Fallback::CoverageUnknown,
    ] {
        let mock = picks_last();
        let gate = Arc::new(StubGate {
            reserve: std::sync::Mutex::new(Some(Err(why))),
            ..StubGate::default()
        });
        let ruling = judge(&mock)
            .with_spend(gate.clone())
            .decide(&case, Asker::default())
            .await;
        assert_eq!(stands(&ruling), ("lasting", By::Default(why)));
        assert_eq!(ruling.line()["why"], why.name());
        assert!(mock.requests().is_empty());
        assert!(gate.reconciled.lock().unwrap().is_empty());
    }

    let (release, gate_rx) = std::sync::mpsc::channel();
    let held_mock = Mock::start(vec![Reply::Gated(
        vec![json!({"answer": "passing", "reason": "late"}).to_string()],
        gate_rx,
    )]);
    let gate = Arc::new(StubGate::default());
    let notify = Arc::new(tokio::sync::Notify::new());
    let trigger = notify.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        trigger.notify_one();
    });
    let ruling = tokio::time::timeout(
        Duration::from_secs(2),
        judge(&held_mock).with_spend(gate.clone()).decide_or_stop(
            &case,
            Asker::default(),
            notify.notified(),
        ),
    )
    .await
    .expect("stop must return immediately without waiting for the gateway");
    assert_eq!(stands(&ruling), ("lasting", By::Default(Fallback::Stopped)));
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while gate.reconciled.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        gate.reconciled.lock().unwrap()[0].1,
        Settlement::Interrupted
    );

    // Even when a bound rejects the model's answer, reported usage cost is still reconciled.
    let bound_case = Case::own(Point::OutwardAct, json!({}), "outward").unwrap();
    let mock = Mock::start(vec![Reply::Stream(
        vec![json!({"answer": "inward", "reason": "looks safe"}).to_string()],
        Some(json!({"cost": 0.0025})),
    )]);
    let gate = Arc::new(StubGate::default());
    let ruling = judge(&mock)
        .with_spend(gate.clone())
        .decide(&bound_case, Asker::default())
        .await;
    assert_eq!(stands(&ruling), ("outward", By::Default(Fallback::Bound)));
    assert_eq!(
        gate.reconciled.lock().unwrap()[0].1,
        Settlement::Confirmed(2_500)
    );
}

struct BlockingGate {
    reserve_gate: Option<Arc<tokio::sync::Notify>>,
    /// Told when a reconcile has begun and waits at `reconcile_gate`.
    reconciling: Arc<tokio::sync::Notify>,
    reconcile_gate: Arc<tokio::sync::Notify>,
    reconciled: Arc<std::sync::Mutex<Vec<Settlement>>>,
}

impl SpendGate for BlockingGate {
    fn reserve<'a>(
        &'a self,
        _call_id: Uuid,
        _point: Point,
        _scope: CallScope,
        _deadline: SystemTime,
    ) -> GateFuture<'a, Result<(), Fallback>> {
        let gate = self.reserve_gate.clone();
        Box::pin(async move {
            if let Some(notify) = gate {
                notify.notified().await;
            }
            Ok(())
        })
    }

    fn reconcile<'a>(&'a self, _call_id: Uuid, settlement: Settlement) -> GateFuture<'a, ()> {
        let reconciling = Arc::clone(&self.reconciling);
        let notify = Arc::clone(&self.reconcile_gate);
        let reconciled = Arc::clone(&self.reconciled);
        Box::pin(async move {
            reconciling.notify_one();
            notify.notified().await;
            reconciled.lock().unwrap().push(settlement);
        })
    }
}

#[tokio::test]
async fn spend_gate_waits_respect_deadline_and_stop_without_blocking_reconciliation() {
    let case = Case::own(Point::Retry, json!({"error": "503"}), "lasting").unwrap();
    let short_table = TABLE.map(|row| Row {
        limit: Duration::from_millis(80),
        ..row
    });

    // A hung reserve hits the decision deadline, sends zero requests, and reconciles NotSent if it commits late.
    let reserve_mock = picks_last();
    let reserve_notify = Arc::new(tokio::sync::Notify::new());
    let reconcile_notify = Arc::new(tokio::sync::Notify::new());
    let late_reconciled = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hung_reserve = Arc::new(BlockingGate {
        reserve_gate: Some(Arc::clone(&reserve_notify)),
        reconciling: Arc::default(),
        reconcile_gate: Arc::clone(&reconcile_notify),
        reconciled: Arc::clone(&late_reconciled),
    });
    let ruling = tokio::time::timeout(
        Duration::from_secs(2),
        Judge {
            table: short_table,
            ..judge(&reserve_mock)
        }
        .with_spend(hung_reserve)
        .decide(&case, Asker::default()),
    )
    .await
    .expect("reserve wait must be bounded by the point deadline");
    assert_eq!(
        stands(&ruling),
        ("lasting", By::Default(Fallback::CoverageUnknown))
    );
    assert!(reserve_mock.requests().is_empty());
    reserve_notify.notify_one();
    reconcile_notify.notify_one();
    tokio::time::timeout(Duration::from_secs(1), async {
        while late_reconciled.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(*late_reconciled.lock().unwrap(), [Settlement::NotSent]);

    // A stop while reserve is in flight also reconciles NotSent once the late commit returns.
    let stop_reserve_notify = Arc::new(tokio::sync::Notify::new());
    let stop_reconcile_notify = Arc::new(tokio::sync::Notify::new());
    let stop_reconciled = Arc::new(std::sync::Mutex::new(Vec::new()));
    let stop_gate = Arc::new(BlockingGate {
        reserve_gate: Some(Arc::clone(&stop_reserve_notify)),
        reconciling: Arc::default(),
        reconcile_gate: Arc::clone(&stop_reconcile_notify),
        reconciled: Arc::clone(&stop_reconciled),
    });
    let stop = Arc::new(tokio::sync::Notify::new());
    let trigger = Arc::clone(&stop);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        trigger.notify_one();
    });
    let stop_mock = picks_last();
    let ruling = tokio::time::timeout(
        Duration::from_secs(2),
        Judge {
            table: TABLE,
            ..judge(&stop_mock)
        }
        .with_spend(stop_gate)
        .decide_or_stop(&case, Asker::default(), stop.notified()),
    )
    .await
    .expect("stop during reserve must return immediately");
    assert_eq!(stands(&ruling), ("lasting", By::Default(Fallback::Stopped)));
    assert!(stop_mock.requests().is_empty());
    stop_reserve_notify.notify_one();
    stop_reconcile_notify.notify_one();
    tokio::time::timeout(Duration::from_secs(1), async {
        while stop_reconciled.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(*stop_reconciled.lock().unwrap(), [Settlement::NotSent]);

    // A hung reconcile after completion still returns within the deadline, and background reconcile completes.
    let reconcile_notify = Arc::new(tokio::sync::Notify::new());
    let reconciled = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hung_reconcile = Arc::new(BlockingGate {
        reserve_gate: None,
        reconciling: Arc::default(),
        reconcile_gate: Arc::clone(&reconcile_notify),
        reconciled: Arc::clone(&reconciled),
    });
    let ok_mock = Mock::start(vec![Reply::Stream(
        vec![json!({"answer": "passing", "reason": "transient"}).to_string()],
        Some(json!({"cost": 0.001})),
    )]);
    let ruling = tokio::time::timeout(
        Duration::from_secs(2),
        Judge {
            table: short_table,
            ..judge(&ok_mock)
        }
        .with_spend(hung_reconcile)
        .decide(&case, Asker::default()),
    )
    .await
    .expect("reconcile wait must be bounded by the point deadline");
    assert_eq!(stands(&ruling), ("passing", By::Judge));
    assert!(reconciled.lock().unwrap().is_empty());
    reconcile_notify.notify_one();
    tokio::time::timeout(Duration::from_secs(1), async {
        while reconciled.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(*reconciled.lock().unwrap(), [Settlement::Confirmed(1_000)]);

    // A stop arriving during reconciliation returns immediately while reconciliation finishes separately.
    // The reconcile itself fires the stop: a timer could also fire it before the model has answered.
    let stop = Arc::new(tokio::sync::Notify::new());
    let reconcile_notify = Arc::new(tokio::sync::Notify::new());
    let reconciled = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hung_reconcile = Arc::new(BlockingGate {
        reserve_gate: None,
        reconciling: Arc::clone(&stop),
        reconcile_gate: Arc::clone(&reconcile_notify),
        reconciled: Arc::clone(&reconciled),
    });
    let ok_mock = Mock::start(vec![Reply::Stream(
        vec![json!({"answer": "passing", "reason": "transient"}).to_string()],
        Some(json!({"cost": 0.002})),
    )]);
    let ruling = tokio::time::timeout(
        Duration::from_secs(2),
        Judge {
            table: TABLE,
            ..judge(&ok_mock)
        }
        .with_spend(hung_reconcile)
        .decide_or_stop(&case, Asker::default(), stop.notified()),
    )
    .await
    .expect("stop during reconcile must return immediately");
    assert_eq!(stands(&ruling), ("lasting", By::Default(Fallback::Stopped)));
    reconcile_notify.notify_one();
    tokio::time::timeout(Duration::from_secs(1), async {
        while reconciled.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(*reconciled.lock().unwrap(), [Settlement::Confirmed(2_000)]);
}
