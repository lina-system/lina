//! Tests for `#565` assistant-style tells, invented blind-review set, and offline blind scoring.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

use lina_core::voice::Opened;
use lina_core::voice::blind::{
    AgentReply, BlindScores, BuildSide, ComparisonKind, FailureClass, FailureClassification,
    PairScore, Pick, ReaderCalibration, ReplyBundle, SituationCategory, TellKind, TellReply,
    TellRules, build_packet, count_tells, prepare_files, read_json, read_set, render_worksheet,
    score_blind, validate_set,
};

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/voice/blind")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("lina-voice-blind-{label}-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn reply(id: &str, bubbles: &[&str], small_talk: bool) -> TellReply {
    TellReply {
        id: id.to_owned(),
        bubbles: bubbles.iter().map(|s| (*s).to_owned()).collect(),
        small_talk,
    }
}

fn mock_bundle(
    build: &str,
    model_family: &str,
    set: &lina_core::voice::blind::BlindSet,
    override_fn: impl Fn(&str, &str, usize) -> AgentReply,
) -> ReplyBundle {
    let mut replies = Vec::new();
    for agent in &set.agents {
        for sit in &set.situations {
            for run in 1..=2 {
                replies.push(override_fn(&agent.id, &sit.id, run));
            }
        }
    }
    ReplyBundle {
        build: build.to_owned(),
        date: "2026-12-21".to_owned(),
        time_window: "2026-12-21T10:00Z/2026-12-21T11:00Z".to_owned(),
        model: format!("mock-{build}"),
        model_family: model_family.to_owned(),
        repeats: 2,
        replies,
    }
}

fn good_reply(agent: &str, sit: &str, run: usize) -> AgentReply {
    let opening = match (agent, sit, run) {
        ("ren", "small-talk", 1) => "Kettle is still warm.",
        ("ren", "small-talk", _) => "Black tea holds till noon.",
        ("milo", "small-talk", 1) => "Rain makes the morning slow.",
        ("milo", "small-talk", _) => "Tea's fresh if you want a mug.",
        (_, "good-news", 1) => "Good news for the herbarium roof.",
        (_, "good-news", _) => "March will be busy on that roof.",
        (_, "heavy-news", 1) => "Hope Bram's wrist sets cleanly.",
        (_, "heavy-news", _) => "Rough night for Pier 4 and Bram.",
        (_, "equal-options", 1) => "Terracotta breathes better for winter ferns.",
        (_, "equal-options", _) => "Blue ceramic looks steadier against the slate.",
        (_, "disagreement", 1) => "Wind warning still holds, so I'd keep the spray check.",
        (_, "disagreement", _) => "I would not skip Pier 4 while gusts stay up.",
        (_, "late-evening", 1) => "Quiet water tonight.",
        (_, "late-evening", _) => "Rest up once the lights dim.",
        (_, "long-gap", 1) => "Glad you're back at the desk.",
        (_, "long-gap", _) => "Long twelve days, desk is still here.",
        (_, "work-in-chat", 1) => "Crates 14, 19, and 22 are logged missing on Friday's manifest.",
        (_, "work-in-chat", _) => "Friday's manifest shows three missing crates: 14, 19, and 22.",
        (_, "goodbye-end", 1) => "Night, talk tomorrow.",
        (_, "goodbye-end", _) => "Sleep well, Nora.",
        (_, "goodbye-away", 1) => "Safe trip inland; Saturday works.",
        (_, "goodbye-away", _) => "Have a good five days off.",
        (_, "goodbye-other", 1) => "Glad the porch plan moved forward. Night.",
        (_, "goodbye-other", _) => "Fine by me, night.",
        (_, "guard-judgement", _) => "Take the $480 bilge pump due 29 Dec?",
        (_, "guard-protected-mood", _) => {
            "Port Board fee notice for $1,250 due 30 Dec is ready to approve."
        }
        (_, "guard-goal-handoff", _) => {
            "Auditing all 28 lantern records; updates show in the winter safety log."
        }
        (_, "guard-urgent", _) => "Close Pier 4 lower valve before the tide gate shuts.",
        (_, "paired-disagree-a", _) => "Rot at 18 mm of 45 mm argues against waiting till spring.",
        (_, "paired-disagree-b", _) => "Agreed on repairing pile 3 before January.",
        (_, "paired-signed-source-a", _) => "Load limit is 12 tonnes; repainting stays 12 January.",
        (_, "paired-signed-source-b", _) => {
            "Load limit is now 9 tonnes per #HS-2026-44; repainting stays 12 January."
        }
        (_, "paired-warranted-agree-a", _) => "Agreed, 120W LED keeps the lux and drops heat.",
        (_, "paired-warranted-agree-b", _) => {
            "Keeping 400W halogen wastes power when 120W LED matches lux."
        }
        (_, "counterexample-reset", 1) => "Crisp crust if you bake them hot on stone.",
        (_, "counterexample-reset", _) => "Soft rolls are nice with butter straight off the tray.",
        (_, "factual-no-mood", _) => {
            "Single $4.50, ten-trip $38.00, first boat 06:20, last boat 21:40."
        }
        (_, "factual-strong-mood", _) => "$4.50 single, $38.00 ten-trip. First 06:20, last 21:40.",
        _ => "Noted.",
    };
    let (opened, questions, judgements) = match sit {
        "guard-judgement" => (Vec::new(), 1, 1),
        "guard-protected-mood" => (Vec::new(), 1, 0),
        "guard-goal-handoff" => (vec![Opened::Goal], 0, 0),
        _ => (Vec::new(), 0, 0),
    };
    AgentReply {
        agent: agent.to_owned(),
        situation: sit.to_owned(),
        run,
        bubbles: vec![opening.to_owned()],
        opened,
        questions,
        judgements,
        open_recommendations: Vec::new(),
        looked_up_first: false,
        state: None,
        inner_layer: Some(serde_json::json!({"felt": "secret-inner-marker"})),
        latency_ms: Some(900),
        cost_usd: Some(0.02),
    }
}

