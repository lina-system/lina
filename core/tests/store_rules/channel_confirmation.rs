use crate::*;

#[tokio::test]
async fn independent_rooms_confirm_repeated_facts_and_keep_the_source_kind() {
    let (db, o) = open_owner("channel_confirmation").await;
    exec(&o, include_str!("../fixtures/channels/confirmation.sql")).await;
    let a = agent(&db, "alpha").await;
    let page: String = one(
        &a,
        "SELECT memory.page_for('person','ferry','{}',false,true)",
        &[],
    )
    .await;
    let add = async |text: &str, source: i64| {
        one::<Option<i64>>(
            &a,
            "SELECT channels.add_line($1,NULL,current_date,$2,$3)",
            &[&page, &text, &source],
        )
        .await
    };
    for (text, second) in [
        ("two rooms", 3),
        ("one room", 2),
        ("a copy", 4),
        ("backlog", 5),
    ] {
        add(text, 1).await.unwrap();
        assert_eq!(add(text, second).await, None);
    }
    let mixed = add("mixed", 1).await.unwrap();
    let kept: i64 = one(
        &o,
        "SELECT message_id FROM talk.messages WHERE uid = 'messages:ferry'",
        &[],
    )
    .await;
    run(
        &a,
        "SELECT memory.add_line($1,NULL,current_date,'mixed',ARRAY[$2::bigint])",
        &[&page, &kept],
    )
    .await;
    exec(
        &a,
        "SELECT memory.confirm_repeated(); SELECT memory.confirm_repeated()",
    )
    .await;
    let events = "SELECT l.text, e.sources, e.channel_source FROM memory.line_events e JOIN memory.lines l USING (line_id) WHERE e.kind = 'confirmed' ORDER BY l.text";
    let rows: Vec<(String, Vec<i64>, Option<i64>)> = q3(&o, events, &[]).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0], ("backlog".to_owned(), vec![], Some(5)));
    assert_eq!(rows[2], ("two rooms".to_owned(), vec![], Some(3)));
    assert!(
        one::<bool>(
            &o,
            "SELECT confirmed FROM memory.lines WHERE line_id=$1",
            &[&mixed]
        )
        .await
    );
    refused! { &a, SqlState::INSUFFICIENT_PRIVILEGE =>
        "SELECT * FROM channels.messages";
        "SELECT * FROM memory.line_channel_sources";
        "SELECT * FROM channels.rooms";
    }
    exec(&o, "DELETE FROM channels.messages WHERE key = '3'").await;
    assert!(
        !one::<bool>(
            &o,
            "SELECT confirmed FROM memory.lines WHERE text='two rooms'",
            &[]
        )
        .await
    );
}

#[tokio::test]
async fn a_channel_confirmation_requires_readable_evidence_on_the_page() {
    let (db, o) = open_owner("channel_access").await;
    exec(&o, include_str!("../fixtures/channels/confirmation.sql")).await;
    let a = agent(&db, "alpha").await;
    let b = agent(&db, "beta").await;
    let page: String = one(
        &a,
        "SELECT memory.page_for('person','ferry','{}',true,true)",
        &[],
    )
    .await;
    let add = async |text: &str, source: i64| {
        one::<i64>(
            &a,
            "SELECT channels.add_line($1,NULL,current_date,$2,$3)",
            &[&page, &text, &source],
        )
        .await
    };
    let line = add("Nine o'clock sailing", 1).await;
    add("First boat at nine", 2).await;
    add("The boat sails at 09:00", 4).await;
    add("An old schedule", 5).await;
    let confirm = |id| format!("SELECT memory.confirm_line({line},{id},true)");
    for id in [2, 3, 4] {
        assert_refused(&a, &confirm(id), SqlState::INSUFFICIENT_PRIVILEGE).await;
    }
    let earlier = add("Nine sharp", 1).await;
    exec(&a, &format!("SELECT memory.confirm_line({earlier},5,true)")).await;
    add("Morning departure at nine", 3).await;
    assert_refused(&b, &confirm(3), SqlState::INSUFFICIENT_PRIVILEGE).await;
    assert_eq!(
        count_of(
            &b,
            "SELECT count(*) FROM memory.promotion_sources($1)",
            &[&line]
        )
        .await,
        0
    );
    for room in ["a", "b"] {
        let exclude = "UPDATE channels.rooms SET left_out = $1 WHERE key = $2";
        run(&o, exclude, &[&true, &room]).await;
        assert_refused(&a, &confirm(3), SqlState::INSUFFICIENT_PRIVILEGE).await;
        run(&o, exclude, &[&false, &room]).await;
    }
    exec(&a, &confirm(3)).await;
    let proof = "SELECT confirmed_by, confirmed_by_channel FROM memory.lines WHERE line_id=$1";
    assert_eq!(r2::<Option<i64>, i64>(&a, proof, &[&line]).await, (None, 3));
}

#[tokio::test]
async fn the_collectors_original_of_a_channel_message_is_no_second_source() {
    let (db, o) = open_owner("channel_copy_counts").await;
    exec(&o, include_str!("../fixtures/channels/confirmation.sql")).await;
    exec(
        &o,
        "INSERT INTO talk.messages (uid, source, scope, role, content, content_sha256, conversation_id)
         VALUES ('messages:original', 'messages', 'agents', 'user', 'The ferry will depart at  NINE.', 'y', 'a')",
    )
    .await;
    let a = agent(&db, "alpha").await;
    let page: String = one(
        &a,
        "SELECT memory.page_for('person','ferry','{}',false,true)",
        &[],
    )
    .await;
    for (uid, source, sources) in [
        ("messages:original", 1i64, 1),
        ("messages:ferry", 1, 2),
        // Another room's message with the same text is taken for a copy too.
        ("messages:original", 4, 1),
    ] {
        let text = format!("{uid} {source}");
        let line: i64 = one(
            &a,
            "SELECT channels.add_line($1,NULL,current_date,$2,$3)",
            &[&page, &text, &source],
        )
        .await;
        let kept: i64 = one(
            &o,
            "SELECT message_id FROM talk.messages WHERE uid = $1",
            &[&uid],
        )
        .await;
        run(
            &a,
            "SELECT memory.add_line($1,NULL,current_date,$2,ARRAY[$3::bigint])",
            &[&page, &text, &kept],
        )
        .await;
        let counted: i64 = one(
            &a,
            "SELECT independent_sources FROM memory.line_trust_evidence(ARRAY[$1::bigint])",
            &[&line],
        )
        .await;
        assert_eq!(counted, sources, "{text}");
    }
}
