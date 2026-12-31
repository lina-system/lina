// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use lina_api::{LinaCoreService, Review, WorkError};
use lina_goals::sdk::*;
use lina_identity::sdk::{Actor, AgentId, PersonId};
use lina_permissions::sdk as permit;
use lina_talk::sdk::{Draft, Place, Thread, TurnState};
use lina_vault::sdk as vault;
use std::time::UNIX_EPOCH;

fn setup() -> (LinaCoreService, AgentId) {
    let mut app = LinaCoreService::default();
    let agent = AgentId::new("planner").unwrap();
    app.agents
        .add(&Actor::Owner, agent.clone(), "Planner", "")
        .unwrap();
    (app, agent)
}

#[test]
fn drafts_survive_a_refused_token_but_cannot_follow_a_switch() {
    let (mut app, _) = setup();
    let place = Place::Conversation(9);
    app.drafts.sign_in(1);
    assert!(app.drafts.save(
        1,
        place,
        Draft {
            text: "quote".into(),
            position: 3,
            version: 1
        }
    ));
    app.drafts.deny_token();
    assert!(app.drafts.restore(place, |_, _| true).is_none());
    app.drafts.sign_in(1);
    let draft = app.drafts.restore(place, |id, _| id == 1).unwrap();
    assert_eq!((draft.text.as_str(), draft.position), ("quote", 3));
    app.drafts.sign_in(2);
    assert!(app.drafts.restore(place, |_, _| true).is_none());
}

#[test]
fn a_stale_or_expired_turn_cannot_open_work() {
    let (mut app, agent) = setup();
    let owner = PersonId::new("owner").unwrap();
    let mut thread = Thread::new(9);
    let first = thread.start("book", 10);
    let latest = thread.start("check price only", 12);
    for (turn, now) in [(first, 5), (latest, 12)] {
        assert!(matches!(
            app.open_goal(&mut thread, turn, now, &owner, &agent, vec![Step::new(1)]),
            Err(WorkError::StaleTurn)
        ));
    }
    assert_eq!(thread.turns()[1].state, TurnState::TimedOut);
}

struct Account(permit::AgentId);
impl permit::Accounts for Account {
    fn controller(&self, _: &permit::AccountId) -> Option<permit::Controller> {
        Some(permit::Controller::Agent(self.0.clone()))
    }
}

fn letter(task: &str) -> permit::OutwardAct {
    use permit::*;
    OutwardAct {
        task: TaskId::new(task).unwrap(),
        agent: AgentId::new("planner").unwrap(),
        kind: ActKind::Send,
        voice: Voice::Agent,
        account: AccountId::new("mail").unwrap(),
        target: TargetId::new("inbox").unwrap(),
        recipients: [RecipientId::new("team").unwrap()].into(),
        subject: String::new(),
        body: ContentDigest([7; 32]),
        attachments: vec![],
        material: Some(Material {
            project: ProjectId::new("trip").unwrap(),
            class: MaterialClass::new("quote").unwrap(),
            is_final: true,
        }),
    }
}

struct Offline;
impl vault::Source for Offline {
    fn read(
        &self,
        _: &vault::PersonId,
        _: &vault::CredentialId,
    ) -> Result<vault::SignInValues, vault::SourceUnavailable> {
        Ok(vault::SignInValues {
            account: vault::Secret::new(String::new()),
            password: vault::Secret::new(String::new()),
            one_time_code: None,
        })
    }
}

struct Form(vault::Site);
impl vault::SignInForm for Form {
    fn site(&self) -> Option<vault::Site> {
        Some(self.0.clone())
    }
    fn fill(&mut self, _: &vault::SignInValues) -> Result<(), vault::FillFailed> {
        Ok(())
    }
}