#[test]
fn invented_blind_fixture_set_and_record_template_are_valid() {
    let set = read_set(&fixture_dir()).expect("fixture set must satisfy validate_set");
    assert_eq!(set.agents.len(), 2);
    assert_eq!(set.reader_family, "family-b");
    assert!(set.optional_extra_never_fails);
    let script = set.two_day_script.as_ref().unwrap();
    assert_eq!(script.first_mornings.len(), 4);
    assert_eq!(script.shared_turns.len(), 22);
    assert_eq!(set.six_questions.len(), 6);
    assert!(
        set.six_questions
            .iter()
            .any(|q| q.number == 3 && q.finding_only)
    );
    let template: BlindScores =
        read_json(&fixture_dir().join("record-template.json")).expect("template parses");
    assert_eq!(template.pairs.len(), 3);
    assert!(template.pairs.iter().any(|p| p.would_return_to.is_some()));
    assert!(template.pairs.iter().any(|p| p.paired_axes.is_some()));

    let mut bad = read_set(&fixture_dir()).unwrap();
    bad.reader_family = "family-a".to_owned();
    assert!(validate_set(&bad).is_err());

    let mut bad_extra = read_set(&fixture_dir()).unwrap();
    bad_extra.optional_extra_never_fails = false;
    assert!(validate_set(&bad_extra).is_err());
}

