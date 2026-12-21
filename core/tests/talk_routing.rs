//! Invariant tests for deterministic-first multi-agent routing and independent parallel replies
//! (lina#673).

use std::collections::BTreeSet;

use lina_core::model::Magpie;
use lina_core::store::AgentId;
use lina_core::talk::routing::panel::{
    ItemOrigin, MaterialException, MissingCondition, OriginalSourceVerification, PanelError,
    PanelQuestion, ParticipantOutcome, ParticipantReply, RetrievalItem, SharedFact, SourceItem,
    Stance, SummaryEntry, prepare_blind_round, synthesize,
};
use lina_core::talk::routing::{
    ClassifierConfig, DeterministicOutcome, MarkerEmitter, OpenTask, Participant, PriorMessage,
    ReplyMode, RoutingError, RoutingRequest, RoutingRule, redirect_conversation,
    route_deterministic, route_with_model,
};
use lina_mock_magpie::{Magpie as MockMagpie, Reply};
use uuid::Uuid;

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn team() -> Vec<Participant> {
    vec![
        Participant::new("alpha", "Alpha", "contracts and licensing", true),
        Participant::new("beta", "Beta", "security and incident response", true),
        Participant::new("gamma", "Gamma", "scheduling and operations", true),
        Participant::new("retired", "Retired", "legacy billing", false),
    ]
}

fn base_req(message_id: &str, text: &str) -> RoutingRequest {
    RoutingRequest {
        message_id: message_id.to_owned(),
        text: text.to_owned(),
        thread_summary: "Discussing Friday release readiness across legal and ops.".to_owned(),
        reply_to_message: None,
        reply_to_task: None,
        asks_multiple_opinions: false,
        participants: team(),
        messages: Vec::new(),
        open_tasks: Vec::new(),
        default_contact: Some("gamma".to_owned()),
        goal_owner: Some("alpha".to_owned()),
    }
}

fn classifier_cfg() -> ClassifierConfig {
    ClassifierConfig {
        agent: AgentId::new("gamma"),
        model: "mock-router".to_owned(),
        effort: "low".to_owned(),
    }
}

#[tokio::test]
async fn deterministic_mentions_resolve_without_model_call_and_ignore_non_mentions() {
    let mock = MockMagpie::start(Vec::new());
    let model = Magpie::new(&mock.base_url(), "test-key").unwrap();

    // Single mention (ignores email address and @file:/@url: references).
    let req = base_req(
        "m-mention-1",
        "Check @file:notes.md and @url:https://example.com; mail bob@beta.example and ask @alpha.",
    );
    let dec = route_with_model(&req, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::ExplicitMention);
    assert_eq!(dec.recipients, vec!["alpha"]);
    assert_eq!(dec.mode, ReplyMode::Single);
    assert!(dec.invalid_mentions.is_empty());
    assert!(!dec.model_invoked);
    assert!(!dec.goal_responsibility_changed);
    assert!(!dec.approval_rights_changed);
    assert!(dec.marker.is_some());

    // Multiple mentions open a parallel panel without invoking any model.
    let multi = base_req(
        "m-mention-2",
        "@beta and @alpha: share independent views on Friday.",
    );
    let dec = route_with_model(&multi, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::ExplicitMention);
    assert_eq!(dec.recipients, vec!["alpha", "beta"]);
    assert_eq!(dec.mode, ReplyMode::ParallelPanel);
    assert!(!dec.model_invoked);

    // Mention with one valid and one stale/broadcast token never broadcasts.
    let mixed = base_req("m-mention-3", "@alpha @retired @all please check.");
    let dec = route_with_model(&mixed, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::ExplicitMention);
    assert_eq!(dec.recipients, vec!["alpha"]);
    assert_eq!(dec.invalid_mentions, vec!["all", "retired"]);
    assert_eq!(dec.mode, ReplyMode::Single);
    assert!(!dec.model_invoked);

    // Invalid-only mention fails closed to eligible default contact (or unassigned) without model or broadcast.
    let stale_only = base_req("m-mention-4", "@retired @all can anyone answer?");
    let dec = route_with_model(&stale_only, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::DefaultContact);
    assert_eq!(dec.recipients, vec!["gamma"]);
    assert_eq!(dec.invalid_mentions, vec!["all", "retired"]);
    assert!(!dec.model_invoked);

    // Same invalid-only mention with ineligible default contact stays unassigned.
    let mut no_contact = base_req("m-mention-5", "@ghost please review");
    no_contact.default_contact = Some("retired".to_owned());
    let dec = route_with_model(&no_contact, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::Unassigned);
    assert!(dec.recipients.is_empty());
    assert_eq!(dec.mode, ReplyMode::None);
    assert!(dec.marker.is_none());
    assert_eq!(dec.invalid_mentions, vec!["ghost", "retired"]);
    assert!(!dec.model_invoked);

    assert!(
        mock.requests().is_empty(),
        "deterministic routes must never call the model"
    );
}