#[test]
fn a_turn_recovers_access_and_checks_a_delegated_result_before_delivery() {
    let (mut app, agent) = setup();
    let owner = PersonId::new("owner").unwrap();
    let site = vault::Site::new("https://quotes.example").unwrap();
    let login = Access::Login(site.as_str().into());
    let permission = Access::Permission("calendar".into());
    let mut quote = Step::new(1);
    quote.kind = StepKind::Delegated("buyer".into());
    quote.needs = vec![login.clone(), permission.clone()];
    quote.outputs.insert("price".into(), OutputType::Integer);
    let mut send = Step::new(2);
    send.after.push(1);
    send.uses.push(Input {
        step: 1,
        field: "price".into(),
        repeat_as: "sent".into(),
    });
    send.outputs.insert("sent".into(), OutputType::Integer);
    let mut thread = Thread::new(9);
    let turn = thread.start("send a quote", 15);
    let mut work = app
        .open_goal(&mut thread, turn, 3, &owner, &agent, vec![quote, send])
        .unwrap();
    assert!(matches!(thread.turns()[0].state, TurnState::Answered(_)));

    let run = work.goal.start(1).unwrap();
    work.goal.lose_access(run, login).unwrap();
    let events = work.goal.take_events();
    let [Event::Request(request), Event::Notify(alert)] = events.as_slice() else {
        panic!("expected request and alert")
    };
    assert_eq!(request, alert);
    assert_eq!(request.owner, owner.as_str());
    assert!(work.goal.take_events().is_empty());
    let holder = vault::Asker::Person(vault::PersonId::new(owner.as_str()).unwrap());
    let grant = vault::GrantId::new("once").unwrap();
    let credential = vault::CredentialId::new("quotes").unwrap();
    let mut form = Form(site.clone());
    assert_eq!(
        app.sign_in(
            &work,
            request.incident,
            &grant,
            UNIX_EPOCH,
            &Offline,
            &mut form
        ),
        Err(vault::VaultError::NoSuchGrant)
    );
    assert_eq!(work.goal.start(1), Err(Error::NotReady));
    app.vault
        .add(UNIX_EPOCH, &holder, credential.clone(), site.clone())
        .unwrap();
    app.vault
        .grant(
            UNIX_EPOCH,
            &holder,
            grant.clone(),
            vault::SignInScope {
                credential,
                site,
                agent: vault::AgentId::new("buyer").unwrap(),
                task: vault::TaskId::new(work.task()).unwrap(),
            },
        )
        .unwrap();
    app.sign_in(
        &work,
        request.incident,
        &grant,
        UNIX_EPOCH,
        &Offline,
        &mut form,
    )
    .unwrap();
    work.goal.resolve(request).unwrap();
    let run = work.goal.start(1).unwrap();
    work.goal
        .lose_access(run, Access::Login(form.0.as_str().into()))
        .unwrap();
    assert_eq!(
        app.sign_in(
            &work,
            request.incident,
            &grant,
            UNIX_EPOCH,
            &Offline,
            &mut form
        ),
        Err(vault::VaultError::NotGranted)
    );
    let events = work.goal.take_events();
    let [Event::Request(fresh), Event::Notify(_)] = events.as_slice() else {
        panic!("missing new login request")
    };
    work.goal.resolve(fresh).unwrap();
    let run = work.goal.start(1).unwrap();
    work.goal.lose_access(run, permission).unwrap();
    let events = work.goal.take_events();
    let [Event::Request(request), Event::Notify(alert)] = events.as_slice() else {
        panic!("missing access request")
    };
    assert_eq!(request, alert);
    work.goal.resolve(request).unwrap();
    let quoted = work.goal.start(1).unwrap();
    work.goal
        .report(quoted, [("price".into(), TypedOutput::Integer(42))].into())
        .unwrap();
    let run = work.goal.start(2).unwrap();
    assert_eq!(work.goal.run(run).unwrap().inputs[&1], quoted);

    let act = letter(work.task());
    let accounts = Account(act.agent.clone());
    let card = permit::ApprovalId::new("card").unwrap();
    let by = permit::Asker::OwnerCard;
    app.outbox.approve(&by, card.clone(), act.clone()).unwrap();
    let attempt = app
        .begin_send(&mut work, run, &act, Some(&card), &accounts)
        .unwrap();
    assert_eq!(
        app.outbox.approval(&card).unwrap().state(),
        permit::ApprovalState::Used
    );
    app.report_send(&mut work, &attempt, permit::Report::Unclear, Outputs::new())
        .unwrap();
    assert_eq!(work.goal.state(2), StepState::Unknown);
    assert_eq!(work.goal.start(2), Err(Error::NotReady));
    assert_eq!(
        work.goal.judge(agent.as_str(), 1, true),
        Err(Error::NotReviewable)
    );
    let material = act.material.as_ref().unwrap();
    app.outbox
        .delegate(
            &by,
            permit::DelegationId::new("trip").unwrap(),
            permit::Scope {
                agent: act.agent.clone(),
                account: act.account.clone(),
                project: material.project.clone(),
                recipients: act.recipients.clone(),
                class: material.class.clone(),
            },
        )
        .unwrap();
    assert_eq!(
        app.outbox.begin(&act, None, &accounts),
        Err(permit::Blocked::OutcomeUnknown)
    );
    let mut check = permit::ReceiverCheck {
        attempt: 1,
        account: act.account.clone(),
        finding: permit::Finding::Inconclusive,
    };
    app.reconcile(&mut work, &attempt, &check, Outputs::new())
        .unwrap();
    assert_eq!(work.goal.state(2), StepState::Unknown);
    check.finding = permit::Finding::NotAccepted;
    app.reconcile(&mut work, &attempt, &check, Outputs::new())
        .unwrap();
    let retry = work.goal.start(2).unwrap();
    assert!(matches!(
        app.begin_send(&mut work, retry, &act, Some(&card), &accounts),
        Err(WorkError::Blocked(permit::Blocked::ApprovalClosed(
            permit::ApprovalState::Used
        )))
    ));
    let retry = app
        .begin_send(&mut work, retry, &act, None, &accounts)
        .unwrap();
    app.report_send(&mut work, &retry, permit::Report::Unclear, Outputs::new())
        .unwrap();
    check.finding = permit::Finding::Accepted;
    assert_eq!(
        app.reconcile(&mut work, &attempt, &check, Outputs::new()),
        Err(WorkError::Receipt(permit::ReceiptError::OtherAttempt))
    );
    assert_eq!(work.goal.state(2), StepState::Unknown);
    check.attempt = 2;
    let sent = |value| [("sent".into(), TypedOutput::Integer(value))].into();
    assert_eq!(
        app.reconcile(&mut work, &retry, &check, sent(41)),
        Err(WorkError::Goal(Error::InvalidOutput))
    );
    assert_eq!(work.goal.state(2), StepState::Unknown);
    let mut wrong = check.clone();
    wrong.account = permit::AccountId::new("other").unwrap();
    assert_eq!(
        app.reconcile(&mut work, &retry, &wrong, sent(42)),
        Err(WorkError::Receipt(permit::ReceiptError::OtherAccount))
    );
    app.reconcile(&mut work, &retry, &check, sent(42)).unwrap();
    app.review(&mut work, 1, Review::Agent(&agent, true), UNIX_EPOCH)
        .unwrap();
    assert_eq!(work.goal.status(), GoalStatus::Open);
    app.review(
        &mut work,
        1,
        Review::Core(Evidence::Verified("receiver proof".into())),
        UNIX_EPOCH,
    )
    .unwrap();
    assert_eq!(work.goal.status(), GoalStatus::Done);
    assert_eq!(
        app.outbox.begin(&act, None, &accounts),
        Err(permit::Blocked::AlreadyDone)
    );
    assert_eq!(
        app.vault
            .grants_of(&vault::PersonId::new("owner").unwrap())
            .next()
            .unwrap()
            .1
            .state(),
        vault::GrantState::TaskEnded
    );
}

