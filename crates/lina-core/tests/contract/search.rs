use super::*;
use lina_core::permissions;
use lina_core::permissions::redact::SECRET;

/// A work record stored before the shared policy masked sign-in codes (lina#862), with the values it must not show.
const RECORD: &str = "\
Invoice INV-2026-0412 for the supplier, due 2026-12-31.
견적 금액 3,400,000원, 납기 2027년 1월 15일, 담당 구매팀.
Supplier portal sign-in, OTP: 7Q4K91
구매 포털 인증번호 58Z3T7 (5분 안에 입력)
Your verification code is 903XK2. Amount due 89,000원.
임시 비밀번호: Tmp48Rq2x
token: example-letmein";
const SIGN_IN: [&str; 5] = ["7Q4K91", "58Z3T7", "903XK2", "Tmp48Rq2x", "example-letmein"];

async fn search(core: &Core, token: &str, query: &str) -> Answer {
    send(
        client()
            .post(url(core, "/talk/search"))
            .header("x-lina-token", token)
            .json(&json!({"query": query})),
    )
    .await
}

#[tokio::test]
async fn conversation_search_opens_only_the_visible_message_in_each_chat() {
    let replies = vec![stream_reply("First reply."), stream_reply("Second reply.")];
    let (_db, store, _model, mut core) = setup_core("contract_chat_search", replies).await;
    for agent in ["alpha", "beta"] {
        talk(&core, agent, "Invoice 84000 due 2030-05-19").await;
    }
    let (_, hidden) = goal(&store, "alpha", "Review").await;
    assistant_at(
        &store,
        "alpha",
        &hidden.to_string(),
        "internal",
        "2030-05-19",
    )
    .await;
    let result = search(&core, TOKEN, "invoice").await;
    assert_eq!(result.status, 200);
    result.conforms("talk", "POST /talk/search");
    let body = result.json();
    let hits = arr(&body["matches"]);
    assert_eq!(hits.len(), 2);
    for agent in ["alpha", "beta"] {
        let history = get_ok(
            &core,
            "GET /agents/{agent}/talk",
            &format!("/agents/{agent}/talk"),
        )
        .await;
        let message = &history["messages"][0];
        let hit = hits.iter().find(|hit| hit["agent"] == agent).unwrap();
        assert_eq!(hit["id"], message["id"]);
        assert_eq!(hit["session_id"], history["session_id"]);
        assert_eq!(hit["timestamp"], message["timestamp"]);
        assert_eq!(hit["preview"], "Invoice 84000 due 2030-05-19");
    }
    for query in ["On my own", "[LINA app]", "%_"] {
        assert_eq!(
            search(&core, TOKEN, query).await.json()["matches"],
            json!([])
        );
    }
    assert_eq!(
        search(&core, TOKEN, "First reply").await.json()["matches"][0]["agent"],
        "alpha"
    );
    let device = "test-search-device";
    let pairing = store
        .shared(async |tx| {
            let id = permissions::pairing_start(tx, "phone", "ABCDEFGHJK", Duration::from_secs(60))
                .await?;
            permissions::pairing_redeem(tx, "ABCDEFGHJK", device)
                .await?
                .unwrap();
            Ok(id)
        })
        .await
        .unwrap();
    assert_eq!(search(&core, device, "Invoice").await.status, 200);
    store
        .shared(async |tx| permissions::pairing_remove(tx, pairing).await)
        .await
        .unwrap();
    for token in [device, "other-user"] {
        let revoked = search(&core, token, "Invoice").await;
        let history = send(
            client()
                .get(url(&core, "/agents/alpha/talk"))
                .header("x-lina-token", token),
        )
        .await;
        for response in [revoked, history] {
            assert_eq!(response.status, 401);
            assert!(!response.body.contains("Invoice"));
        }
    }
    let marker = "unrecorded-query".repeat(100);
    let invalid = search(&core, TOKEN, &marker).await;
    assert_eq!(invalid.status, 400);
    assert!(!invalid.body.contains("unrecorded-query"));
    assert!(!core.stop_reading().join("\n").contains("unrecorded-query"));
}

