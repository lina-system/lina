use super::*;

#[tokio::test]
async fn nightly_checks_channel_rooms_before_compiling_external_lines() {
    let db = alpha_db("nightly_channels");
    person_page(&db, "Ferry").await;
    db_batch(
        &db,
        include_str!("../../fixtures/channels/confirmation.sql"),
    )
    .await;
    let (m, script) = model();
    for (source, fact) in [
        ("msg:messages:ferry", "Boat leaves at 09:00."),
        ("chan:1", "First ferry at nine."),
        ("chan:2", "Same room claim."),
        ("chan:3", "Morning trip starts at nine."),
        ("chan:4", "Copied timetable."),
    ] {
        pj(
            &script,
            K::Ext,
            json!({"who":"Ferry", "when":"2026-01-10", "what":fact, "source_id":source}),
        );
    }
    let core = Core::start(&db, &m);
    until("all ferry facts", || async {
        (db_cnt(&db, "memory.lines WHERE page_slug='person:owner'").await == 5).then_some(())
    })
    .await;
    pj(
        &script,
        K::Pro,
        json!({"confirm": [
            {"line": 1, "by": [2]}, {"line": 2, "by": [4]},
            {"line": 3, "by": [2]}, {"line": 4, "by": [1]}, {"line": 5, "by": [2]}
        ]}),
    );
    pj(
        &script,
        K::Con,
        json!({"compiled_truth": "The ferry leaves at nine."}),
    );
    night(&db, &core).await;
    let requests = asked(&m, K::Pro);
    let evidence = vs(&requests[0].body["messages"][1], "content");
    has! { evidence; "chan:1", "chan:3", "channel:1", "channel:2", "conversation:1" };
    lacks! { evidence; "unknown", "The ferry will depart at nine.", "The old timetable shows nine." };
    let events: Vec<(String, Option<i64>)> = q2(&db, "SELECT l.text, e.channel_source FROM memory.line_events e JOIN memory.lines l USING (line_id) WHERE e.kind='confirmed' ORDER BY l.line_id", &[]).await;
    assert_eq!(
        events,
        [
            ("Boat leaves at 09:00.".into(), Some(1)),
            ("First ferry at nine.".into(), Some(3)),
            ("Morning trip starts at nine.".into(), None)
        ]
    );
    let compiled_input = &asked(&m, K::Con)[0].body.to_string();
    has! { compiled_input; "First ferry at nine.", "Morning trip starts at nine.", "Boat leaves at 09:00." };
    lacks! { compiled_input; "Same room claim.", "Copied timetable." };
    assert_eq!(compiled(&db, PAGE).await, "The ferry leaves at nine.");
    say(&core, "When does the ferry leave?").await;
    let turns = asked(&m, K::Turn);
    let card = sys(turns.last().unwrap());
    has! { card; "First ferry at nine.", "Boat leaves at 09:00." };
    lacks! { card; "Same room claim.", "Copied timetable." };
}
