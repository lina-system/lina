use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::{EXPORT, db_init, owner, store};

async fn setup(name: &str) -> (crate::support::Database, Client) {
    let db = db_init(name, &["alpha"]);
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    db.lina_core(&["keep", "channels", EXPORT]);
    let o = owner(&db).await;
    (db, o)
}

async fn msg_id(o: &Client, channel: &str, room: &str, key: &str) -> i64 {
    q1! {
        o,
        "SELECT m.message_id FROM memory.channel_messages AS m
         JOIN memory.channel_rooms AS r USING (room_id)
         JOIN memory.channel_accounts AS own ON own.account_id = r.account_id
         WHERE own.channel = $1 AND r.key = $2 AND m.key = $3",
        channel, room, key
    }
}

#[tokio::test]
async fn channel_search_keeps_messages_apart_and_filters_by_channel_and_person() {
    let (db, o) = setup("channel_search_apart").await;
    eq! { cnt! { o, "talk.messages" }, 0i64 };
    eq! { cnt! { o, "talk.conversations" }, 0i64 };

    let s = store(&db, 1).await;
    let empty: Vec<&str> = Vec::new();
    let by_sms: Vec<(String, String)> = srows! {
        &s, "alpha",
        "SELECT ref, origin FROM memory.search_channels($1, $2, NULL, 50)",
        empty, "sms" => |r| (r.get(0), r.get(1))
    };
    ok! { !by_sms.is_empty() };
    ok! { by_sms.iter().all(|(r, origin)| r.starts_with("chan:") && origin.starts_with("sms:")) };

    let jacket_id = msg_id(&o, "talk", "r-mira", "m3").await;
    let jacket: Vec<String> = srows! {
        &s, "alpha",
        "SELECT ref FROM memory.search_channels(ARRAY['jacket'], 'talk', NULL, 50)"
    };
    eq! { jacket, vec![format!("chan:{jacket_id}")] };

    // Before confirmation, two unlinked accounts with the same display name are never merged.
    let tavi_before: Vec<(String, String)> = srows! {
        &s, "alpha",
        "SELECT ref, origin FROM memory.search_channels($1, NULL, 'Tavi Orrin', 50)",
        empty => |r| (r.get(0), r.get(1))
    };
    ok! { !tavi_before.is_empty() };
    let tavi_channels: std::collections::BTreeSet<&str> = tavi_before
        .iter()
        .map(|(_, origin)| origin.split(':').next().unwrap())
        .collect();
    eq! { tavi_channels.len(), 1 };

    // Left-out rooms are excluded from both search_channels and open_channel_message.
    let notice_id = msg_id(&o, "talk", "r-notice", "n1").await;
    db.lina_core(&["keep", "channels", "leave-out", "talk", "t-rin", "r-notice"]);
    let notice_hits: Vec<String> = srows! {
        &s, "alpha",
        "SELECT ref FROM memory.search_channels(ARRAY['water'], 'talk', NULL, 50)"
    };
    ok! { notice_hits.is_empty() };
    let notice_open: Vec<String> = srows! {
        &s, "alpha",
        "SELECT text FROM memory.open_channel_message($1, 0, 100)",
        notice_id
    };
    ok! { notice_open.is_empty() };
}

