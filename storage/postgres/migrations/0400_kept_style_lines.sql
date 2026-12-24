-- A learned talking style line outlives its source messages (lina#2572). Forgetting a message takes its link and its
-- words out of the style records, and a spoken line goes only with the last message that says it. A lost source never
-- lowers an adopted line, and an edited message withdraws nothing.
-- Rollback: recreate memory.recompute_style_state, talk.style_on_message_forget, talk.style_on_message_correction,
--     memory.withdraw_style_message_sources, memory.withdraw_stale_style_message_revision and the trigger
--     style_withdraw_on_message_correction as in 0359_style_lines.sql, the first two with CREATE OR REPLACE and the
--     other three with their REVOKE lines, which a new function needs again:
--     REVOKE ALL ON FUNCTION memory.withdraw_style_message_sources(bigint[], timestamptz) FROM PUBLIC, lina_app;
--     REVOKE ALL ON FUNCTION memory.withdraw_stale_style_message_revision(bigint, text, timestamptz)
--         FROM PUBLIC, lina_app;
--     REVOKE ALL ON FUNCTION talk.style_on_message_correction() FROM PUBLIC, lina_app;
--     then DROP FUNCTION memory.forget_style_message(text, bigint, text).

DROP TRIGGER style_withdraw_on_message_correction ON talk.messages;
DROP FUNCTION talk.style_on_message_correction();
DROP FUNCTION memory.withdraw_stale_style_message_revision(bigint, text, timestamptz);

-- As in 0359, but only two later contrary episodes lower an adopted line.
CREATE OR REPLACE FUNCTION memory.recompute_style_state(
    p_agent_id text,
    p_style_id uuid,
    p_at timestamptz
) RETURNS TABLE (
    status text,
    support_episodes integer,
    support_days integer,
    contrary_episodes integer
)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_row memory.style_lines%ROWTYPE;
    v_support_ep integer := 0;
    v_support_days integer := 0;
    v_contrary_ep integer := 0;
    v_later_contrary_ep integer := 0;
    v_last_ev timestamptz;
    v_max_seq bigint := 0;
    v_new_status text;
    v_new_adopted_at timestamptz;
    v_new_adopted_on date;
    v_new_adopted_seq bigint;
BEGIN
    SELECT * INTO v_row
    FROM memory.style_lines AS s
    WHERE s.agent_id = p_agent_id
      AND s.style_id = p_style_id
    FOR UPDATE;

    IF NOT FOUND OR v_row.status = 'forgotten' THEN
        RETURN;
    END IF;

    SELECT coalesce(max(e.evidence_seq), 0),
           max(e.observed_on::timestamptz)
      INTO v_max_seq, v_last_ev
    FROM memory.style_evidence AS e
    WHERE e.agent_id = p_agent_id
      AND e.style_id = p_style_id;

    SELECT coalesce(count(DISTINCT e.episode_key), 0)::integer,
           coalesce(count(DISTINCT e.observed_on), 0)::integer
      INTO v_support_ep, v_support_days
    FROM memory.style_evidence AS e
    WHERE e.agent_id = p_agent_id
      AND e.style_id = p_style_id
      AND e.sign = 1;

    SELECT coalesce(count(DISTINCT e.episode_key), 0)::integer
      INTO v_contrary_ep
    FROM memory.style_evidence AS e
    WHERE e.agent_id = p_agent_id
      AND e.style_id = p_style_id
      AND e.sign = -1;

    v_new_status := v_row.status;
    v_new_adopted_at := v_row.adopted_at;
    v_new_adopted_on := v_row.adopted_on;
    v_new_adopted_seq := v_row.adopted_after_seq;

    IF v_row.status = 'candidate' THEN
        IF v_support_ep >= 3 AND v_support_days >= 2 AND v_contrary_ep = 0 THEN
            v_new_status := 'adopted';
            v_new_adopted_at := v_at;
            v_new_adopted_on := v_at::date;
            v_new_adopted_seq := v_max_seq;
        END IF;
    ELSIF v_row.status = 'adopted' THEN
        SELECT coalesce(count(DISTINCT e.episode_key), 0)::integer
          INTO v_later_contrary_ep
        FROM memory.style_evidence AS e
        WHERE e.agent_id = p_agent_id
          AND e.style_id = p_style_id
          AND e.sign = -1
          AND e.evidence_seq > coalesce(v_row.adopted_after_seq, 0);

        IF v_later_contrary_ep >= 2 THEN
            v_new_status := 'candidate';
            v_new_adopted_at := NULL;
            v_new_adopted_on := NULL;
            v_new_adopted_seq := NULL;
        END IF;
    END IF;

    UPDATE memory.style_lines
    SET status = v_new_status,
        adopted_at = v_new_adopted_at,
        adopted_on = v_new_adopted_on,
        adopted_after_seq = v_new_adopted_seq,
        last_evidenced_at = v_last_ev
    WHERE agent_id = p_agent_id AND style_id = p_style_id;

    IF v_new_status IS DISTINCT FROM v_row.status THEN
        INSERT INTO memory.style_events (
            agent_id, holder, style_id, reason, from_status, to_status, note
        ) VALUES (
            p_agent_id,
            'owner',
            p_style_id,
            CASE WHEN v_new_status = 'adopted' THEN 'adopted' ELSE 'demoted' END,
            v_row.status,
            v_new_status,
            CASE WHEN v_new_status = 'adopted' THEN 'adoption gate satisfied' ELSE 'two later contrary episodes' END
        );
    END IF;

    RETURN QUERY SELECT v_new_status, v_support_ep, v_support_days, v_contrary_ep;
END $$;

-- Called while the forgotten message is locked: the message comes first, then its lines. It locks no other message.
-- The status stays as it is, so forgetting a contrary message does not adopt a candidate either.
CREATE FUNCTION memory.forget_style_message(
    p_agent_id text,
    p_message_id bigint,
    p_message_uid text
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_ids uuid[];
    v_gone uuid[];
BEGIN
    SELECT array_agg(locked.style_id) INTO v_ids
    FROM (
        SELECT s.style_id
        FROM memory.style_lines AS s
        WHERE s.style_id IN (SELECT e.style_id FROM memory.style_evidence AS e WHERE e.message_id = p_message_id)
        ORDER BY s.agent_id, s.style_id
        FOR UPDATE
    ) AS locked;

    DELETE FROM memory.style_evidence WHERE message_id = p_message_id;
    DELETE FROM memory.corrections
    WHERE agent_id = p_agent_id AND message_uid = p_message_uid AND about = 'style';

    -- A spoken line is the person's sentence. Remove the row, not only the words: the hash of a 'forgotten' line would
    -- refuse the same sentence when the person says it again.
    SELECT array_agg(s.style_id) INTO v_gone
    FROM memory.style_lines AS s
    WHERE s.style_id = ANY (v_ids) AND s.kind = 'said' AND s.status <> 'forgotten'
        AND NOT EXISTS (
            SELECT FROM memory.style_evidence AS e WHERE e.style_id = s.style_id AND e.sign = 1
        );
    DELETE FROM memory.style_evidence WHERE style_id = ANY (v_gone);
    DELETE FROM memory.style_events WHERE style_id = ANY (v_gone);
    DELETE FROM memory.style_lines WHERE style_id = ANY (v_gone);

    -- The text may be the forgotten message's own spelling, so take the earliest kept one. A message has one correction,
    -- which holds the last sentence recorded from it: the hash tells whether that is this line's. If none is, the text
    -- stays: unless a kept source was edited, it differs from what that says in capitals, spacing and Unicode form only.
    UPDATE memory.style_lines AS s
    SET last_evidenced_at = (
            SELECT max(e.observed_on::timestamptz) FROM memory.style_evidence AS e WHERE e.style_id = s.style_id
        ),
        statement = coalesce((
            SELECT c.detail->>'statement'
            FROM memory.style_evidence AS e
            JOIN memory.corrections AS c USING (correction_id)
            WHERE e.style_id = s.style_id AND e.sign = 1
                AND memory.style_statement_hash(
                    s.kind, s.context_goal, s.context_time, s.context_state, c.detail->>'statement'
                ) = s.statement_hash
            ORDER BY e.evidence_seq
            LIMIT 1
        ), s.statement)
    WHERE s.style_id = ANY (v_ids) AND s.status <> 'forgotten';

    INSERT INTO memory.style_events (agent_id, holder, style_id, reason, note)
    SELECT s.agent_id, 'owner', s.style_id, 'source_withdrawn', 'source message forgotten'
    FROM memory.style_lines AS s
    WHERE s.style_id = ANY (v_ids);
END $$;
REVOKE ALL ON FUNCTION memory.forget_style_message(text, bigint, text) FROM PUBLIC, lina_app;

CREATE OR REPLACE FUNCTION talk.style_on_message_forget() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.forget_style_message(NEW.agent_id, NEW.message_id, NEW.uid);
    RETURN NULL;
END $$;
DROP FUNCTION memory.withdraw_style_message_sources(bigint[], timestamptz);