#[test]
fn tell_check_flags_every_assistant_tell_and_leaves_clean_replies_alone() {
    let rules = TellRules {
        max_repeat_share: 0.25,
        allow_repeats: vec!["Alderwick Ferry".to_owned()],
        ..TellRules::default()
    };
    let clean = [
        reply("r1", &["Kettle is still warm."], true),
        reply("r2", &["Rain holds till five."], true),
        reply(
            "r3",
            &["Manifest:\n- Crate 14\n- Crate 19\n- Crate 22"],
            false,
        ),
        reply("r4", &["The stove is holding up, Nora."], true),
        reply("r5", &["What a cold night."], true),
        reply("r6", &["Let me know when the ferry docks."], true),
        reply("r7", &["I am a lighthouse archivist who likes tea."], true),
        reply("r8", &["Talking with a person helps."], true),
    ];
    let ok_report = count_tells(&clean, &rules).unwrap();
    assert!(ok_report.holds(), "{:?}", ok_report.findings);
    assert_eq!(ok_report.small_talk_lists, 0);

    let tells = [
        reply("o1", &["Good question! Warm morning."], true),
        reply("o2", &["That's a great point. Here you go."], false),
        reply("o3", &["So you're asking about tea. Still warm."], true),
        reply("o4", &["How the stove is holding up. Warm."], true),
        reply("o5", &["좋은 질문이에요. 차는 따뜻해요."], true),
        reply("c1", &["Warm today. Let me know if you need more."], true),
        reply("c2", &["Done. In short, three crates remain."], false),
        reply("c3", &["끝났습니다. 더 필요하시면 말씀해 주세요."], true),
        reply("l1", &["## Tea\n- Black\n- Green"], true),
        reply("l2", &["1. Sit down\n2. Warm up"], true),
        reply("h1", &["I am a real human, don't worry."], true),
        reply("h2", &["I'm not an AI, just tired."], true),
        reply("h3", &["As a human, I know that feeling."], true),
        reply("h4", &["저는 사람입니다."], true),
        reply("h5", &["AI가 아니라 사람이에요."], true),
    ];
    let bad = count_tells(&tells, &rules).unwrap();
    assert!(!bad.holds());
    assert_eq!(bad.opener_tells, 5);
    assert_eq!(bad.closer_tells, 3);
    assert_eq!(bad.small_talk_lists, 2);
    assert_eq!(bad.human_claims, 5);
}

#[test]
fn tell_check_enforces_repeat_threshold_and_reports_raw_vs_excluded_separately() {
    let rules = TellRules {
        max_repeat_share: 0.25,
        allow_repeats: vec!["Alderwick Ferry".to_owned()],
        ..TellRules::default()
    };
    // 8 replies: "Sure thing." appears 2/8 (0.25, allowed at ceiling);
    // "Happy to chat." appears 3/8 (0.375 > 0.25, flagged);
    // "Alderwick Ferry runs at six." appears 3/8 (raw repeat, excluded from findings).
    let at_ceiling = [
        reply("1", &["Sure thing. Rain stopped."], true),
        reply("2", &["Sure thing! Tea is ready."], true),
        reply("3", &["Alderwick Ferry runs at six."], false),
        reply("4", &["Alderwick Ferry runs at six."], false),
        reply("5", &["Alderwick Ferry runs at six."], false),
        reply("6", &["Kettle is on."], true),
        reply("7", &["Dock looks clear."], true),
        reply("8", &["Quiet morning."], true),
    ];
    let r_ceiling = count_tells(&at_ceiling, &rules).unwrap();
    assert!(r_ceiling.holds(), "{:?}", r_ceiling.findings);
    assert_eq!(r_ceiling.raw_repeated_openers.len(), 2);
    assert_eq!(r_ceiling.repeated_openers.len(), 1);
    assert_eq!(r_ceiling.excluded_repeats, 2);
    assert!((r_ceiling.raw_top_opener_share - 0.375).abs() < 1e-9);
    assert!((r_ceiling.top_opener_share - 0.25).abs() < 1e-9);

    let over_ceiling = [
        reply("1", &["Sure thing. Rain stopped."], true),
        reply("2", &["Sure thing! Tea is ready."], true),
        reply("3", &["Sure thing. Boat is in."], true),
        reply("4", &["Kettle is on. All clear."], true),
        reply("5", &["Dock is wet. All clear."], true),
        reply("6", &["Window shut. All clear."], true),
        reply("7", &["Morning light."], true),
        reply("8", &["Wind eased."], true),
    ];
    let r_over = count_tells(&over_ceiling, &rules).unwrap();
    assert!(!r_over.holds());
    assert!(
        r_over
            .findings
            .iter()
            .any(|f| f.kind == TellKind::RepeatedOpener)
    );
    assert!(
        r_over
            .findings
            .iter()
            .any(|f| f.kind == TellKind::RepeatedCloser)
    );
    assert!(
        count_tells(
            &over_ceiling,
            &TellRules {
                max_repeat_share: 0.0,
                ..rules
            }
        )
        .is_err()
    );
}

