// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The source the Apple apps use, against a core that speaks the real contract.
#![cfg(not(target_family = "wasm"))]

use std::time::Duration;

use futures::{StreamExt, stream::LocalBoxStream};
use lina_native_client::{AgentId, Cache, ConversationKey, Session};
use lina_native_fake_core::{FakeCore, QUICK, settled};
use lina_ui::{
    live::LiveSource,
    source::{ConversationId, ConversationSource, NotSent, Taken},
};
use tokio::{
    runtime::{Handle, Runtime},
    time::timeout,
};

/// A circuit breaker for a signal that never comes, not a wait.
const LIMIT: Duration = Duration::from_secs(20);

fn alpha() -> ConversationId {
    ConversationId("alpha".into())
}

fn texts(source: &LiveSource) -> Vec<String> {
    let messages = source.messages(&alpha()).unwrap_or_default();
    messages.iter().map(|message| message.text.to_string()).collect()
}

/// Looks again after each change, as the screens do.
async fn until(
    source: &LiveSource,
    changes: &mut LocalBoxStream<'static, ()>,
    what: &str,
    wanted: impl Fn(&LiveSource) -> bool,
) {
    let reached = async {
        while !wanted(source) {
            changes.next().await;
        }
    };
    if timeout(LIMIT, reached).await.is_err() {
        panic!(
            "never reached: {what}; shown: {:?}, {:?}",
            source.notice(),
            texts(source)
        );
    }
}

#[test]
fn a_message_whose_answer_was_lost_is_posted_once_and_live_ones_follow() {
    let runtime = Runtime::new().unwrap();
    let core = runtime.block_on(FakeCore::start());
    // Outside of `block_on`: the source holds a runtime, which must not end inside another.
    let mut source = LiveSource::start(core.api(), None, QUICK).unwrap();
    let mut changes = source.changes();
    assert!(
        source.messages(&alpha()).is_none(),
        "nothing is held before it is opened"
    );
    source.open(&alpha());
    runtime.block_on(async {
        until(&source, &mut changes, "the first screen", |source| {
            source.notice().is_none() && !source.conversations().is_empty() && texts(source) == ["hello"]
        })
        .await;

        let message = source.compose(&alpha(), "good morning".into());
        core.lose_answers(true);
        assert_eq!((message.post)().await, Err(NotSent::Unanswered));
        core.lose_answers(false);
        assert!((message.post)().await.is_ok());
        core.write("alpha", "m2", "news");
        until(&source, &mut changes, "the live message", |source| {
            texts(source) == ["hello", "good morning", "news"]
        })
        .await;
        assert_eq!(core.texts("alpha"), ["hello", "good morning", "news"]);

        core.revoke();
        until(&source, &mut changes, "the notice", |source| source.notice().is_some()).await;
    });
}

#[test]
fn the_same_words_are_a_new_message_each_time_they_are_written() {
    let runtime = Runtime::new().unwrap();
    let core = runtime.block_on(FakeCore::start());
    let mut source = LiveSource::start(core.api(), None, QUICK).unwrap();
    let mut changes = source.changes();
    source.open(&alpha());
    runtime.block_on(async {
        core.lose_answers(true);
        let lost = [(); 2].map(|()| source.compose(&alpha(), "네".into()));
        for message in &lost {
            assert_eq!((message.post)().await, Err(NotSent::Unanswered));
        }
        core.lose_answers(false);
        for message in &lost {
            assert!((message.post)().await.is_ok());
        }
        core.write("alpha", "m2", "another question?");
        let reply = source.compose(&alpha(), "네".into());
        assert_eq!((reply.post)().await, Ok(Taken::InHistory));
        let all = ["hello", "네", "네", "another question?", "네"];
        assert_eq!(core.texts("alpha"), all);

        until(&source, &mut changes, "every message", |source| texts(source) == all).await;
        let shown = source.messages(&alpha()).unwrap();
        assert_eq!(
            [&shown[1].id, &shown[2].id, &shown[4].id],
            [&lost[0].id, &lost[1].id, &reply.id]
        );
    });
}

#[test]
fn a_notice_says_so_while_messages_from_before_a_resync_are_shown() {
    let runtime = Runtime::new().unwrap();
    let core = runtime.block_on(FakeCore::start());
    let mut source = LiveSource::start(core.api(), None, QUICK).unwrap();
    let mut changes = source.changes();
    source.open(&alpha());
    runtime.block_on(async {
        until(&source, &mut changes, "the first screen", |source| {
            source.notice().is_none() && texts(source) == ["hello"]
        })
        .await;
        core.hold_reads(true);
        core.replace_history("alpha", "m9", "after the restart");
        core.restart();
        until(&source, &mut changes, "the notice of the resync", |source| {
            source.notice().is_some_and(|notice| notice.contains("다시 불러오는"))
        })
        .await;
        assert_eq!(texts(&source), ["hello"]);
        core.hold_reads(false);
        until(&source, &mut changes, "the new history", |source| {
            source.notice().is_none() && texts(source) == ["after the restart"]
        })
        .await;
    });
}

