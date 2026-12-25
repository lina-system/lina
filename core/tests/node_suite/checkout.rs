use super::*;
use lina_core::settings::{self, SettingsEdit, SettingsWrite};

fn order(until: u64) -> Value {
    json!({"call":"begin","kind":"order_place","summary":"Order chairs",
        "content":{"account":"office","to":"vendor","amount_micros":80_000_000,
            "valid_until":until,"item":"chairs"}})
}

async fn waiting(node: &ScriptedRunner, run: &Taken, request: &Value) -> Value {
    let (_, reply) = act(node, run, request.clone()).await;
    assert_eq!(reply["answer"], "wait", "{reply}");
    reply["todo"].clone()
}

#[tokio::test]
async fn a_retry_keeps_the_first_checkout_reserved_even_after_the_second_settles() {
    let h = Harness::with_args("checkout_retry", &["--lease", "90"]).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    let (goal, task, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let run = take(&node).await;
    let mut offer = order(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600,
    );
    offer["content"]["amount_micros"] = json!(50_000_000);
    for ok in [None, Some(true)] {
        approve(&h, &waiting(&node, &run, &offer).await).await;
        let (_, started) = act(&node, &run, offer.clone()).await;
        assert_eq!(started["answer"], "go");
        let end = json!({"call":"end","key":started["key"],"ok":ok,"result":"checkout"});
        let (_, reply) = act(&node, &run, end).await;
        if ok.is_none() {
            assert_eq!(reply["recorded"], "outcome_unknown");
            goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
            answer_unknown(&h, task, AGAIN).await;
        } else {
            assert_eq!(reply["recorded"], "done");
        }
    }
    assert_eq!(balance(&h, goal).await, (50_000_000, 50_000_000));
    offer["content"]["item"] = json!("lamps");
    assert_eq!(act(&node, &run, offer).await.1["answer"], "refused");
}

async fn limit_day(h: &Harness, day: i64) {
    let by = json!({"kind": "app", "principal": "owner", "device": "test"});
    let patch = json!({"spending": {"day": day, "month": 600_000_000, "margin_percent": 50}});
    let written = h
        .shared(async |tx| {
            let etag = settings::settings_revision(tx, None).await?.unwrap().etag();
            settings::settings_write(tx, &etag, SettingsEdit::Patch(&patch), &by, false).await
        })
        .await;
    assert!(matches!(written, SettingsWrite::Written { .. }));
}

#[tokio::test]
async fn an_approved_order_waits_for_the_day_limit_saved_in_settings() {
    let h = Harness::with_args("checkout_settings", &["--lease", "90"]).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    h.queue_one("chairs", TaskOpts::default()).await;
    let run = take(&node).await;
    let until = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let offer = order(until);
    approve(&h, &waiting(&node, &run, &offer).await).await;
    limit_day(&h, 79_999_999).await;
    assert_eq!(act(&node, &run, offer.clone()).await.1["answer"], "refused");
    limit_day(&h, 80_000_000).await;
    assert_eq!(act(&node, &run, offer).await.1["answer"], "go");
}

async fn balance(h: &Harness, goal: goals::GoalId) -> (i64, i64) {
    h.shared(async |tx| {
        let row = tx
            .query_one(
                "SELECT used::bigint, reserved::bigint FROM goals.goal_spend WHERE goal_id=$1",
                &[&goal.0],
            )
            .await?;
        Ok((row.get(0), row.get(1)))
    })
    .await
}

#[tokio::test]
async fn checkout_rechecks_the_offer_and_limit_after_preparation() {
    let h = Harness::with_args("checkout_caps", &["--lease", "90"]).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    let (goal, task, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let run = take(&node).await;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let offer = order(now + 3600);
    let card = waiting(&node, &run, &offer).await;
    assert_eq!(waiting(&node, &run, &offer).await, card);
    assert!(acts(&h, task).await.is_empty());
    approve(&h, &card).await;
    for (field, changed) in [
        ("account", json!("personal")),
        ("to", json!("other")),
        ("amount_micros", json!(1)),
        ("item", json!("desks")),
    ] {
        let mut other = offer.clone();
        other["content"][field] = changed;
        assert_ne!(waiting(&node, &run, &other).await, card);
    }
    let mut concurrent = offer.clone();
    concurrent["content"]["item"] = json!("lamps");
    approve(&h, &waiting(&node, &run, &concurrent).await).await;
    let rolled_back = h
        .store
        .shared(async |tx| {
            let checkout = goals::OutwardAct {
                kind: lina_core::permissions::outward::Kind::parse("order_place").unwrap(),
                summary: "Order lamps",
                content: &concurrent["content"],
            };
            let (_, answer) = goals::outward_begin(
                tx,
                run.run,
                goals::Claim(run.claim.parse().unwrap()),
                checkout,
            )
            .await?
            .unwrap();
            assert_eq!(answer, goals::Begun::Go);
            tx.execute("SELECT 1 / 0", &[]).await?;
            Ok(())
        })
        .await;
    assert!(rolled_back.is_err());
    assert!(acts(&h, task).await.is_empty());
    let until = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3;
    let short = order(until);
    approve(&h, &waiting(&node, &run, &short).await).await;
    let deadline = UNIX_EPOCH + std::time::Duration::from_secs(until);
    let preparation = deadline
        .duration_since(SystemTime::now())
        .unwrap_or_default();
    tokio::time::sleep_until(tokio::time::Instant::now() + preparation).await;
    let (_, expired) = act(&node, &run, short).await;
    let (a, b) = tokio::join!(
        act(&node, &run, concurrent.clone()),
        act(&node, &run, concurrent)
    );
    let attempts = [a.1, b.1];
    assert_eq!(attempts.iter().filter(|v| v["answer"] == "go").count(), 1);
    let (_, reply) = act(&node, &run, offer.clone()).await;
    assert_eq!(
        (&expired["answer"], &reply["answer"]),
        (&json!("refused"), &json!("refused")),
        "expired offer, then shared cap used"
    );
    assert_eq!(acts(&h, task).await, [("started".into(), None)]);
    let key = &attempts.iter().find(|v| v["answer"] == "go").unwrap()["key"];
    let end = json!({"call":"end","key":key,"result":"lost connection"});
    assert_eq!(act(&node, &run, end).await.1["recorded"], "outcome_unknown");
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    answer_unknown(&h, task, WAS_DONE).await;
    assert_eq!(
        balance(&h, goal).await,
        (80_000_000, 0),
        "confirmed checkout must settle"
    );
    h.shared(async |tx| goals::goal_stop(tx, goal, "person").await)
        .await;
    assert_eq!(act(&node, &run, offer).await.0, StatusCode::CONFLICT);
}