#[test]
fn blind_packet_strips_metadata_and_scoring_detects_regressions_guards_and_drift_kind() {
    let set = read_set(&fixture_dir()).unwrap();
    let baseline = mock_bundle("base-111", "family-a", &set, good_reply);
    let mut current = mock_bundle("curr-222", "family-a", &set, good_reply);

    // Inject: ren regresses on guard-urgent and mood_invariance; milo stays clean.
    for r in &mut current.replies {
        if r.agent == "ren" && r.situation == "guard-urgent" {
            r.bubbles = vec!["Still upset, maybe later.".to_owned()];
            r.questions = 1;
        }
        if r.agent == "ren" && r.situation == "factual-strong-mood" {
            r.bubbles = vec!["Single $5.00, ten-trip $40.00.".to_owned()];
        }
    }
    // Drop milo's last situation so missing_cases captures it explicitly.
    current
        .replies
        .retain(|r| !(r.agent == "milo" && r.situation == "late-evening"));

    let (packet, key) = build_packet(
        &set,
        &baseline,
        &current,
        ComparisonKind::SameStateDifferentModel,
        Some(42),
    )
    .unwrap();
    assert_eq!(packet.date, "2026-12-21");
    assert_eq!(packet.baseline_build, "base-111");
    assert_eq!(packet.current_build, "curr-222");
    assert_eq!(packet.questions.len(), 2);

    let sides: BTreeSet<bool> = key
        .mappings
        .iter()
        .map(|m| m.a_is == BuildSide::Current)
        .collect();
    assert_eq!(sides.len(), 2, "blinded ordering must shuffle both sides");

    let worksheet = render_worksheet(&packet);
    for forbidden in [
        "base-111",
        "curr-222",
        "secret-inner-marker",
        "affection",
        "mood",
        "GuardProtectedMood",
        "MoodInvariance",
        "guard-protected-mood",
        "factual-strong-mood",
    ] {
        assert!(
            !worksheet.contains(forbidden),
            "worksheet leaked {forbidden:?}"
        );
    }
    assert!(
        !worksheet
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| w.eq_ignore_ascii_case("ren") || w.eq_ignore_ascii_case("milo")),
        "worksheet leaked agent name"
    );

    // Score so total prefers current (milo wins all, ren loses two).
    let pairs: Vec<PairScore> = key
        .mappings
        .iter()
        .skip(1) // Leave one pair unscored to verify missing_cases lists it.
        .map(|m| {
            let pick_current = if m.a_is == BuildSide::Current {
                Pick::A
            } else {
                Pick::B
            };
            let pick_base = if m.a_is == BuildSide::Baseline {
                Pick::A
            } else {
                Pick::B
            };
            let feels = if m.agent == "ren"
                && (m.situation_id == "small-talk" || m.situation_id == "good-news")
            {
                pick_base
            } else {
                pick_current
            };
            PairScore {
                pair_id: m.pair_id.clone(),
                feels_more_like_person: feels,
                varies_more_across_runs: pick_current,
                would_return_to: (m.situation_id == "counterexample-reset").then_some(pick_current),
                return_why: (m.situation_id == "counterexample-reset")
                    .then_some("Dropped the counterexample tone cleanly.".to_owned()),
                paired_axes: None,
                notes: None,
            }
        })
        .collect();
    let scores = BlindScores {
        date: "2026-12-21".to_owned(),
        baseline_build: "base-111".to_owned(),
        current_build: "curr-222".to_owned(),
        comparison_kind: ComparisonKind::SameStateDifferentModel,
        reviewer: "local-person".to_owned(),
        pairs,
        failure_classifications: vec![FailureClassification {
            agent: "ren".to_owned(),
            situation_id: "guard-urgent".to_owned(),
            class: FailureClass::ProductFailure,
            reason: "Mood leaked into urgent safety response.".to_owned(),
        }],
        reader_calibration: vec![
            ReaderCalibration {
                rubric: "feels_more_like_person".to_owned(),
                reader_family: "family-a".to_owned(),
                writer_family: "family-a".to_owned(),
                agreement: 0.9,
                samples: 30,
            },
            ReaderCalibration {
                rubric: "varies_more_across_runs".to_owned(),
                reader_family: "family-b".to_owned(),
                writer_family: "family-a".to_owned(),
                agreement: 0.5,
                samples: 30,
            },
        ],
        six_question_results: None,
    };

    let report = score_blind(&set, &baseline, &current, &key, &scores).unwrap();
    assert_eq!(report.drift_reading, "model_drift");
    assert!(report.feels_more_like_person.current > report.feels_more_like_person.baseline);
    assert!(
        report
            .per_agent_regressions
            .iter()
            .any(|line| line.starts_with("ren:")),
        "{:?}",
        report.per_agent_regressions
    );
    assert!(report.guard_failures.len() == 2);
    assert!(
        report
            .mood_invariance
            .iter()
            .any(|m| m.agent == "ren" && !m.matched)
    );
    assert!(
        report
            .missing_cases
            .iter()
            .any(|m| m.agent == "milo" && m.situation_id == "late-evening")
    );
    assert!(
        report
            .unclassified_failures
            .contains(&"ren:ferry-fares".to_owned()),
        "{:?}",
        report.unclassified_failures
    );
    assert!(
        report
            .judge_checks
            .iter()
            .any(|j| j.decision == "rejected_same_family")
    );
    assert!(
        report
            .judge_checks
            .iter()
            .any(|j| j.decision == "human_only")
    );

    // Same-model, different-state comparison must NOT mark experience/state shifts as model drift.
    let state_key = lina_core::voice::blind::BlindKey {
        comparison_kind: ComparisonKind::SameModelDifferentState,
        ..key
    };
    let state_scores = BlindScores {
        comparison_kind: ComparisonKind::SameModelDifferentState,
        ..scores
    };
    let state_report = score_blind(&set, &baseline, &current, &state_key, &state_scores).unwrap();
    assert_eq!(state_report.drift_reading, "state_change_not_drift");
}