#[tokio::test]
async fn confirm_links_person_search_and_split_separates_search_and_drops_cross_conclusions() {
    let (db, o) = setup("channel_search_confirm_split").await;
    let s = store(&db, 1).await;
    let empty: Vec<&str> = Vec::new();

    let m1 = msg_id(&o, "talk", "r-mira", "m1").await;
    let h3 = msg_id(&o, "talk", "r-hike", "h3").await;
    let m3 = msg_id(&o, "talk", "r-mira", "m3").await;
    let s1 = msg_id(&o, "sms", "+15550111", "s1").await;
    let talk_only = vec![
        format!("chan:{m1}"),
        format!("chan:{h3}"),
        format!("chan:{m3}"),
    ];
    let both_in_order = vec![
        format!("chan:{m1}"),
        format!("chan:{h3}"),
        format!("chan:{m3}"),
        format!("chan:{s1}"),
    ];
    let sms_only = vec![format!("chan:{s1}")];

    // Before confirm: Mira Solen returns talk only, and a conclusion cannot cite both accounts.
    let before: Vec<String> = srows! {
        &s, "alpha",
        "SELECT ref FROM memory.search_channels($1, NULL, 'Mira Solen', 50)",
        empty
    };
    eq! { before, talk_only };

    let page: String = sc! {
        &s, "alpha",
        |tx| Ok(tx.query_one("SELECT memory.page_for('person', 'Mira Solen', '{}', false, true)", &[]).await?.get(0))
    };
    let refused = s
        .scoped(&lina_core::store::AgentId::new("alpha"), async |tx| {
            tx.query_one(
                "SELECT memory.add_channel_line_sources($1, NULL, '2026-11-15', 'Mira met at the station after suggesting a warm jacket.', $2)",
                &[&page, &vec![m3, s1]],
            )
            .await?;
            Ok(())
        })
        .await;
    let err = refused.unwrap_err();
    match err {
        lina_core::store::StoreError::Postgres(pg) => {
            eq! { pg.code(), Some(&SqlState::INSUFFICIENT_PRIVILEGE) };
        }
        other => panic!("expected insufficient_privilege, got {other:?}"),
    }

    // Confirm: answering "same" links both accounts; search returns both channels in time order.
    eq! {
        db.lina_core(&["roster", "answer", "1", "same"]).trim(),
        "lina-core: pair 1: the same person"
    };
    let person_id: i64 = q1! { o, "SELECT person_id FROM memory.people WHERE NOT owner" };
    for who in ["Mira Solen", "Mira S.", &format!("roster:{person_id}")] {
        let got: Vec<String> = srows! {
            &s, "alpha",
            "SELECT ref FROM memory.search_channels($1, NULL, $2, 50)",
            empty, who
        };
        eq! { got, both_in_order, "search by {who}" };
    }

    // After confirm, a conclusion about Mira may cite both channels.
    let both_line: i64 = sc! {
        &s, "alpha",
        |tx| Ok(tx.query_one(
            "SELECT memory.add_channel_line_sources($1, NULL, '2026-11-15', 'Mira brought the printed trail map to the station.', $2)",
            &[&page, &vec![m3, s1]],
        ).await?.get::<_, Option<i64>>(0).expect("both_line added"))
    };
    let both_refs: Vec<String> = sc! {
        &s, "alpha",
        |tx| Ok(tx.query_one("SELECT memory.line_channel_refs($1)", &[&both_line]).await?.get(0))
    };
    eq! { both_refs, vec![format!("chan:{m3}"), format!("chan:{s1}")] };

    // A single-channel conclusion citing only talk, and a conclusion confirmed by the other side.
    let single_line: i64 = sc! {
        &s, "alpha",
        |tx| Ok(tx.query_one(
            "SELECT memory.add_channel_line_sources($1, NULL, '2026-11-14', 'Mira prefers wool gloves in winter.', $2)",
            &[&page, &vec![m3]],
        ).await?.get::<_, Option<i64>>(0).expect("single_line added"))
    };
    let cross_confirmed: i64 = sc! {
        &s, "alpha",
        |tx| Ok(tx.query_one(
            "SELECT memory.add_channel_line_sources($1, NULL, '2026-11-14', 'Mira catches the early train on Saturdays.', $2)",
            &[&page, &vec![m3]],
        ).await?.get::<_, Option<i64>>(0).expect("cross_confirmed added"))
    };
    ex! { o, "UPDATE memory.lines SET confirmed_by_channel = $1 WHERE line_id = $2", s1, cross_confirmed };
    sc! {
        &s, "alpha",
        |tx| {
            tx.execute("SELECT memory.set_compiled($1, 'Mira suggested a warm jacket and met at the station.')", &[&page]).await?;
            Ok(())
        }
    };

    // Split: separates the accounts; person search returns one channel only, and cross-side conclusions are gone.
    eq! {
        db.lina_core(&["roster", "split", "talk", "t-mira"]).trim(),
        "lina-core: split the account from its person"
    };
    let after_talk: Vec<String> = srows! {
        &s, "alpha",
        "SELECT ref FROM memory.search_channels($1, NULL, 'Mira Solen', 50)",
        empty
    };
    eq! { after_talk, talk_only };
    let after_sms: Vec<String> = srows! {
        &s, "alpha",
        "SELECT ref FROM memory.search_channels($1, NULL, 'Mira S.', 50)",
        empty
    };
    eq! { after_sms, sms_only };
    let after_roster: Vec<String> = srows! {
        &s, "alpha",
        "SELECT ref FROM memory.search_channels($1, NULL, $2, 50)",
        empty, format!("roster:{person_id}")
    };
    ok! { after_roster.is_empty() };

    let remaining: Vec<i64> =
        rows! { o, "SELECT line_id FROM memory.lines WHERE page_slug = $1 ORDER BY line_id", page };
    eq! { remaining, vec![single_line] };
    let compiled: String =
        q1! { o, "SELECT compiled_truth FROM memory.pages WHERE slug = $1", page };
    eq! { compiled, "" };
}