#[test]
fn a_reopened_conversation_from_before_a_resync_has_the_notice_too() {
    let runtime = Runtime::new().unwrap();
    let core = runtime.block_on(FakeCore::start());
    core.add_agent("beta");
    core.write("beta", "b1", "from beta");
    let mut source = LiveSource::start(core.api(), None, QUICK).unwrap();
    let mut changes = source.changes();
    let beta = ConversationId("beta".into());
    let outdated = |source: &LiveSource| source.notice().is_some_and(|notice| notice.contains("다시 불러오는"));
    source.open(&alpha());
    runtime.block_on(async {
        until(&source, &mut changes, "alpha", |source| texts(source) == ["hello"]).await;
        source.open(&beta);
        until(&source, &mut changes, "beta", |source| {
            source.notice().is_none() && source.messages(&beta).is_some()
        })
        .await;
        core.replace_history("alpha", "m9", "after the restart");
        core.hold_reads(true);
        core.restart();
        until(&source, &mut changes, "the resync", outdated).await;
        core.hold_reads(false);
        until(&source, &mut changes, "beta again", |source| source.notice().is_none()).await;

        core.hold_reads(true);
        source.open(&alpha());
        assert!(source.messages(&alpha()).is_none(), "what is on screen stays");
        assert!(outdated(&source));
        core.hold_reads(false);
        until(&source, &mut changes, "the new history", |source| {
            source.notice().is_none() && texts(source) == ["after the restart"]
        })
        .await;
    });
}

#[test]
fn a_saved_conversation_is_shown_with_a_notice_before_the_token_is_checked() {
    let runtime = Runtime::new().unwrap();
    let core = runtime.block_on(FakeCore::start());
    let folder = tempfile::tempdir().unwrap();
    let file = |name: &str| folder.path().join(name);
    let cache = |name: &str| Some(Cache::new(file(name), &core.server));
    runtime.block_on(async {
        let session = Session::start(&Handle::current(), core.api(), cache("first.json"), QUICK);
        session.open_conversation(ConversationKey::Agent(AgentId::new("alpha")));
        settled(&session).await;
        session.close().await;
    });
    std::fs::copy(file("first.json"), file("second.json")).unwrap();
    let notice = |source: &LiveSource| source.notice().map(|notice| notice.to_string());
    let fetching = Some("최신 내용을 불러오는 중입니다.".to_owned());

    core.hold_tickets(true);
    let empty = LiveSource::start(core.api(), None, QUICK).unwrap();
    assert_eq!(notice(&empty).as_deref(), Some("LINA에 연결하는 중입니다."));
    let mut source = LiveSource::start(core.api(), cache("first.json"), QUICK).unwrap();
    source.open(&alpha());
    assert_eq!(
        (texts(&source), notice(&source)),
        (vec!["hello".into()], fetching.clone())
    );
    core.write("alpha", "m2", "news");
    let mut changes = source.changes();
    core.hold_tickets(false);
    runtime.block_on(until(&source, &mut changes, "the latest content", |source| {
        source.notice().is_none() && texts(source) == ["hello", "news"]
    }));
    drop((changes, source, empty));

    core.hold_tickets(true);
    let mut source = LiveSource::start(core.api(), cache("second.json"), QUICK).unwrap();
    source.open(&alpha());
    assert_eq!((texts(&source), notice(&source)), (vec!["hello".into()], fetching));
    assert!(!source.removed());
    core.revoke();
    let mut changes = source.changes();
    core.hold_tickets(false);
    runtime.block_on(until(&source, &mut changes, "the refusal", |source| {
        source.conversations().is_empty() && source.messages(&alpha()).is_none()
    }));
    assert!(source.removed());
    assert!(notice(&source).is_some_and(|notice| notice.contains("해제")));
}

#[test]
fn the_conversation_kept_from_the_last_time_is_the_open_one() {
    let runtime = Runtime::new().unwrap();
    let core = runtime.block_on(FakeCore::start());
    core.add_agent("beta");
    core.write("beta", "b1", "from beta");
    let folder = tempfile::tempdir().unwrap();
    let cache = || Some(Cache::new(folder.path().join("display.json"), &core.server));
    runtime.block_on(async {
        let session = Session::start(&Handle::current(), core.api(), cache(), QUICK);
        session.open_conversation(ConversationKey::Agent(AgentId::new("beta")));
        settled(&session).await;
        session.close().await;
    });

    core.hold_tickets(true);
    let mut source = LiveSource::start(core.api(), cache(), QUICK).unwrap();
    let beta = ConversationId("beta".into());
    assert_eq!(source.opened(), Some(beta.clone()));
    source.open(&beta);
    assert_eq!(source.messages(&beta).unwrap().len(), 1);
}

#[test]
fn a_message_says_where_it_went_and_who_refused_it() {
    let runtime = Runtime::new().unwrap();
    let core = runtime.block_on(FakeCore::start());
    let source = LiveSource::start(core.api(), None, QUICK).unwrap();
    runtime.block_on(async {
        let message = source.compose(&alpha(), "good morning".into());
        assert!(!(message.arrived)().await);
        assert_eq!((message.post)().await, Ok(Taken::InHistory));
        assert!((message.arrived)().await);
        core.route_sends();
        let routed = source.compose(&alpha(), "remind me to renew the pass".into());
        assert_eq!((routed.post)().await, Ok(Taken::Elsewhere));
        assert_eq!(core.texts("alpha"), ["hello", "good morning"]);
        core.give_up_sends();
        assert!(matches!((message.post)().await, Err(NotSent::Refused(_))));
        core.refuse_sends();
        assert!(matches!((message.post)().await, Err(NotSent::Refused(_))));
    });
}

#[test]
fn a_message_reaches_the_core_when_quitting_waits_for_it() {
    let runtime = Runtime::new().unwrap();
    let core = runtime.block_on(FakeCore::start());
    let source = LiveSource::start(core.api(), None, QUICK).unwrap();
    core.hold_sends(true);
    // The window is gone, so nobody waits for the answer itself.
    drop((source.compose(&alpha(), "goodbye".into()).post)());
    let all_sent = source.all_sent();
    runtime.block_on(async {
        core.reached(1).await;
        core.hold_sends(false);
        timeout(LIMIT, all_sent).await.expect("all are sent");
    });
    drop(source);
    assert_eq!(core.texts("alpha"), ["hello", "goodbye"]);
}