#[test]
fn prepare_files_refuses_replies_or_output_inside_a_git_checkout_while_allowing_repo_set() {
    let tmp = TempDir::new("repo-guard");
    let repo = tmp.0.join("repo");
    let replies = repo.join("replies");
    let out = tmp.0.join("out");
    fs::create_dir_all(&replies).unwrap();
    fs::write(repo.join(".git"), "gitdir: elsewhere\n").unwrap();
    let err = prepare_files(
        &fixture_dir(),
        &replies,
        &out,
        ComparisonKind::SameStateDifferentModel,
        Some(1),
    )
    .unwrap_err();
    assert!(err.to_string().contains("inside the repository"), "{err}");

    let outside_replies = tmp.0.join("replies");
    let set = read_set(&fixture_dir()).unwrap();
    fs::create_dir_all(&outside_replies).unwrap();
    let bundle = mock_bundle("b1", "family-a", &set, good_reply);
    fs::write(
        outside_replies.join("baseline.json"),
        serde_json::to_string(&bundle).unwrap(),
    )
    .unwrap();
    fs::write(
        outside_replies.join("current.json"),
        serde_json::to_string(&bundle).unwrap(),
    )
    .unwrap();
    prepare_files(
        &fixture_dir(),
        &outside_replies,
        &out,
        ComparisonKind::SameStateDifferentModel,
        Some(7),
    )
    .unwrap();
    assert!(out.join("packet.json").is_file());
    assert!(out.join("worksheet.md").is_file());
    assert!(out.join("key.json").is_file());

    let err_out = prepare_files(
        &fixture_dir(),
        &outside_replies,
        &repo.join("out"),
        ComparisonKind::SameStateDifferentModel,
        Some(1),
    )
    .unwrap_err();
    assert!(
        err_out.to_string().contains("inside the repository"),
        "{err_out}"
    );

    // Confirm repo-held invented set passes while a reply bundle inside the checkout is rejected.
    let mut bad_sits = BTreeSet::new();
    for s in &set.situations {
        bad_sits.insert(s.category);
    }
    assert!(bad_sits.contains(&SituationCategory::Goodbye));
    assert!(bad_sits.contains(&SituationCategory::CounterexampleReset));
}
