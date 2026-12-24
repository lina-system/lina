//! A live message reaches the intake classifier only when the configured candidate beat the rules for the message's
//! source (lina#1247), through ordinary chat and through direct intake.

use lina_core::intake::Source;
use lina_core::settings::{self, SettingsEdit, SettingsWrite};
use magpie::Reply;
use uuid::Uuid;

use super::*;
use crate::intake_measure::{Against, measure};

const UNMATCHED: &str = "The quarterly figures look different";

/// Turns live classification on with `model` as the candidate.
async fn choose(store: &Store, model: &str) {
    let patch = json!({"intake": {"model_enabled": true, "model": model}});
    let by = json!({"kind": "cli", "principal": "owner", "device": "local"});
    store
        .shared(async |tx| {
            // The first write names no revision, so it answers with the current one.
            let stale =
                settings::settings_write(tx, "", SettingsEdit::Patch(&patch), &by, false).await?;
            let SettingsWrite::Stale { etag, .. } = stale else {
                panic!("a write without a revision went through");
            };
            let written =
                settings::settings_write(tx, &etag, SettingsEdit::Patch(&patch), &by, false)
                    .await?;
            assert!(matches!(written, SettingsWrite::Written { .. }));
            Ok(())
        })
        .await
        .unwrap();
}

struct Live {
    core: Core,
    engine: StandIn,
    gateway: Magpie,
}

impl Live {
    /// The classifier calls so far. A chat reply may need a model too, so only intake's own requests count.
    fn classified(&self) -> usize {
        self.gateway
            .requests()
            .iter()
            .filter(|r| {
                r.headers
                    .get("session-id")
                    .is_some_and(|s| s.starts_with("intake:"))
            })
            .count()
    }

    async fn post(&self, path: &str, body: &Value) -> String {
        client()
            .post(format!("{}{path}", api(&self.core)))
            .header("x-lina-token", TOKEN)
            .json(body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap()
    }

    /// Sends the unmatched text as ordinary chat; returns the classifier calls it made and who decided.
    async fn chat(&self) -> (usize, String) {
        let before = self.classified();
        let id = Uuid::new_v4();
        self.engine
            .next(&[answer_frame(&id.to_string(), None, "Noted.")]);
        self.post(
            "/agents/alpha/talk",
            &json!({"id": id, "parts": [{"type": "text", "text": UNMATCHED}]}),
        )
        .await;
        let listed: Value = client()
            .get(format!("{}/intake/decisions?limit=1", api(&self.core)))
            .header("x-lina-token", TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let by = listed["decisions"][0]["decided_by"].as_str().unwrap();
        (self.classified() - before, by.to_owned())
    }

    /// Files the unmatched text through direct intake.
    async fn file(&self) -> (usize, String) {
        let before = self.classified();
        let decision = self
            .post(
                "/intake",
                &json!({"request_key": Uuid::new_v4(), "agent": "alpha", "source": "owner", "text": UNMATCHED}),
            )
            .await;
        let decision: Value = serde_json::from_str(&decision).unwrap();
        let by = decision["decided_by"].as_str().unwrap();
        (self.classified() - before, by.to_owned())
    }

    async fn assert_each(&self, calls: usize, by: &str, why: &str) {
        assert_eq!(self.chat().await, (calls, by.to_owned()), "chat: {why}");
        assert_eq!(self.file().await, (calls, by.to_owned()), "intake: {why}");
    }
}

#[tokio::test]
async fn owner_messages_reach_the_classifier_only_after_the_candidate_beat_the_rules_for_the_owner()
{
    const UNPLACED: &str = "rule:no_model_pass";
    let db = support::database("talk_intake_evidence");
    alpha(&db);
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let gateway = Magpie::answering(|_| {
        Reply::Stream(
            vec![json!({"route": "idea", "reason": "a thought"}).to_string()],
            None,
        )
    });
    let engine = StandIn::new("talk", "intake-evidence");
    let core = engine.core(&db, &gateway, &[]);
    let live = Live {
        core,
        engine,
        gateway,
    };
    choose(&store, "candidate-a").await;

    live.assert_each(0, UNPLACED, "unmeasured").await;
    for against in [Against::Tie, Against::Loss] {
        measure(&db, Source::Owner, "candidate-a", against).await;
        live.assert_each(0, UNPLACED, &format!("{against:?}")).await;
    }
    measure(&db, Source::Owner, "candidate-b", Against::Win).await;
    live.assert_each(0, UNPLACED, "another candidate passed")
        .await;
    measure(&db, Source::Agent, "candidate-a", Against::Win).await;
    live.assert_each(0, UNPLACED, "another source passed").await;

    measure(&db, Source::Owner, "candidate-a", Against::Win).await;
    live.assert_each(1, "model:candidate-a", "this pair passed")
        .await;
    choose(&store, "candidate-c").await;
    live.assert_each(0, UNPLACED, "switched to an unmeasured candidate")
        .await;
}
