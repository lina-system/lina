use crate::*;

#[tokio::test]
async fn channel_search_functions_keep_tables_private_and_enforce_scope_and_links() {
    let (db, o) = open_owner("store_rules_channel_search").await;
    exec(
        &o,
        "INSERT INTO memory.channel_accounts (channel, key, name, read_since) VALUES
            ('talk', 'own-t', 'Owner', now()),
            ('sms', 'own-s', 'Owner', now()),
            ('talk', 'mira-t', 'Mira Solen', NULL),
            ('sms', 'mira-s', 'Mira S.', NULL);
         INSERT INTO memory.channel_rooms (account_id, key, name)
         SELECT account_id, 'r-t', 'Mira Solen' FROM memory.channel_accounts WHERE key = 'own-t';
         INSERT INTO memory.channel_rooms (account_id, key, name)
         SELECT account_id, 'r-s', 'Mira S.' FROM memory.channel_accounts WHERE key = 'own-s';
         INSERT INTO memory.channel_messages (room_id, key, sender, ts, text, live)
         SELECT r.room_id, 'm1', s.account_id, '2026-11-14T08:00:00Z', 'Bring a warm jacket.', false
         FROM memory.channel_rooms r, memory.channel_accounts s WHERE r.key = 'r-t' AND s.key = 'mira-t';
         INSERT INTO memory.channel_messages (room_id, key, sender, ts, text, live)
         SELECT r.room_id, 's1', s.account_id, '2026-11-15T08:00:00Z', 'At the station now.', false
         FROM memory.channel_rooms r, memory.channel_accounts s WHERE r.key = 'r-s' AND s.key = 'mira-s';",
    )
    .await;

    let a = agent(&db, "alpha").await;
    let b = agent(&db, "beta").await;

    // lina_app keeps no direct table access to channel or roster tables.
    refused! { &a, SqlState::INSUFFICIENT_PRIVILEGE =>
        "SELECT * FROM memory.channel_messages";
        "SELECT * FROM memory.channel_rooms";
        "SELECT * FROM memory.channel_accounts";
        "SELECT * FROM memory.people";
        "SELECT * FROM memory.person_links";
        "SELECT * FROM memory.line_channel_sources";
    }

    let m1: i64 = one(
        &o,
        "SELECT message_id FROM memory.channel_messages WHERE key = 'm1'",
        &[],
    )
    .await;
    let s1: i64 = one(
        &o,
        "SELECT message_id FROM memory.channel_messages WHERE key = 's1'",
        &[],
    )
    .await;
    let priv_page: String = one(
        &a,
        "SELECT memory.page_for('person', 'Mira', '{}', true, true)",
        &[],
    )
    .await;

    // Unlinked accounts cannot be cited together; empty source list is rejected.
    errs! {
        a.query_one("SELECT memory.add_channel_line_sources($1, NULL, current_date, 'Cross claim', $2)", &[&priv_page, &vec![m1, s1]]).await => SqlState::INSUFFICIENT_PRIVILEGE;
        a.query_one("SELECT memory.add_channel_line_sources($1, NULL, current_date, 'Empty claim', $2)", &[&priv_page, &Vec::<i64>::new()]).await => SqlState::CHECK_VIOLATION;
    }

    // Single-source private line refs stay hidden from another agent.
    let priv_line: i64 = one(
        &a,
        "SELECT memory.add_channel_line_sources($1, NULL, current_date, 'Warm jacket note', $2)",
        &[&priv_page, &vec![m1]],
    )
    .await;
    check! {
        one::<Vec<String>>(&a, "SELECT memory.line_channel_refs($1)", &[&priv_line]).await => vec![format!("chan:{m1}")];
        one::<Vec<String>>(&b, "SELECT memory.line_channel_refs($1)", &[&priv_line]).await => Vec::<String>::new();
    }

    // Left-out rooms are hidden from open_channel_message and search_channels.
    exec(
        &o,
        "UPDATE memory.channel_rooms SET left_out = true WHERE key = 'r-s'",
    )
    .await;
    check! {
        count_of(&a, "SELECT count(*) FROM memory.open_channel_message($1, 0, 100)", &[&s1]).await => 0;
        count_of(&a, "SELECT count(*) FROM memory.search_channels(ARRAY[]::text[], 'sms', NULL, 50)", &[]).await => 0;
    }
}

#[tokio::test]
async fn long_messages_are_found_through_their_own_index_without_reading_the_short_ones() {
    let (db, o) = open_owner("store_rules_channel_long").await;
    exec(
        &o,
        "INSERT INTO memory.channel_accounts (channel, key, name, read_since) VALUES
            ('talk', 'own', 'Owner', now()), ('talk', 'mira', 'Mira Solen', NULL);
         INSERT INTO memory.channel_rooms (account_id, key, left_out)
         SELECT account_id, room, room = 'closed'
         FROM memory.channel_accounts, unnest(ARRAY['open', 'closed']) AS room WHERE key = 'own';
         INSERT INTO memory.channel_messages (room_id, key, sender, ts, text, live)
         SELECT r.room_id, m.key, s.account_id, '2026-11-14T08:00:00Z'::timestamptz + m.after * interval '1 second',
             m.text, false
         FROM (SELECT 'open', 'short' || n, n, 'note ' || n FROM generate_series(1, 5000) AS n
               UNION ALL VALUES
                   ('open', 'at-limit', 6000, repeat('x', 19993) || 'lantern'),
                   ('open', 'over-limit', 6001, repeat('x', 19994) || 'lantern'),
                   ('open', 'over-other', 6002, repeat('x', 20001)),
                   ('closed', 'over-closed', 6003, repeat('x', 19994) || 'lantern')
              ) AS m (room, key, after, text)
         JOIN memory.channel_rooms AS r ON r.key = m.room
         CROSS JOIN memory.channel_accounts AS s WHERE s.key = 'mira';
         ANALYZE memory.channel_messages;",
    )
    .await;
    let expected = q1::<String>(
        &o,
        "SELECT 'chan:' || message_id FROM memory.channel_messages
         WHERE key IN ('at-limit', 'over-limit') ORDER BY ts",
        &[],
    )
    .await;

    let app = agent(&db, "alpha").await;
    let found = "SELECT ref FROM memory.search_channels(ARRAY['lantern'], 'talk', NULL, 50)";
    check! { q1::<String>(&app, found, &[]).await => expected; }

    // The statistics of a backend are its own until they are flushed.
    exec(&app, "SELECT pg_stat_force_next_flush()").await;
    check! {
        count_of(&o, "SELECT count(*) FROM pg_stat_user_indexes
            WHERE schemaname = 'memory' AND indexrelname = 'channel_messages_long' AND idx_scan > 0", &[]).await => 1;
    }

    // Another person's session finds none of the owner's messages, long ones included.
    exec(&app, "SET lina.holder = 'roster:999'").await;
    check! { q1::<String>(&app, found, &[]).await => Vec::<String>::new(); }
}