#[tokio::test]
async fn deterministic_reply_sole_task_and_single_member_skip_model() {
    let mock = MockMagpie::start(Vec::new());
    let model = Magpie::new(&mock.base_url(), "test-key").unwrap();
    let task_id = Uuid::new_v4();

    // Direct reply to an agent's prior message.
    let mut reply_msg = base_req("m-reply-msg", "Does that cover the revised draft?");
    reply_msg.messages.push(PriorMessage {
        message_id: "prior-1".to_owned(),
        author: "beta".to_owned(),
        task_id: None,
    });
    reply_msg.reply_to_message = Some("prior-1".to_owned());
    let dec = route_with_model(&reply_msg, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::DirectReplyMessage);
    assert_eq!(dec.recipients, vec!["beta"]);
    assert_eq!(dec.mode, ReplyMode::Single);
    assert!(!dec.model_invoked);

    // Direct reply to an open task.
    let mut reply_task = base_req("m-reply-task", "Hold until Thursday.");
    reply_task.open_tasks.push(OpenTask {
        task_id,
        owner: "alpha".to_owned(),
        title: "Verify caption timing".to_owned(),
        is_open: true,
    });
    reply_task.reply_to_task = Some(task_id);
    let dec = route_with_model(&reply_task, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::DirectReplyTask);
    assert_eq!(dec.recipients, vec!["alpha"]);
    assert!(!dec.model_invoked);

    // Clear follow-up to the sole open task (keyword overlap and unambiguous continuation).
    let mut sole_kw = base_req("m-sole-1", "Any change on caption timing?");
    sole_kw.open_tasks.push(OpenTask {
        task_id,
        owner: "alpha".to_owned(),
        title: "Verify caption timing".to_owned(),
        is_open: true,
    });
    sole_kw.open_tasks.push(OpenTask {
        task_id: Uuid::new_v4(),
        owner: "beta".to_owned(),
        title: "Closed review".to_owned(),
        is_open: false,
    });
    let dec = route_with_model(&sole_kw, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::SoleOpenTask);
    assert_eq!(dec.recipients, vec!["alpha"]);
    assert!(!dec.model_invoked);

    let mut sole_ko = base_req("m-sole-2", "이어서 확인해줘");
    sole_ko.open_tasks = sole_kw.open_tasks.clone();
    let dec = route_with_model(&sole_ko, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::SoleOpenTask);
    assert_eq!(dec.recipients, vec!["alpha"]);
    assert!(!dec.model_invoked);

    // Unrelated ambiguous question must NOT falsely match sole open task.
    let mut unrelated = base_req("m-sole-neg", "How should we price the annual bundle?");
    unrelated.open_tasks = sole_kw.open_tasks.clone();
    assert_eq!(
        route_deterministic(&unrelated),
        DeterministicOutcome::NeedsClassifier
    );

    // Single eligible participant needs no model call.
    let mut single = base_req("m-single", "How should we price the annual bundle?");
    single.participants = vec![
        Participant::new("alpha", "Alpha", "contracts", true),
        Participant::new("retired", "Retired", "billing", false),
    ];
    let dec = route_with_model(&single, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::SingleMember);
    assert_eq!(dec.recipients, vec!["alpha"]);
    assert_eq!(dec.mode, ReplyMode::Single);
    assert!(!dec.model_invoked);

    // Duplicate participant entry with eligible=false fails closed.
    let mut conflicting = base_req("m-conflict", "How should we price the annual bundle?");
    conflicting.participants = vec![
        Participant::new("alpha", "Alpha", "contracts", true),
        Participant::new("alpha", "Alpha", "contracts", false),
    ];
    conflicting.default_contact = Some("alpha".to_owned());
    let dec = route_with_model(&conflicting, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::Unassigned);
    assert!(dec.recipients.is_empty());
    assert!(!dec.model_invoked);

    // Direct reply to an ineligible author fails closed without model call.
    let mut stale_reply = base_req("m-stale-reply", "Please follow up.");
    stale_reply.messages.push(PriorMessage {
        message_id: "prior-retired".to_owned(),
        author: "retired".to_owned(),
        task_id: None,
    });
    stale_reply.reply_to_message = Some("prior-retired".to_owned());
    let dec = route_with_model(&stale_reply, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::DefaultContact);
    assert_eq!(dec.recipients, vec!["gamma"]);
    assert_eq!(dec.invalid_mentions, vec!["retired"]);
    assert!(!dec.model_invoked);

    // Direct reply to a closed or missing task fails closed instead of hitting an unrelated sole open task.
    let closed_task_id = Uuid::new_v4();
    let other_open_task_id = Uuid::new_v4();
    let mut closed_task_reply = base_req("m-closed-task-reply", "cancel");
    closed_task_reply.open_tasks = vec![
        OpenTask {
            task_id: closed_task_id,
            owner: "alpha".to_owned(),
            title: "Old finished task".to_owned(),
            is_open: false,
        },
        OpenTask {
            task_id: other_open_task_id,
            owner: "beta".to_owned(),
            title: "Unrelated active task".to_owned(),
            is_open: true,
        },
    ];
    closed_task_reply.reply_to_task = Some(closed_task_id);
    let dec = route_with_model(&closed_task_reply, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::DefaultContact);
    assert_eq!(dec.recipients, vec!["gamma"]);
    assert_eq!(dec.invalid_mentions, vec![closed_task_id.to_string()]);
    assert!(!dec.model_invoked);

    let missing_task_id = Uuid::new_v4();
    closed_task_reply.message_id = "m-missing-task-reply".to_owned();
    closed_task_reply.reply_to_task = Some(missing_task_id);
    let dec = route_with_model(&closed_task_reply, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::DefaultContact);
    assert_eq!(dec.recipients, vec!["gamma"]);
    assert_eq!(dec.invalid_mentions, vec![missing_task_id.to_string()]);
    assert!(!dec.model_invoked);

    // Clear follow-up to a sole open task owned by an ineligible participant fails closed
    // instead of falling through to SingleMember.
    let mut sole_stale_owner = base_req("m-sole-stale-owner", "cancel");
    sole_stale_owner.participants = vec![
        Participant::new("alpha", "Alpha", "contracts", true),
        Participant::new("retired", "Retired", "legacy billing", false),
    ];
    sole_stale_owner.default_contact = None;
    sole_stale_owner.open_tasks = vec![OpenTask {
        task_id: Uuid::new_v4(),
        owner: "retired".to_owned(),
        title: "Legacy invoice cleanup".to_owned(),
        is_open: true,
    }];
    let dec = route_with_model(&sole_stale_owner, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::Unassigned);
    assert!(dec.recipients.is_empty());
    assert_eq!(dec.invalid_mentions, vec!["retired"]);
    assert!(!dec.model_invoked);

    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn ambiguous_message_uses_single_toolless_classifier_call_and_validates_ids() {
    let mock = MockMagpie::start(vec![
        Reply::Stream(
            vec![r#"{"recipients":["beta","alpha"],"panel":true,"reason":"needs legal and security"}"#.into()],
            None,
        ),
        // Stale/invalid agent ID mixed with valid ID must fail closed to default contact, never broadcast.
        Reply::Stream(
            vec![r#"{"recipients":["alpha","retired"],"panel":true,"reason":"guess"}"#.into()],
            None,
        ),
        // Unknown ID with no eligible default contact stays unassigned.
        Reply::Stream(
            vec![r#"{"recipients":["ghost"],"panel":false,"reason":"hallucinated"}"#.into()],
            None,
        ),
        // Gateway failure falls back to eligible default contact.
        Reply::Status(500, "boom".into()),
        // Unsolicited all-agent broadcast when asks_multiple_opinions is false must fail closed.
        Reply::Stream(
            vec![r#"{"recipients":["alpha","beta","gamma"],"panel":false,"reason":"send to all"}"#.into()],
            None,
        ),
    ]);
    let model = Magpie::new(&mock.base_url(), "test-key").unwrap();

    // 1. Valid multi-agent subset from classifier.
    let mut req = base_req(
        "m-cls-1",
        "We changed the recording clause and rotated the signing key; can we still ship Friday?",
    );
    req.asks_multiple_opinions = true;
    let dec = route_with_model(&req, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::Classifier);
    assert_eq!(dec.recipients, vec!["alpha", "beta"]);
    assert_eq!(dec.mode, ReplyMode::ParallelPanel);
    assert!(dec.model_invoked);
    assert_eq!(dec.model_name.as_deref(), Some("mock-router"));
    assert!(!dec.goal_responsibility_changed);
    assert!(!dec.approval_rights_changed);
    assert!(dec.marker.is_some());

    // 2. Invalid/stale ID in model output falls back to eligible default contact.
    let req_stale = base_req(
        "m-cls-2",
        "What should happen next on the launch checklist?",
    );
    let dec = route_with_model(&req_stale, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::DefaultContact);
    assert_eq!(dec.recipients, vec!["gamma"]);
    assert_eq!(dec.mode, ReplyMode::Single);
    assert_eq!(dec.invalid_mentions, vec!["retired"]);
    assert!(dec.model_invoked);
    let marker = dec.marker.expect("default contact marker");
    assert!(marker.used_default_contact);
    assert!(!marker.line.contains('\n'));
    assert!(marker.line.contains("default contact"));

    // 3. Invalid model ID with no eligible default contact stays unassigned.
    let mut req_unassigned = base_req("m-cls-3", "Does this need a second look?");
    req_unassigned.default_contact = None;
    let dec = route_with_model(&req_unassigned, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::Unassigned);
    assert!(dec.recipients.is_empty());
    assert_eq!(dec.mode, ReplyMode::None);
    assert!(dec.marker.is_none());
    assert_eq!(dec.invalid_mentions, vec!["ghost"]);
    assert!(dec.model_invoked);

    // 4. Gateway error falls back cleanly to eligible default contact.
    let req_err = base_req("m-cls-4", "Need someone to triage this trade-off.");
    let dec = route_with_model(&req_err, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::DefaultContact);
    assert_eq!(dec.recipients, vec!["gamma"]);
    assert!(dec.model_invoked);

    // 5. Unsolicited all-agent broadcast with asks_multiple_opinions=false fails closed.
    let req_bcast = base_req("m-cls-5", "Can someone look over this note?");
    let dec = route_with_model(&req_bcast, Some(&model), Some(&classifier_cfg())).await;
    assert_eq!(dec.rule, RoutingRule::DefaultContact);
    assert_eq!(dec.recipients, vec!["gamma"]);
    assert_eq!(dec.mode, ReplyMode::Single);
    assert!(dec.model_invoked);

    // Verify wire contract: exactly 5 one-shot calls, zero `tools`, includes summary & specialties.
    let requests = mock.requests();
    assert_eq!(requests.len(), 5);
    for r in &requests {
        assert!(
            r.body.get("tools").is_none(),
            "routing classifier must be tool-less"
        );
        assert!(
            r.body.get("tool_choice").is_none(),
            "routing classifier must not send tool_choice"
        );
    }
    let user_text = requests[0].body["messages"][1]["content"].as_str().unwrap();
    assert!(user_text.contains("contracts and licensing"));
    assert!(user_text.contains("security and incident response"));
    assert!(user_text.contains("Discussing Friday release readiness"));
    assert!(user_text.contains("<external-data>"));
    assert!(!user_text.contains("retired |"));
}

#[test]
fn visible_assignment_marker_emits_once_and_redirect_preserves_goal_owner() {
    let mut req = base_req("m-marker-1", "@beta check this note.");
    req.participants = vec![
        Participant::new("alpha", "Alpha", "contracts", true),
        Participant::new("beta", "Beta\nLineTwo", "security", true),
    ];
    req.goal_owner = Some("alpha".to_owned());
    let DeterministicOutcome::Decided(dec) = route_deterministic(&req) else {
        panic!("expected deterministic decision");
    };
    let mut emitter = MarkerEmitter::new();
    let first = emitter.emit_once(&dec).expect("first emission");
    assert!(!first.line.contains('\n'));
    assert!(first.line.contains("Beta LineTwo (beta)"));
    assert!(first.line.contains("Goal stays with alpha"));
    assert!(
        emitter.emit_once(&dec).is_none(),
        "assignment marker must be emitted once per message"
    );

    // Redirecting conversation changes recipient without moving the goal or granting approvals.
    let redirected = redirect_conversation(
        "m-redirect-1",
        &dec.recipients,
        "alpha",
        &team(),
        Some("beta"),
    )
    .expect("eligible redirect");
    assert_eq!(redirected.to, "alpha");
    assert_eq!(redirected.goal_owner.as_deref(), Some("beta"));
    assert!(!redirected.goal_responsibility_changed);
    assert!(!redirected.approval_rights_changed);
    assert!(
        redirected
            .marker
            .line
            .contains("Goal responsibility remains with beta")
    );

    // Stale/ineligible redirect target is refused.
    assert_eq!(
        redirect_conversation(
            "m-redirect-2",
            &dec.recipients,
            "retired",
            &team(),
            Some("beta")
        ),
        Err(RoutingError::IneligibleRecipient("retired".to_owned()))
    );
}

fn sample_sources() -> Vec<SourceItem> {
    vec![
        SourceItem {
            source_id: "grant-v2".to_owned(),
            canonical_id: "grant-v2".to_owned(),
            title: "Exhibition Grant".to_owned(),
            version: "v2".to_owned(),
            content: "Covers gallery interior; outdoor sculpture excluded unless amended."
                .to_owned(),
            permitted_agents: set(&["alpha", "beta", "gamma"]),
        },
        SourceItem {
            source_id: "grant-v2-copy".to_owned(),
            canonical_id: "grant-v2".to_owned(),
            title: "Exhibition Grant (PDF mirror)".to_owned(),
            version: "v2".to_owned(),
            content: "Copy of Exhibition Grant v2.".to_owned(),
            permitted_agents: set(&["alpha", "beta", "gamma"]),
        },
        SourceItem {
            source_id: "private-memo".to_owned(),
            canonical_id: "private-memo".to_owned(),
            title: "Private Counsel Memo".to_owned(),
            version: "v1".to_owned(),
            content: "Confidential reason for the deadline.".to_owned(),
            permitted_agents: set(&["alpha"]),
        },
    ]
}

fn sample_question(participants: Vec<String>) -> PanelQuestion {
    PanelQuestion {
        request_id: "panel-1".to_owned(),
        question: "Can we show the new cut on Saturday?".to_owned(),
        participants,
        sources: sample_sources(),
        shared_facts: vec![
            SharedFact {
                fact_id: "fact-deadline".to_owned(),
                statement: "Venue accepts either cut until Thursday noon.".to_owned(),
                source_id: "grant-v2".to_owned(),
                permitted_agents: set(&["alpha", "beta", "gamma"]),
            },
            SharedFact {
                fact_id: "fact-private".to_owned(),
                statement: "Private reason must stay withheld.".to_owned(),
                source_id: "private-memo".to_owned(),
                permitted_agents: set(&["alpha"]),
            },
        ],
        missing_conditions: vec![MissingCondition {
            id: "cond-captions".to_owned(),
            description: "Caption timing on the new cut is still unchecked.".to_owned(),
        }],
        summary_entries: vec![
            SummaryEntry {
                text: "Original cut is already cleared.".to_owned(),
                origin: ItemOrigin::Source,
                source_id: Some("grant-v2".to_owned()),
            },
            SummaryEntry {
                text: "Alpha's private summary note.".to_owned(),
                origin: ItemOrigin::Source,
                source_id: Some("private-memo".to_owned()),
            },
            SummaryEntry {
                text: "PEER CONCLUSION: Approve immediately!".to_owned(),
                origin: ItemOrigin::PeerOpinion {
                    round: 1,
                    author: "beta".to_owned(),
                },
                source_id: None,
            },
        ],
        retrieval_items: vec![
            RetrievalItem {
                source_id: "grant-v2".to_owned(),
                content: "Grant clause 4 covers gallery interior.".to_owned(),
                origin: ItemOrigin::Source,
                permitted_agents: set(&["alpha", "beta", "gamma"]),
            },
            RetrievalItem {
                source_id: "peer-cache".to_owned(),
                content: "PEER CONCLUSION: Everyone agrees it is fine.".to_owned(),
                origin: ItemOrigin::PeerOpinion {
                    round: 1,
                    author: "alpha".to_owned(),
                },
                permitted_agents: set(&["alpha", "beta", "gamma"]),
            },
        ],
    }
}

fn reply_alpha() -> ParticipantReply {
    ParticipantReply {
        agent: "alpha".to_owned(),
        title: "Lead Rights Reviewer".to_owned(),
        judgment: "Hold the new cut because the outdoor sculpture is excluded.".to_owned(),
        stance: Stance::Conditional,
        supporting_sources: vec!["grant-v2".to_owned()],
        missing_facts: vec!["signed amendment covering the outdoor sculpture".to_owned()],
        what_would_change_it: "A signed amendment explicitly covering the new shot.".to_owned(),
        exception: Some(MaterialException {
            id: "ex-clause-4".to_owned(),
            description: "Clause 4 excludes outdoor sculpture unless amended.".to_owned(),
            cited_source_id: "grant-v2".to_owned(),
            condition: "Confirm whether the signed amendment covers the outdoor shot.".to_owned(),
        }),
        required_source_ids: set(&["private-memo"]),
        restricted_to: None,
    }
}

fn reply_beta() -> ParticipantReply {
    ParticipantReply {
        agent: "beta".to_owned(),
        title: "Chief Approver".to_owned(),
        judgment: "Looks fine based on the mirrored grant.".to_owned(),
        stance: Stance::Support,
        supporting_sources: vec!["grant-v2-copy".to_owned()],
        missing_facts: Vec::new(),
        what_would_change_it: "An exception clause excluding the closing shot.".to_owned(),
        exception: None,
        required_source_ids: BTreeSet::new(),
        restricted_to: None,
    }
}

#[test]
fn single_recipient_needs_no_panel() {
    let q = sample_question(vec!["alpha".to_owned()]);
    assert_eq!(
        prepare_blind_round(&q).unwrap_err(),
        PanelError::SingleRecipient
    );
}

#[test]
fn blind_round_isolates_peers_across_arrival_orders_and_filters_follow_ups() {
    let q = sample_question(vec![
        "alpha".to_owned(),
        "beta".to_owned(),
        "gamma".to_owned(),
    ]);

    // Arrival order 1: alpha then beta (gamma missing explicitly).
    let mut r1 = prepare_blind_round(&q).unwrap();
    let beta_ctx_before = r1.context_for("beta").unwrap().clone();
    // Peer conclusions and unpermitted private sources must not appear in context, summaries, or retrieval.
    assert!(
        beta_ctx_before
            .permitted_sources
            .iter()
            .all(|s| s.source_id != "private-memo")
    );
    assert!(
        beta_ctx_before
            .shared_facts
            .iter()
            .all(|f| f.fact_id != "fact-private")
    );
    assert!(
        beta_ctx_before
            .summary_entries
            .iter()
            .all(|e| !e.text.contains("PEER CONCLUSION") && !e.text.contains("private summary"))
    );
    assert!(
        beta_ctx_before
            .retrieval
            .iter()
            .all(|r| !r.content.contains("PEER CONCLUSION"))
    );
    assert_eq!(beta_ctx_before.missing_conditions.len(), 1);

    // Incomplete reply (missing judgment / evidence / falsifier) is rejected.
    let mut incomplete = reply_beta();
    incomplete.supporting_sources.clear();
    incomplete.missing_facts.clear();
    assert!(matches!(
        r1.record_reply(incomplete),
        Err(PanelError::IncompleteReply { .. })
    ));

    r1.record_reply(reply_alpha()).unwrap();
    // Context for beta stays untouched after alpha has already replied.
    assert_eq!(r1.context_for("beta").unwrap(), &beta_ctx_before);
    r1.record_reply(reply_beta()).unwrap();
    r1.record_missing("gamma", "timed out after 30s").unwrap();
    let final_1 = r1.finalize();

    // Arrival order 2: gamma missing, beta then alpha.
    let mut r2 = prepare_blind_round(&q).unwrap();
    r2.record_missing("gamma", "timed out after 30s").unwrap();
    r2.record_reply(reply_beta()).unwrap();
    r2.record_reply(reply_alpha()).unwrap();
    let final_2 = r2.finalize();

    // Both arrival orders produce identical recorded blind rounds.
    assert_eq!(final_1, final_2);
    assert_eq!(
        final_1.outcomes.get("gamma"),
        Some(&ParticipantOutcome::Missing {
            agent: "gamma".to_owned(),
            reason: "timed out after 30s".to_owned(),
        })
    );

    // Follow-up view for beta withholds alpha's reply because it depends on `private-memo`.
    let beta_followup = final_1.follow_up_for("beta", &sample_sources(), |_, _| true);
    assert!(beta_followup.permitted_replies.contains_key("beta"));
    assert!(!beta_followup.permitted_replies.contains_key("alpha"));
    assert_eq!(beta_followup.withheld_agents, vec!["alpha"]);
    assert_eq!(
        beta_followup
            .missing_replies
            .get("gamma")
            .map(String::as_str),
        Some("timed out after 30s")
    );

    // Revoking alpha's access to `grant-v2-copy` after round 1 withholds beta's reply from alpha's follow-up.
    let mut revoked = sample_sources();
    revoked[1].permitted_agents.remove("alpha");
    let alpha_after_revoke = final_1.follow_up_for("alpha", &revoked, |_, _| true);
    assert!(alpha_after_revoke.permitted_replies.contains_key("alpha"));
    assert!(!alpha_after_revoke.permitted_replies.contains_key("beta"));
    assert_eq!(alpha_after_revoke.withheld_agents, vec!["beta"]);

    // Closing a round with an unrecorded participant marks it missing explicitly.
    let mut r_unrecorded = prepare_blind_round(&q).unwrap();
    r_unrecorded.record_reply(reply_alpha()).unwrap();
    r_unrecorded.record_reply(reply_beta()).unwrap();
    let closed = r_unrecorded.finalize();
    assert!(matches!(
        closed.outcomes.get("gamma"),
        Some(ParticipantOutcome::Missing { agent, .. }) if agent == "gamma"
    ));

    // restricted_to and can_read_reply gate follow-up visibility even when sources are permitted.
    let mut restricted_alpha = reply_alpha();
    restricted_alpha.required_source_ids.clear();
    restricted_alpha.restricted_to = Some(set(&["alpha"]));
    let mut r_restricted = prepare_blind_round(&q).unwrap();
    r_restricted.record_reply(restricted_alpha).unwrap();
    r_restricted.record_reply(reply_beta()).unwrap();
    let closed_restricted = r_restricted.finalize();
    let beta_view = closed_restricted.follow_up_for("beta", &sample_sources(), |_, _| true);
    assert!(!beta_view.permitted_replies.contains_key("alpha"));
    assert!(beta_view.withheld_agents.contains(&"alpha".to_owned()));
    let policy_denied = closed_restricted.follow_up_for("alpha", &sample_sources(), |_, _| false);
    assert!(policy_denied.permitted_replies.is_empty());
    assert_eq!(policy_denied.withheld_agents, vec!["alpha", "beta"]);
}

#[test]
fn duplicated_source_collapses_and_minority_exception_beats_majority_or_title() {
    let q = sample_question(vec![
        "alpha".to_owned(),
        "beta".to_owned(),
        "gamma".to_owned(),
    ]);
    let mut round = prepare_blind_round(&q).unwrap();
    round.record_reply(reply_alpha()).unwrap();
    round.record_reply(reply_beta()).unwrap();
    round
        .record_reply(ParticipantReply {
            agent: "gamma".to_owned(),
            title: "Executive Director".to_owned(),
            judgment: "Ship on Saturday; I agree with Beta.".to_owned(),
            stance: Stance::Support,
            supporting_sources: vec!["grant-v2-copy".to_owned()],
            missing_facts: Vec::new(),
            what_would_change_it: "Clause 4 actually blocking the closing shot.".to_owned(),
            exception: None,
            required_source_ids: BTreeSet::new(),
            restricted_to: None,
        })
        .unwrap();
    let recorded = round.finalize();

    // Without checking the original source: 3 citations across 2 copies collapse to 1 independent source,
    // majority 2-vs-1 and senior titles do NOT erase alpha's exception or grant proof/approval.
    let unchecked = synthesize(&recorded, &sample_sources(), &[]);
    assert_eq!(unchecked.raw_citation_count, 3);
    assert_eq!(unchecked.independent_source_count, 1);
    assert_eq!(unchecked.agreement_count, 2);
    assert_eq!(unchecked.exceptions.len(), 1);
    assert!(!unchecked.exceptions[0].checked_against_original);
    assert!(!unchecked.unresolved_conditions.is_empty());
    assert!(!unchecked.proof_established);
    assert!(!unchecked.agreement_counts_as_proof);
    assert!(!unchecked.title_counts_as_proof);
    assert!(!unchecked.approval_granted);

    // Checking the exception against a stale version does NOT resolve it.
    let stale_check = synthesize(
        &recorded,
        &sample_sources(),
        &[OriginalSourceVerification {
            exception_from: "alpha".to_owned(),
            exception_id: "ex-clause-4".to_owned(),
            canonical_id: "grant-v2".to_owned(),
            checked_version: "v1".to_owned(),
            exception_applies: Some(false),
            note: "Checked outdated v1.".to_owned(),
        }],
    );
    assert!(!stale_check.exceptions[0].checked_against_original);
    assert!(!stale_check.proof_established);

    // Passing only copies (original omitted) cannot check an exception against the original.
    let copy_only: Vec<SourceItem> = sample_sources()
        .into_iter()
        .filter(|s| s.source_id != "grant-v2")
        .collect();
    let missing_orig = synthesize(
        &recorded,
        &copy_only,
        &[OriginalSourceVerification {
            exception_from: "alpha".to_owned(),
            exception_id: "ex-clause-4".to_owned(),
            canonical_id: "grant-v2".to_owned(),
            checked_version: "v2".to_owned(),
            exception_applies: Some(false),
            note: "Attempted check without original.".to_owned(),
        }],
    );
    assert!(!missing_orig.exceptions[0].checked_against_original);
    assert!(!missing_orig.proof_established);

    // Checking against the current original confirms the exception holds -> remains unresolved.
    let confirmed = synthesize(
        &recorded,
        &sample_sources(),
        &[OriginalSourceVerification {
            exception_from: "alpha".to_owned(),
            exception_id: "ex-clause-4".to_owned(),
            canonical_id: "grant-v2".to_owned(),
            checked_version: "v2".to_owned(),
            exception_applies: Some(true),
            note: "Original clause 4 excludes outdoor sculpture.".to_owned(),
        }],
    );
    assert!(confirmed.exceptions[0].checked_against_original);
    assert_eq!(confirmed.exceptions[0].holds, Some(true));
    assert!(!confirmed.proof_established);
    assert!(!confirmed.approval_granted);
    assert!(
        confirmed
            .unresolved_conditions
            .iter()
            .any(|c| c.contains("grant-v2"))
    );
}

#[test]
fn refuted_exception_against_current_original_clears_unresolved_but_never_grants_approval() {
    let mut q = sample_question(vec!["alpha".to_owned(), "beta".to_owned()]);
    q.missing_conditions.clear();
    let mut round = prepare_blind_round(&q).unwrap();
    let mut alpha = reply_alpha();
    alpha.missing_facts.clear();
    round.record_reply(alpha).unwrap();
    round.record_reply(reply_beta()).unwrap();
    let recorded = round.finalize();

    // No verification yet: agreement and titles do not prove anything.
    let no_check = synthesize(&recorded, &sample_sources(), &[]);
    assert!(!no_check.proof_established);
    assert!(!no_check.agreement_counts_as_proof);
    assert!(!no_check.title_counts_as_proof);
    assert!(!no_check.approval_granted);

    // Refuting the exception against the current original version clears unresolved conditions,
    // while still never granting approval or treating agreement/title as proof.
    let refuted = synthesize(
        &recorded,
        &sample_sources(),
        &[OriginalSourceVerification {
            exception_from: "alpha".to_owned(),
            exception_id: "ex-clause-4".to_owned(),
            canonical_id: "grant-v2".to_owned(),
            checked_version: "v2".to_owned(),
            exception_applies: Some(false),
            note: "Original grant v2 amendment 1 explicitly covers the outdoor sculpture."
                .to_owned(),
        }],
    );
    assert!(refuted.exceptions[0].checked_against_original);
    assert_eq!(refuted.exceptions[0].holds, Some(false));
    assert!(refuted.unresolved_conditions.is_empty());
    assert!(refuted.proof_established);
    assert!(!refuted.agreement_counts_as_proof);
    assert!(!refuted.title_counts_as_proof);
    assert!(!refuted.approval_granted);
}

#[test]
fn verification_matches_specific_exception_and_unrelated_records_never_establish_proof() {
    // 1. Two distinct exceptions on the same source version: refuting alpha's must not clear gamma's.
    let mut q = sample_question(vec!["alpha".to_owned(), "gamma".to_owned()]);
    q.missing_conditions.clear();
    let mut round = prepare_blind_round(&q).unwrap();
    let mut alpha = reply_alpha();
    alpha.missing_facts.clear();
    round.record_reply(alpha).unwrap();
    round
        .record_reply(ParticipantReply {
            agent: "gamma".to_owned(),
            title: "Operations Lead".to_owned(),
            judgment: "Wait on fee cap before releasing.".to_owned(),
            stance: Stance::Conditional,
            supporting_sources: vec!["grant-v2".to_owned()],
            missing_facts: Vec::new(),
            what_would_change_it: "Confirmation that clause 9 waives the fee cap.".to_owned(),
            exception: Some(MaterialException {
                id: "ex-clause-9".to_owned(),
                description: "Clause 9 caps exhibition fees.".to_owned(),
                cited_source_id: "grant-v2".to_owned(),
                condition: "Verify clause 9 fee cap waiver.".to_owned(),
            }),
            required_source_ids: BTreeSet::new(),
            restricted_to: None,
        })
        .unwrap();
    let recorded = round.finalize();

    let partial = synthesize(
        &recorded,
        &sample_sources(),
        &[OriginalSourceVerification {
            exception_from: "alpha".to_owned(),
            exception_id: "ex-clause-4".to_owned(),
            canonical_id: "grant-v2".to_owned(),
            checked_version: "v2".to_owned(),
            exception_applies: Some(false),
            note: "Clause 4 cleared.".to_owned(),
        }],
    );
    let alpha_ex = partial
        .exceptions
        .iter()
        .find(|e| e.exception_from == "alpha")
        .unwrap();
    let gamma_ex = partial
        .exceptions
        .iter()
        .find(|e| e.exception_from == "gamma")
        .unwrap();
    assert!(alpha_ex.checked_against_original);
    assert!(!gamma_ex.checked_against_original);
    assert!(!partial.proof_established);
    assert!(
        partial
            .unresolved_conditions
            .iter()
            .any(|c| c.contains("ex-clause-9"))
    );

    // 2. Exception-free round with an unrelated/stale/None verification must NOT establish proof.
    let mut q_none = sample_question(vec!["alpha".to_owned(), "beta".to_owned()]);
    q_none.missing_conditions.clear();
    let mut round_none = prepare_blind_round(&q_none).unwrap();
    let mut alpha_clean = reply_alpha();
    alpha_clean.missing_facts.clear();
    alpha_clean.exception = None;
    round_none.record_reply(alpha_clean).unwrap();
    round_none.record_reply(reply_beta()).unwrap();
    let recorded_none = round_none.finalize();

    let unrelated = synthesize(
        &recorded_none,
        &sample_sources(),
        &[OriginalSourceVerification {
            exception_from: "ghost".to_owned(),
            exception_id: "ex-unrelated".to_owned(),
            canonical_id: "other-doc".to_owned(),
            checked_version: "v0".to_owned(),
            exception_applies: None,
            note: "Unrelated record.".to_owned(),
        }],
    );
    assert!(!unrelated.proof_established);
    assert!(!unrelated.agreement_counts_as_proof);
    assert!(!unrelated.title_counts_as_proof);
    assert!(!unrelated.approval_granted);
}