#[tokio::test]
async fn repeated_channel_line_attaches_additional_linked_sources_and_drops_on_split() {
    let (db, o) = setup("channel_search_repeated_sources").await;
    let s = store(&db, 1).await;
    let m3 = msg_id(&o, "talk", "r-mira", "m3").await;
    let s1 = msg_id(&o, "sms", "+15550111", "s1").await;
    let page: String = sc! {
        &s, "alpha",
        |tx| Ok(tx.query_one("SELECT memory.page_for('person', 'Mira Solen', '{}', false, true)", &[]).await?.get(0))
    };
    const FACT: &str = "Mira coordinated the weekend station departure.";

    // Create the conclusion citing only talk (m3).
    let line_id: i64 = sc! {
        &s, "alpha",
        |tx| Ok(tx.query_one(
            "SELECT memory.add_channel_line_sources($1, NULL, '2026-11-14', $2, $3)",
            &[&page, &FACT, &vec![m3]],
        ).await?.get::<_, Option<i64>>(0).expect("initial line added"))
    };

    // Before confirm, repeating the same text with an unlinked sms source must be refused.
    let refused = s
        .scoped(&lina_core::store::AgentId::new("alpha"), async |tx| {
            tx.query_one(
                "SELECT memory.add_channel_line_sources($1, NULL, '2026-11-15', $2, $3)",
                &[&page, &FACT, &vec![s1]],
            )
            .await?;
            Ok(())
        })
        .await;
    match refused.unwrap_err() {
        lina_core::store::StoreError::Postgres(pg) => {
            eq! { pg.code(), Some(&SqlState::INSUFFICIENT_PRIVILEGE) };
        }
        other => panic!("expected insufficient_privilege, got {other:?}"),
    }
    let refs_before: Vec<String> = sc! {
        &s, "alpha",
        |tx| Ok(tx.query_one("SELECT memory.line_channel_refs($1)", &[&line_id]).await?.get(0))
    };
    eq! { refs_before, vec![format!("chan:{m3}")] };

    // After confirm, repeating the same text with [m3, s1] attaches s1 to the existing line.
    eq! {
        db.lina_core(&["roster", "answer", "1", "same"]).trim(),
        "lina-core: pair 1: the same person"
    };
    let repeated: Option<i64> = sc! {
        &s, "alpha",
        |tx| Ok(tx.query_one(
            "SELECT memory.add_channel_line_sources($1, NULL, '2026-11-15', $2, $3)",
            &[&page, &FACT, &vec![m3, s1]],
        ).await?.get(0))
    };
    eq! { repeated, None };
    let refs_after: Vec<String> = sc! {
        &s, "alpha",
        |tx| Ok(tx.query_one("SELECT memory.line_channel_refs($1)", &[&line_id]).await?.get(0))
    };
    eq! { refs_after, vec![format!("chan:{m3}"), format!("chan:{s1}")] };

    // Splitting separates the accounts and drops the conclusion that now cites both sides.
    eq! {
        db.lina_core(&["roster", "split", "talk", "t-mira"]).trim(),
        "lina-core: split the account from its person"
    };
    eq! { cnt! { o, "memory.lines WHERE line_id = $1", line_id }, 0i64 };
}
