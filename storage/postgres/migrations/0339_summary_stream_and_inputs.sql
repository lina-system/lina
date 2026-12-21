-- Give every summary a typed stream and record the exact ordered input revisions it read (lina#1927).
-- Rollback: drop memory.summaries_for_message(bigint) and memory.summary_inputs; restore
-- memory.summaries_grade() and memory.store_summary(...) from 0336_summary_tree.sql; drop the
-- stream_kind, stream_id, holder columns and added constraints from memory.summaries.

ALTER TABLE memory.summaries
    ADD COLUMN stream_kind text NOT NULL DEFAULT 'talk'
        CHECK (stream_kind IN ('talk', 'room')),
    ADD COLUMN stream_id text,
    ADD COLUMN holder text NOT NULL DEFAULT 'owner'
        CHECK (holder = 'owner');

-- Backfill talk stream ids before requiring them on every row.
UPDATE memory.summaries SET stream_id = conversation_id::text WHERE stream_id IS NULL;

ALTER TABLE memory.summaries
    ALTER COLUMN stream_id SET NOT NULL,
    ADD CONSTRAINT summaries_stream_id_nonempty CHECK (btrim(stream_id) <> ''),
    ADD CONSTRAINT summaries_talk_stream_matches_conversation CHECK (
        stream_kind <> 'talk' OR stream_id = conversation_id::text
    ),
    ADD CONSTRAINT summaries_id_agent_holder_key UNIQUE (summary_id, agent_id, holder);

CREATE OR REPLACE FUNCTION memory.summaries_grade() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    NEW.stream_kind := coalesce(NEW.stream_kind, 'talk');
    IF NEW.stream_kind = 'talk' THEN
        NEW.stream_id := coalesce(NEW.stream_id, NEW.conversation_id::text);
        SELECT coalesce(array_agg(t.turn_id ORDER BY t.seq), '{}'), memory.lowest_grade(array_agg(t.grade))
        INTO NEW.turn_ids, NEW.grade
        FROM (
            SELECT turn_id, seq, memory.lowest_grade(array_agg(coalesce(grade, 'external'))) AS grade
            FROM talk.summary_inputs(NEW.conversation_id, NEW.from_turn, NEW.to_turn)
            GROUP BY turn_id, seq
        ) t;
    END IF;
    RETURN NEW;
END $$;

CREATE TABLE memory.summary_inputs (
    summary_id bigint NOT NULL,
    ordinal integer NOT NULL CHECK (ordinal >= 0),
    agent_id text NOT NULL,
    holder text NOT NULL DEFAULT 'owner' CHECK (holder = 'owner'),
    source_kind text NOT NULL CHECK (source_kind IN ('message', 'summary')),
    source_id text NOT NULL CHECK (btrim(source_id) <> ''),
    revision text NOT NULL CHECK (btrim(revision) <> ''),
    PRIMARY KEY (summary_id, ordinal),
    FOREIGN KEY (summary_id, agent_id, holder)
        REFERENCES memory.summaries (summary_id, agent_id, holder) ON DELETE CASCADE
);

-- Covers reverse lookups across depths (including agent_id for RLS) without reading memory.summaries.
CREATE INDEX summary_inputs_source ON memory.summary_inputs (source_kind, source_id, summary_id, agent_id);

SELECT public.lina_apply_agent_rls('memory.summary_inputs');
REVOKE ALL ON memory.summary_inputs FROM lina_app, PUBLIC;
GRANT SELECT, INSERT ON memory.summary_inputs TO lina_app;

-- Backfill existing talk summaries after the stream_id update so child revisions match current xmin.
INSERT INTO memory.summary_inputs (summary_id, ordinal, agent_id, holder, source_kind, source_id, revision)
SELECT s.summary_id,
       (row_number() OVER (PARTITION BY s.summary_id ORDER BY ti.seq, ti.message_id) - 1)::integer,
       s.agent_id,
       s.holder,
       'message',
       ti.message_id::text,
       ti.revision
FROM memory.summaries AS s
CROSS JOIN LATERAL talk.summary_inputs(s.conversation_id, s.from_turn, s.to_turn) AS ti
WHERE s.stream_kind = 'talk' AND s.depth = 0
UNION ALL
SELECT s.summary_id,
       (row_number() OVER (PARTITION BY s.summary_id ORDER BY d.from_turn) - 1)::integer,
       s.agent_id,
       s.holder,
       'summary',
       d.summary_id::text,
       d.summary_id::text || ':' || d.xmin::text
FROM memory.summaries AS s
JOIN memory.summaries AS d
  ON d.conversation_id = s.conversation_id
 AND d.agent_id = s.agent_id
 AND d.depth = s.depth - 1
 AND d.from_turn >= s.from_turn
 AND d.to_turn <= s.to_turn
WHERE s.stream_kind = 'talk' AND s.depth > 0;

CREATE OR REPLACE FUNCTION memory.store_summary(conv uuid, level_no integer, first_seq bigint, last_seq bigint,
    sources text[], result_text text) RETURNS void
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    input_kind text;
    source_ids text[];
    revisions text[];
    new_summary_id bigint;
    caller text := public.lina_current_agent();
BEGIN
    IF NOT talk.lock_conversation(conv) THEN
        RETURN;
    END IF;
    IF level_no = 0 THEN
        input_kind := 'message';
        SELECT coalesce(array_agg(r.source_id ORDER BY r.ord), '{}'),
               coalesce(array_agg(r.revision ORDER BY r.ord), '{}')
        INTO source_ids, revisions
        FROM (
            SELECT row_number() OVER (ORDER BY seq, message_id) - 1 AS ord,
                   message_id::text AS source_id,
                   revision
            FROM talk.summary_inputs(conv, first_seq, last_seq)
        ) r;
    ELSE
        input_kind := 'summary';
        SELECT coalesce(array_agg(r.source_id ORDER BY r.ord), '{}'),
               coalesce(array_agg(r.revision ORDER BY r.ord), '{}')
        INTO source_ids, revisions
        FROM (
            SELECT row_number() OVER (ORDER BY s.from_turn) - 1 AS ord,
                   s.summary_id::text AS source_id,
                   s.summary_id::text || ':' || s.xmin::text AS revision
            FROM memory.summaries s
            WHERE s.conversation_id = conv AND s.depth = level_no - 1
                AND s.from_turn >= first_seq AND s.to_turn <= last_seq
        ) r;
    END IF;
    IF revisions = sources THEN
        INSERT INTO memory.summaries (
            agent_id, holder, stream_kind, stream_id, conversation_id, depth, from_turn, to_turn, text
        )
        VALUES (
            caller, 'owner', 'talk', conv::text, conv, level_no, first_seq, last_seq, result_text
        )
        ON CONFLICT DO NOTHING
        RETURNING summary_id INTO new_summary_id;
        IF new_summary_id IS NOT NULL THEN
            INSERT INTO memory.summary_inputs (
                summary_id, ordinal, agent_id, holder, source_kind, source_id, revision
            )
            SELECT new_summary_id, (u.ord - 1)::integer, caller, 'owner', input_kind, u.source_id, u.revision
            FROM unnest(source_ids, revisions) WITH ORDINALITY AS u(source_id, revision, ord);
        END IF;
    END IF;
END $$;

-- Reverse lookup over memory.summary_inputs alone for every summary depth built on a message.
CREATE FUNCTION memory.summaries_for_message(msg_id bigint) RETURNS TABLE (summary_id bigint)
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    WITH RECURSIVE built(summary_id) AS (
        SELECT i.summary_id
        FROM memory.summary_inputs AS i
        WHERE i.source_kind = 'message' AND i.source_id = msg_id::text
        UNION
        SELECT i.summary_id
        FROM built AS b
        JOIN memory.summary_inputs AS i
          ON i.source_kind = 'summary' AND i.source_id = b.summary_id::text
    )
    SELECT summary_id FROM built ORDER BY summary_id;
$$;
REVOKE ALL ON FUNCTION memory.summaries_for_message(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.summaries_for_message(bigint) TO lina_app;
