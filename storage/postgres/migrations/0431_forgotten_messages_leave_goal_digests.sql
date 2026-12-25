-- A goal digest quotes messages word for word, also as items of the request ledger. So does the note that tells a running
-- goal turn what the person said elsewhere (lina#2216). When a message is forgotten, its words leave every row that
-- quoted it, in the same transaction. The title and direction of the goal stay, also where they repeat the message:
-- a provisional choice that waits for the owner's decision.
-- A row written since then names its quotes in native.quoted, [{"message", "from", "to"}]: the text of that message
-- between two distances, in characters, from the end of the content. An older row is matched by its exact line.
-- Rollback: DROP TRIGGER messages_leave_digests ON talk.messages; DROP TRIGGER messages_digest_parts ON talk.messages;
-- DROP FUNCTION talk.messages_leave_digests(), talk.messages_digest_parts(), talk.withdraw_quotes(bigint),
-- talk.withdraw_unnamed_quotes(talk.messages), talk.replace_line(text, text, text), talk.ledger_line(text);
-- DROP INDEX talk.messages_quoted.

CREATE INDEX messages_quoted ON talk.messages USING gin ((native -> 'quoted') jsonb_path_ops) WHERE native ? 'quoted';

-- Each update takes the events lock (talk.messages_emit_event), which a forget holds before it withdraws anything.
CREATE FUNCTION talk.withdraw_quotes(gone bigint) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    marker CONSTANT text := 'This item was forgotten.';
    quoting record;
    cut record;
    grown integer;
BEGIN
    FOR quoting IN
        SELECT m.message_id, m.content, m.native -> 'quoted' AS quoted
        FROM talk.messages AS m
        WHERE m.native ? 'quoted' AND m.native -> 'quoted' @> jsonb_build_array(jsonb_build_object('message', gone))
        ORDER BY m.message_id
        FOR NO KEY UPDATE
    LOOP
        -- The first quote in the text goes first: that moves no later one, which is measured from the end.
        FOR cut IN
            SELECT q."from", q."to"
            FROM jsonb_to_recordset(quoting.quoted) AS q (message bigint, "from" integer, "to" integer)
            WHERE q.message = gone
            ORDER BY q."from" DESC
        LOOP
            grown := length(marker) - (cut."from" - cut."to");
            quoting.content := left(quoting.content, length(quoting.content) - cut."from") || marker
                || right(quoting.content, cut."to");
            -- A forwarded or pasted part is quoted inside its message and goes with it.
            quoting.quoted := (
                SELECT coalesce(jsonb_agg(jsonb_build_object('message', q.message,
                    'from', q."from" + CASE WHEN q."from" > cut."from" THEN grown ELSE 0 END,
                    'to', q."to" + CASE WHEN q."to" >= cut."from" THEN grown ELSE 0 END)), '[]')
                FROM jsonb_to_recordset(quoting.quoted) AS q (message bigint, "from" integer, "to" integer)
                WHERE q."from" > cut."from" OR q."to" < cut."to"
            );
        END LOOP;
        UPDATE talk.messages AS m
        SET content = quoting.content,
            content_sha256 = encode(sha256(convert_to(quoting.content, 'UTF8')), 'hex'),
            native = m.native || jsonb_build_object('quoted', quoting.quoted, 'quote_withdrawn', true)
        WHERE m.message_id = quoting.message_id;
    END LOOP;
END $$;
REVOKE ALL ON FUNCTION talk.withdraw_quotes(bigint) FROM PUBLIC;

-- Replaces each whole line, or run of lines, equal to `line`. The second pass finds one that shares its line end with
-- the one before it.
CREATE FUNCTION talk.replace_line(content text, line text, shown text) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT left(replace(replace(content || E'\n', E'\n' || line || E'\n', E'\n' || shown || E'\n'),
        E'\n' || line || E'\n', E'\n' || shown || E'\n'), -1);
$$;
REVOKE ALL ON FUNCTION talk.replace_line(text, text, text) FROM PUBLIC;

-- As lina_core's ledger::clipped_summary. The white space is listed as Rust has it: what \s matches depends on the locale.
CREATE FUNCTION talk.ledger_line(words text) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT left(btrim(regexp_replace(words, '[\u0009-\u000d\u0020\u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+', ' ', 'g')), 240);
$$;
REVOKE ALL ON FUNCTION talk.ledger_line(text) FROM PUBLIC;

-- For rows written before native.quoted. `gone` is the message as it was before the forget.
CREATE FUNCTION talk.withdraw_unnamed_quotes(gone talk.messages) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    marker CONSTANT text := 'This item was forgotten.';
    heading CONSTANT text := E'\nEarlier in this conversation:\n';
    -- Without the first line the core writes above the words of a user row.
    words text := CASE WHEN gone.role = 'user' THEN regexp_replace(gone.content, '^.*?\n\n', '') ELSE gone.content END;
    prefix text := CASE WHEN gone.role = 'user' THEN '- person: ' ELSE '- you: ' END;
    ledger CONSTANT text := E'\nRequest ledger:\n';
    elsewhere CONSTANT text := E'\nThe person said about this goal:\n';
    -- What the request ledger keeps of a message: its words on one line, cut to 240 characters.
    item text := talk.ledger_line(words);
    anywhere text;
    quoting record;
    owner talk.messages;
    part text;
    told text[];
    whole text;
    line text;
    shown text;
BEGIN
    IF gone.role NOT IN ('user', 'assistant') OR gone.content = '' THEN
        RETURN;
    END IF;

    -- The entries of the goal's own conversation carry no id. The line is left alone while a live message of the
    -- conversation could have put the same line there.
    IF EXISTS (SELECT FROM talk.conversations AS c WHERE c.conversation_id::text = gone.session_id AND c.kind = 'goal')
        AND NOT EXISTS (
            SELECT FROM talk.messages AS o,
                LATERAL (SELECT CASE WHEN o.role = 'user' THEN regexp_replace(o.content, '^.*?\n\n', '')
                    ELSE o.content END AS said) AS other
            WHERE o.agent_id = gone.agent_id AND o.session_id = gone.session_id AND o.message_id <> gone.message_id
                AND o.forgotten_at IS NULL AND (o.native ? 'digest') IS NOT TRUE
                AND (o.role = gone.role AND starts_with(other.said || E'\n', words || E'\n')
                    OR strpos(o.content, E'\n' || prefix || words) > 0)
        )
    THEN
        UPDATE talk.messages AS m
        SET content = r.content, content_sha256 = encode(sha256(convert_to(r.content, 'UTF8')), 'hex'),
            native = m.native || '{"quote_withdrawn": true}'
        FROM talk.messages AS d, LATERAL (SELECT strpos(d.content, heading) AS at) AS h,
            LATERAL (SELECT left(d.content, h.at - 1)
                || talk.replace_line(substr(d.content, h.at), prefix || words, prefix || marker) AS content) AS r
        WHERE m.message_id = d.message_id AND d.agent_id = gone.agent_id AND d.session_id = gone.session_id
            AND d.native ? 'digest' AND NOT d.native ? 'quoted' AND h.at > 0 AND r.content <> d.content;
    END IF;

    -- An item of the request ledger is left alone while another live message has the same line there.
    IF gone.speaker = 'owner' AND item <> '' THEN
        anywhere := '%' || replace(replace(replace(item, '\', '\\'), '%', '\%'), '_', '\_') || '%';
        FOR quoting IN
            SELECT m.message_id, m.content, strpos(m.content, ledger) AS at FROM talk.messages AS m
            WHERE m.content LIKE anywhere AND m.agent_id = gone.agent_id AND m.native ? 'digest'
                AND NOT m.native ? 'quoted' AND strpos(m.content, ledger) > 0
                AND NOT EXISTS (
                    SELECT FROM talk.messages AS o
                    WHERE o.agent_id = gone.agent_id AND o.speaker = 'owner'
                        AND o.message_id <> gone.message_id AND o.forgotten_at IS NULL
                        AND talk.ledger_line(regexp_replace(o.content, '^.*?\n\n', '')) = item)
            ORDER BY m.message_id
            FOR NO KEY UPDATE OF m
        LOOP
            shown := substr(quoting.content, quoting.at);
            FOREACH part IN ARRAY ARRAY['open', 'waiting', 'blocked', 'done', 'withdrawn', 'access_lost', 'deleted', 'person_ended'] LOOP
                FOREACH line IN ARRAY ARRAY['; next: ', '; blocker: ', '; result: ', E'\n'] LOOP
                    shown := replace(shown, E'\n- [' || part || '] ' || item || line, E'\n- [' || part || '] ' || marker || line);
                END LOOP;
            END LOOP;
            shown := left(quoting.content, quoting.at - 1) || shown;
            CONTINUE WHEN shown = quoting.content;
            UPDATE talk.messages AS m
            SET content = shown, content_sha256 = encode(sha256(convert_to(shown, 'UTF8')), 'hex'),
                native = m.native || '{"quote_withdrawn": true}'
            WHERE m.message_id = quoting.message_id;
        END LOOP;
    END IF;

    -- What the person said elsewhere carries its id, and its forwarded or pasted text follows it.
    part := NULL;
    IF gone.speaker = 'owner' THEN
        owner := gone;
        SELECT coalesce(nullif(o.content, ''), marker) INTO part FROM talk.messages AS o
        WHERE o.turn_id = gone.turn_id AND o.message_id > gone.message_id ORDER BY o.message_id LIMIT 1;
    ELSIF gone.speaker = 'outside' THEN
        SELECT o.* INTO owner FROM talk.messages AS o
        WHERE o.turn_id = gone.turn_id AND o.message_id < gone.message_id ORDER BY o.message_id DESC LIMIT 1;
        words := regexp_replace(owner.content, '^.*?\n\n', '');
        part := gone.content;
    END IF;
    IF owner.native ? 'told' THEN
        told := ARRAY(SELECT jsonb_array_elements_text(coalesce(owner.native -> 'tried', '[]') || (owner.native -> 'told')));
        prefix := '- message ' || owner.message_id || ': ';
        whole := regexp_replace(prefix || words,
            '[\u0009-\u000d\u0020\u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+$', '') || E'\n';
        shown := CASE WHEN gone.speaker = 'outside' THEN whole ELSE prefix END || marker;
        FOREACH line IN ARRAY CASE WHEN gone.speaker = 'outside' THEN ARRAY[whole || part]
            ELSE ARRAY[whole || part, prefix || words, left(whole, -1)] END
        LOOP
            CONTINUE WHEN line IS NULL;
            UPDATE talk.messages AS m
            SET content = r.content, content_sha256 = encode(sha256(convert_to(r.content, 'UTF8')), 'hex'),
                native = m.native || '{"quote_withdrawn": true}'
            FROM talk.messages AS d, LATERAL (SELECT strpos(d.content, elsewhere) AS at) AS h,
                LATERAL (SELECT left(d.content, h.at - 1)
                    || talk.replace_line(substr(d.content, h.at), line, shown) AS content) AS r
            WHERE m.message_id = d.message_id AND d.turn_id = ANY(told::uuid[]) AND d.speaker = 'gateway'
                AND d.native ? 'note' AND NOT d.native ? 'quoted' AND h.at > 0 AND r.content <> d.content;
        END LOOP;
    END IF;
END $$;
REVOKE ALL ON FUNCTION talk.withdraw_unnamed_quotes(talk.messages) FROM PUBLIC;

CREATE FUNCTION talk.messages_leave_digests() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM talk.withdraw_quotes(OLD.message_id);
    PERFORM talk.withdraw_unnamed_quotes(OLD);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.messages_leave_digests() FROM PUBLIC;

CREATE TRIGGER messages_leave_digests AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL AND OLD.agent_id IS NOT NULL)
    EXECUTE FUNCTION talk.messages_leave_digests();

-- A digest that carries pictures keeps its text a second time in native.parts, without the line for each picture.
CREATE FUNCTION talk.messages_digest_parts() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    NEW.native := jsonb_set(NEW.native, '{parts,0,text}', to_jsonb(
        left(NEW.content, length(NEW.content) - (jsonb_array_length(NEW.native -> 'parts') - 1) * length(E'\n[image]'))));
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION talk.messages_digest_parts() FROM PUBLIC;

CREATE TRIGGER messages_digest_parts BEFORE UPDATE OF content ON talk.messages
    FOR EACH ROW WHEN (NEW.native ? 'digest' AND jsonb_typeof(NEW.native -> 'parts') = 'array'
        AND OLD.content IS DISTINCT FROM NEW.content)
    EXECUTE FUNCTION talk.messages_digest_parts();