#[test]
fn both_routine_stops_cancel_waiting_fires_and_their_running_goals() {
    let (mut app, agent) = setup();
    for stop in [RoutineState::Paused, RoutineState::Removed] {
        let id = app.routines.register(agent.as_str(), 900).unwrap();
        let routine = app.routines.get_mut(id).unwrap();
        let first = routine.due(0, 0).unwrap();
        routine.start(first, 0).unwrap();
        let goal = routine
            .open_goal(first, 42, "owner", "report", vec![Step::new(1)])
            .unwrap();
        let run = goal.start(1).unwrap();
        let queued = routine.due(900, 900).unwrap();
        routine.stop(stop).unwrap();
        assert_eq!(routine.history()[queued].state, FireState::Cancelled);
        assert_eq!(routine.start(queued, 901), Err(RoutineError::Inactive));
        let goal = routine.goal(42).unwrap();
        assert_eq!(goal.status(), GoalStatus::Stopped);
        assert_eq!(
            goal.run(run).unwrap().state,
            RunState::Cancelled { started: true }
        );
    }
}

#[test]
fn ordinary_delivery_and_evidence_before_judgment_finish_the_task() {
    let (mut app, agent) = setup();
    let owner = PersonId::new("owner").unwrap();
    let mut thread = Thread::new(3);
    let turn = thread.start("send", 10);
    let mut work = app
        .open_goal(&mut thread, turn, 2, &owner, &agent, vec![Step::new(1)])
        .unwrap();
    let run = work.goal.start(1).unwrap();
    let act = letter(work.task());
    let accounts = Account(act.agent.clone());
    let card = permit::ApprovalId::new("once").unwrap();
    app.outbox
        .approve(&permit::Asker::OwnerCard, card.clone(), act.clone())
        .unwrap();
    assert!(matches!(
        app.begin_send(&mut work, run, &letter("different"), Some(&card), &accounts),
        Err(WorkError::WrongTask)
    ));
    let delivery = app
        .begin_send(&mut work, run, &act, Some(&card), &accounts)
        .unwrap();
    app.report_send(&mut work, &delivery, permit::Report::Done, Outputs::new())
        .unwrap();
    assert_eq!(
        app.outbox
            .receipt(&permit::ActKey::of(&act))
            .unwrap()
            .state(),
        permit::ReceiptState::Done
    );
    app.review(
        &mut work,
        1,
        Review::Core(Evidence::Verified("proof".into())),
        UNIX_EPOCH,
    )
    .unwrap();
    assert_eq!(work.goal.status(), GoalStatus::Open);
    app.review(&mut work, 1, Review::Agent(&agent, true), UNIX_EPOCH)
        .unwrap();
    assert_eq!(work.goal.status(), GoalStatus::Done);
}