#[tokio::test]
async fn conversation_search_hides_sign_in_values_and_keeps_the_work_text() {
    let (db, _store, _model, mut core) = setup_core("contract_search_sign_in", vec![]).await;
    let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let session = Uuid::new_v4();
    owner.execute("INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, 'alpha', 'app', '')", &[&session]).await.unwrap();
    owner.execute("INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, role, scope, content, content_sha256, ts, native) VALUES ('record', 'agent', 'alpha', $1, $1, 'user', 'agent', $2, 'x', now(), '{}')", &[&session.to_string(), &RECORD]).await.unwrap();
    for value in SIGN_IN {
        assert_eq!(
            search(&core, TOKEN, value).await.json()["matches"],
            json!([])
        );
    }
    for (query, kept) in [
        (
            "Invoice INV",
            "Invoice INV-2026-0412 for the supplier, due 2026-12-31.".to_owned(),
        ),
        (
            "견적 금액",
            "견적 금액 3,400,000원, 납기 2027년 1월 15일, 담당 구매팀.".to_owned(),
        ),
        (
            "Supplier portal",
            format!("Supplier portal sign-in, OTP: {SECRET}"),
        ),
        (
            "구매 포털",
            format!("구매 포털 인증번호 {SECRET} (5분 안에 입력)"),
        ),
        (
            "Your verification",
            format!("Your verification code is {SECRET}. Amount due 89,000원."),
        ),
        ("임시 비밀번호", format!("임시 비밀번호: {SECRET}")),
        ("token:", format!("token: {SECRET}")),
    ] {
        let result = search(&core, TOKEN, query).await;
        let body = result.json();
        let hits = arr(&body["matches"]);
        assert_eq!(hits.len(), 1, "{query}");
        assert_eq!(hits[0]["id"], "record");
        let preview = hits[0]["preview"].as_str().unwrap();
        assert!(preview.contains(&kept), "{preview}");
        assert!(
            SIGN_IN.iter().all(|value| !result.body.contains(value)),
            "{preview}"
        );
    }
    let history = json!(talk_msgs(&core, "alpha").await).to_string();
    assert!(history.contains("Amount due 89,000원."));
    let log = core.stop_reading().join("\n");
    for value in SIGN_IN {
        assert!(!history.contains(value) && !log.contains(value), "{value}");
    }
}

#[tokio::test]
async fn conversation_search_masks_before_matching_and_skips_shared_and_internal_rows() {
    let (db, _store, model, mut core) = setup_core("contract_search_visibility", vec![]).await;
    let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let query = "distinct-search-only-phrase";
    assert_eq!(
        search(&core, TOKEN, query).await.json()["matches"],
        json!([])
    );
    let session = Uuid::new_v4();
    owner.execute("INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, 'alpha', 'app', '')", &[&session]).await.unwrap();
    owner.execute("INSERT INTO talk.messages (uid, source, agent_id, scope, role, content, content_sha256) VALUES ('messages:shared', 'messages', NULL, 'agents', 'user', 'shared parcel', 'x')", &[]).await.unwrap();
    let secret = "hidden-example-value";
    let text = format!(
        "{}\npassword={secret}\nInvoice 84000 due 2030-05-19",
        "lead ".repeat(60)
    );
    for (uid, content, native) in [
        ("old", text.as_str(), json!({})),
        ("internal", "private hook", json!({"hook": true})),
        (
            "forwarded",
            "private wrapper",
            json!({"forwarded": [{"from": "Team", "date": null, "text": format!("password={secret}\nParcel delivered") }]}),
        ),
        (
            "typed",
            "added context",
            json!({"input": {"parts": [{"type":"text", "text": text}]}}),
        ),
    ] {
        owner.execute("INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, role, scope, content, content_sha256, ts, native) VALUES ($1, 'agent', 'alpha', $2, $2, 'user', 'agent', $3, 'x', now(), $4)", &[&uid, &session.to_string(), &content, &native]).await.unwrap();
    }
    for query in [
        secret,
        "example-value",
        "private hook",
        "shared parcel",
        "private wrapper",
        "added context",
    ] {
        let result = search(&core, TOKEN, query).await;
        assert_eq!(result.json()["matches"], json!([]));
    }
    let forwarded = search(&core, TOKEN, "parcel delivered").await;
    assert_eq!(forwarded.json()["matches"][0]["id"], "forwarded");
    assert!(!forwarded.body.contains(secret));
    let result = search(&core, TOKEN, "84000").await;
    assert_eq!(result.headers["cache-control"], "no-store");
    let body = result.json();
    assert_eq!(arr(&body["matches"]).len(), 2);
    for hit in arr(&body["matches"]) {
        let preview = hit["preview"].as_str().unwrap();
        assert!(preview.contains("Invoice 84000 due 2030-05-19"));
        assert!(!preview.contains("example-value"));
    }
    let history = talk_msgs(&core, "alpha").await;
    assert!(!json!(history).to_string().contains(secret));
    owner
        .execute(
            "UPDATE world.agents SET model = NULL WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        search(&core, TOKEN, "84000").await.json()["matches"],
        json!([])
    );
    assert_eq!(
        req_get(&core, "/agents/alpha/talk")
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let log = core.stop_reading().join("\n");
    assert!(!log.contains(secret) && !log.contains(query));
    for request in model
        .requests()
        .iter()
        .chain(model.embedding_requests().iter())
    {
        assert!(!request.path.contains(query) && !request.body.to_string().contains(query));
    }
}
