use super::*;
use uuid::Uuid;

async fn send(
    store: &Store,
    request: &IntakeRequest,
    from: Uuid,
) -> Result<intake::IntakeDecision, IntakeError> {
    intake::send_from(store, request, &IntakeConfig::default(), from).await
}

async fn round_trip(goal: bool) {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta", "gamma"]).await;
    let (owner, conn) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    let config = IntakeConfig::default();
    let app = intake::receive(&store, &owner_req("seed", "alpha", "Hello"), &config)
        .await
        .unwrap()
        .target_id
        .unwrap();
    let origin = if goal {
        let mut config = config.clone();
        config
            .accept_mode
            .insert("outside".into(), AcceptMode::Auto);
        config.outside_rules.push(OutsideRule {
            name: "harvest".into(),
            version: "1".into(),
            channel: Some("mail".into()),
            sender: Some("desk@example.invalid".into()),
            contains: Some("harvest".into()),
            route: Route::NewGoal,
            strength: GroundStrength::Explicit,
            kind: None,
            size: None,
            enabled: true,
        });
        let notice = IntakeRequest {
            source: Source::Outside,
            sender: "desk@example.invalid".into(),
            outside: Some(OutsideNotice {
                who: "desk@example.invalid".into(),
                when: "2026-12-14T12:00:00Z".into(),
                what: "Plan the harvest".into(),
                source_id: "incoming".into(),
                channel: Some("mail".into()),
                thread_key: None,
                is_bot: false,
            }),
            ..owner_req("new", "alpha", "")
        };
        let opened = intake::receive(&store, &notice, &config).await.unwrap();
        assert_eq!(opened.route, Route::NewGoal);
        let conv: Uuid = store
            .shared(async |tx| {
                Ok(tx
                    .query_one(
                        "SELECT conversation_id FROM goals.goals WHERE goal_id=$1",
                        &[&opened.target_id.unwrap()],
                    )
                    .await?
                    .get(0))
            })
            .await
            .unwrap();
        assert_ne!(conv, app);
        conv
    } else {
        app
    };
    let ask = IntakeRequest {
        source: Source::Agent,
        sender: "alpha".into(),
        ..owner_req("ask", "beta", "Which date is available?")
    };
    let aside = IntakeRequest {
        request_key: "aside".into(),
        text: "aside: orchard note".into(),
        ..ask.clone()
    };
    assert_eq!(
        send(&store, &aside, origin).await.unwrap().route,
        Route::Aside
    );
    let q: intake::IntakeDecision = serde_json::from_str(&db.lina_core(&[
        "intake",
        "file",
        "beta",
        "--source",
        "agent",
        "--sender",
        "alpha",
        "--from-conversation",
        &origin.to_string(),
        "--text",
        &ask.text,
        "--key",
        &ask.request_key,
    ]))
    .unwrap();
    assert_eq!(q.route, Route::Pass);
    assert_eq!(q.decided_by, "rule:no_model_pass");
    assert_eq!(
        send(&store, &ask, origin).await.unwrap().decision_id,
        q.decision_id
    );
    let beta = q.target_id.unwrap();
    if goal {
        assert!(send(&store, &ask, app).await.is_err());
    }
    let wrong_target = IntakeRequest {
        agent: "gamma".into(),
        ..ask.clone()
    };
    assert!(send(&store, &wrong_target, origin).await.is_err());
    drop(store);
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let answer = IntakeRequest {
        source: Source::Agent,
        sender: "beta".into(),
        reply_to: Some(q.decision_id),
        ..owner_req("answer", "alpha", "Confirmed date A")
    };
    let other = IntakeRequest {
        request_key: "second".into(),
        text: "Confirmed date B".into(),
        ..answer.clone()
    };
    let gamma = intake::receive(&store, &owner_req("gamma-seed", "gamma", "Hello"), &config)
        .await
        .unwrap()
        .target_id
        .unwrap();
    let misplaced = IntakeRequest {
        request_key: "not-beta".into(),
        sender: "gamma".into(),
        ..answer.clone()
    };
    assert!(send(&store, &misplaced, gamma).await.is_err());
    let unknown = IntakeRequest {
        request_key: "unknown".into(),
        reply_to: Some(Uuid::new_v4()),
        ..answer.clone()
    };
    assert!(send(&store, &unknown, beta).await.is_err());
    let (a, b) = tokio::join!(send(&store, &answer, beta), send(&store, &other, beta));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(
        a.target_id,
        Some(origin),
        "answer must return to the original conversation"
    );
    assert_eq!(
        a.decision_id, b.decision_id,
        "the first committed reply wins"
    );
    assert_eq!(a.deduplicated, !b.deduplicated);
    let retried: intake::IntakeDecision = serde_json::from_str(&db.lina_core(&[
        "intake",
        "file",
        "alpha",
        "--source",
        "agent",
        "--sender",
        "beta",
        "--from-conversation",
        &beta.to_string(),
        "--reply-to",
        &q.decision_id.to_string(),
        "--key",
        "answer",
        "--text",
        &answer.text,
    ]))
    .unwrap();
    assert_eq!(retried.decision_id, a.decision_id);
    assert!(retried.deduplicated);
    assert!(retried.session_payload.is_none());
    let wrong = IntakeRequest {
        request_key: "wrong".into(),
        sender: "gamma".into(),
        ..answer.clone()
    };
    assert!(send(&store, &wrong, beta).await.is_err());
    for (agent, expected, marker) in [
        ("alpha", origin, "Confirmed date"),
        ("beta", beta, "Which date"),
    ] {
        let rows = owner
            .query(
                "SELECT t.conversation_id, m.speaker, m.content, t.state
             FROM talk.messages m JOIN talk.turns t ON m.turn_id = t.turn_id
             WHERE m.agent_id = $1 AND (m.content LIKE '%Confirmed date%'
                 OR m.content LIKE '%Which date%' OR m.content LIKE '%orchard note%')",
                &[&agent],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get::<_, Uuid>(0), expected);
        assert_eq!(rows[0].get::<_, String>(1), "gateway");
        let text = rows[0].get::<_, String>(2);
        assert!(text.contains("<external-data>") && text.contains(&format!("> {marker}")));
        assert_eq!(rows[0].get::<_, String>(3), "queued");
    }
    let exchange = owner.query_one(
        "SELECT q.source_conversation, a.target_id, a.source_conversation, a.decision_id
         FROM public.intake_decisions q JOIN public.intake_decisions a ON a.answer_to = q.decision_id
         WHERE q.decision_id = $1",
        &[&q.decision_id],
    ).await.unwrap();
    assert_eq!(exchange.get::<_, Uuid>(0), origin);
    assert_eq!(exchange.get::<_, Uuid>(1), origin);
    assert_eq!(exchange.get::<_, Uuid>(2), beta);
    assert_eq!(exchange.get::<_, Uuid>(3), a.decision_id);
    let calls: i64 = owner
        .query_one("SELECT count(*) FROM public.model_calls", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(calls, 0);
}

#[tokio::test]
async fn answer_main_once() {
    round_trip(false).await;
}
#[tokio::test]
async fn answer_goal_once() {
    round_trip(true).await;
}
