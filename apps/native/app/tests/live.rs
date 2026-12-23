// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The source the Apple apps use, against a core that speaks the real contract.
#![cfg(not(target_family = "wasm"))]

use std::time::Duration;

use futures::{StreamExt, stream::LocalBoxStream};
use lina_native_fake_core::{FakeCore, QUICK};
use lina_ui::{
    live::LiveSource,
    source::{ConversationId, ConversationSource},
};
use tokio::{runtime::Runtime, time::timeout};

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

        core.lose_answers(true);
        assert!(source.send(&alpha(), "good morning".into()).await.is_err());
        core.lose_answers(false);
        assert_eq!(source.send(&alpha(), "good morning".into()).await, Ok(()));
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