#[test]
fn a_dispatch_owns_one_run_and_its_receipt_survives_stop() {
    use permit::{ActKey, ApprovalId, Asker, Finding, ReceiptState, ReceiverCheck, Report};
    let (mut app, agent) = setup();
    let owner = PersonId::new("owner").unwrap();
    let mut thread = Thread::new(4);
    for report in [Report::Done, Report::Unclear] {
        let turn = thread.start("send", 10);
        let mut work = app
            .open_goal(&mut thread, turn, 2, &owner, &agent, vec![Step::new(1)])
            .unwrap();
        let run = work.goal.start(1).unwrap();
        let act = letter(work.task());
        let accounts = Account(act.agent.clone());
        let card = ApprovalId::new(work.task()).unwrap();
        let second = ApprovalId::new(format!("{}-second", work.task())).unwrap();
        let mut other = act.clone();
        other.recipients = [permit::RecipientId::new("another").unwrap()].into();
        app.outbox
            .approve(&Asker::OwnerCard, card.clone(), act.clone())
            .unwrap();
        app.outbox
            .approve(&Asker::OwnerCard, second.clone(), other.clone())
            .unwrap();
        let delivery = app
            .begin_send(&mut work, run, &act, Some(&card), &accounts)
            .unwrap();
        assert!(
            app.begin_send(&mut work, run, &other, Some(&second), &accounts)
                .is_err()
        );
        assert!(app.outbox.receipt(&ActKey::of(&other)).is_none());
        work.goal.stop();
        app.report_send(&mut work, &delivery, report, Outputs::new())
            .unwrap();
        if report == Report::Unclear {
            let check = ReceiverCheck {
                attempt: 1,
                account: act.account.clone(),
                finding: Finding::Accepted,
            };
            app.reconcile(&mut work, &delivery, &check, Outputs::new())
                .unwrap();
        }
        assert_eq!(
            app.outbox.receipt(&ActKey::of(&act)).unwrap().state(),
            ReceiptState::Done
        );
        assert_eq!(work.goal.status(), GoalStatus::Stopped);
    }
}

#[test]
fn an_owner_withdrawal_revokes_only_approvals_based_on_that_capture() {
    use lina_capture::sdk::*;
    use permit::{ApprovalId, ApprovalState, Asker};
    let mut app = LinaCoreService::default();
    let source = SourceId {
        holder: "owner".into(),
        instance: "screen".into(),
    };
    app.capture
        .register(
            source.clone(),
            SourceKind::Periodic(Background::Screen),
            0,
            true,
        )
        .unwrap();
    let event = |id: &str| EventId {
        source: source.clone(),
        native_event_id: id.into(),
    };
    let card = |id: &str| ApprovalId::new(id).unwrap();
    for id in ["a", "b"] {
        let original = OriginalId {
            event: event(id),
            revision: "1".into(),
        };
        app.capture.receive(&original, 1..1, 1).unwrap();
        app.approve_using(&Asker::OwnerCard, card(id), letter(id), &original)
            .unwrap();
    }
    assert_eq!(app.capture.expire(1 + 30 * 86400).len(), 2);
    assert_eq!(
        app.outbox.approval(&card("a")).unwrap().state(),
        ApprovalState::Open
    );
    assert!(
        app.forget(&Asker::Outside, &event("a"), |_, _| panic!(
            "unauthorized withdrawal"
        ))
        .is_err()
    );
    app.forget(&Asker::OwnerCard, &event("a"), |_, _| {})
        .unwrap();
    assert_eq!(
        app.outbox.approval(&card("a")).unwrap().state(),
        ApprovalState::Withdrawn
    );
    assert_eq!(
        app.outbox.approval(&card("b")).unwrap().state(),
        ApprovalState::Open
    );
}

