INSERT INTO memory.channel_accounts (channel, key) VALUES ('sample', 'self');
INSERT INTO memory.channel_rooms (account_id, key)
SELECT account_id, room FROM memory.channel_accounts CROSS JOIN (VALUES ('a'), ('b')) AS rooms(room);
INSERT INTO memory.channel_messages (room_id, key, sender, ts, text, live)
SELECT r.room_id, m.key, r.account_id, now(), m.body, m.live
FROM memory.channel_rooms AS r JOIN (VALUES
    ('a', '1', 'The ferry will depart at nine.', true),
    ('a', '2', 'I saw the 9 am ferry on the schedule.', true),
    ('b', '3', 'First sailing is at 09:00.', true),
    ('b', '4', 'The ferry will depart at nine.', true),
    ('b', '5', 'The old timetable shows nine.', false)
) AS m(room, key, body, live) ON m.room = r.key ORDER BY m.key;
INSERT INTO talk.messages (uid, source, scope, role, content, content_sha256, conversation_id)
SELECT 'messages:ferry', 'messages', 'agents', 'user', 'The boat sets off at nine.', 'x', room_id::text
FROM memory.channel_rooms WHERE key = 'a';