#[test]
fn late_acceptance_blocks_an_approved_retry_after_a_negative_check() {
    use permit::{
        ActKey, ApprovalId, ApprovalState, Asker, Blocked, Finding, ReceiptState, ReceiverCheck,
        Report,
    };
    let (mut app, agent) = setup();
    let owner = PersonId::new("owner").unwrap();
    let mut thread = Thread::new(5);
    let turn = thread.start("send", 10);
    let mut work = app
        .open_goal(&mut thread, turn, 2, &owner, &agent, vec![Step::new(1)])
        .unwrap();
    let run = work.goal.start(1).unwrap();
    let act = letter(work.task());
    let accounts = Account(act.agent.clone());
    let first = ApprovalId::new("first").unwrap();
    let retry = ApprovalId::new("retry").unwrap();
    for card in [&first, &retry] {
        app.outbox
            .approve(&Asker::OwnerCard, card.clone(), act.clone())
            .unwrap();
    }
    let delivery = app
        .begin_send(&mut work, run, &act, Some(&first), &accounts)
        .unwrap();
    app.report_send(&mut work, &delivery, Report::Unclear, Outputs::new())
        .unwrap();
    let mut check = ReceiverCheck {
        attempt: 1,
        account: act.account.clone(),
        finding: Finding::NotAccepted,
    };
    app.reconcile(&mut work, &delivery, &check, Outputs::new())
        .unwrap();
    assert_eq!(work.goal.run(run).unwrap().state, RunState::NotSent);
    check.finding = Finding::Accepted;
    app.reconcile(&mut work, &delivery, &check, Outputs::new())
        .unwrap();
    assert_eq!(
        app.outbox.receipt(&ActKey::of(&act)).unwrap().state(),
        ReceiptState::Done
    );
    let next = work.goal.start(1).unwrap();
    assert!(matches!(
        app.begin_send(&mut work, next, &act, Some(&retry), &accounts),
        Err(WorkError::Blocked(Blocked::AlreadyDone))
    ));
    assert_eq!(
        app.outbox.approval(&retry).unwrap().state(),
        ApprovalState::Open
    );
}

#[test]
fn a_repeated_receipt_neither_fails_nor_settles_the_run_again() {
    use permit::{ApprovalId, Asker, Finding, ReceiverCheck, Report};
    let (mut app, agent) = setup();
    let owner = PersonId::new("owner").unwrap();
    let mut thread = Thread::new(6);
    let turn = thread.start("send", 10);
    let mut step = Step::new(1);
    step.outputs.insert("sent".into(), OutputType::Integer);
    let mut work = app
        .open_goal(&mut thread, turn, 2, &owner, &agent, vec![step])
        .unwrap();
    let run = work.goal.start(1).unwrap();
    let act = letter(work.task());
    let accounts = Account(act.agent.clone());
    let card = ApprovalId::new("once").unwrap();
    app.outbox
        .approve(&Asker::OwnerCard, card.clone(), act.clone())
        .unwrap();
    let delivery = app
        .begin_send(&mut work, run, &act, Some(&card), &accounts)
        .unwrap();
    app.report_send(&mut work, &delivery, Report::Unclear, Outputs::new())
        .unwrap();
    let accepted = ReceiverCheck {
        attempt: 1,
        account: act.account.clone(),
        finding: Finding::Accepted,
    };
    let sent = |value| [("sent".into(), TypedOutput::Integer(value))].into();
    app.reconcile(&mut work, &delivery, &accepted, sent(1))
        .unwrap();
    let settled = work.goal.run(run).unwrap().state.clone();
    assert_ne!(settled, RunState::Unknown);
    app.reconcile(&mut work, &delivery, &accepted, sent(2))
        .unwrap();
    assert_eq!(work.goal.run(run).unwrap().state, settled);
}
