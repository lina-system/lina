-- A decision can rest on stored sources, and stops being a ground for later judgments once one of them is gone
-- (lina#765). A row cites its sources by id only, in `evidence.sources`: [{"kind", "id"}], where kind is `message`
-- (talk.messages), `source` (memory.sources), `span` (memory.spans), `line` (memory.lines) or `channel_message`
-- (memory.channel_messages). Deleting a cited row, by itself, through the rows it takes with it, or by leaving a
-- channel room out, appends a `withdrawn` row in the deleting transaction, one for each decision and source:
-- `evidence` names the decision and the source that went, and no text of it. The decision's own row stays as it was
-- written: a row is never deleted, and only its undo handle and `spent_by` change. permissions.standing_decisions is
-- what a later judgment reads: every row that is not withdrawn and is not a `withdrawn` row.
-- Rollback: DROP VIEW permissions.standing_decisions; DROP TRIGGER decisions_withdraw ON talk.messages,
--     memory.sources, memory.spans, memory.lines and memory.channel_messages; DROP TRIGGER decisions_cite,
--     decisions_stay and decisions_stay_all ON permissions.decisions; DROP FUNCTION permissions.withdraw_grounds(),
--     permissions.decisions_cite(), permissions.decisions_stay(); DROP INDEX permissions.decisions_sources,
--     permissions.decisions_withdrawn; ALTER TABLE permissions.decisions DROP CONSTRAINT decisions_kind_check,
--     ADD CONSTRAINT decisions_kind_check CHECK (kind IN ('kept', 'undone', 'removed', 'refused', 'act', 'routine'));
--     once no row is `withdrawn`.

ALTER TABLE permissions.decisions
    DROP CONSTRAINT decisions_kind_check,
    ADD CONSTRAINT decisions_kind_check CHECK (
        kind IN ('kept', 'undone', 'removed', 'refused', 'act', 'routine', 'withdrawn')
    );

CREATE INDEX decisions_sources ON permissions.decisions USING gin ((evidence -> 'sources') jsonb_path_ops)
    WHERE evidence ? 'sources';
CREATE INDEX decisions_withdrawn ON permissions.decisions ((evidence -> 'decision')) WHERE kind = 'withdrawn';

-- Every column but the two named is held, so a column a later migration adds is held too.
CREATE FUNCTION permissions.decisions_stay() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF TG_OP = 'UPDATE'
       AND to_jsonb(NEW) - ARRAY['undo', 'spent_by'] = to_jsonb(OLD) - ARRAY['undo', 'spent_by'] THEN
        RETURN NEW;
    END IF;
    RAISE EXCEPTION 'a decision row is never deleted, and only its undo handle and spent_by change'
        USING ERRCODE = 'check_violation';
END $$;
CREATE TRIGGER decisions_stay BEFORE UPDATE OR DELETE ON permissions.decisions
    FOR EACH ROW EXECUTE FUNCTION permissions.decisions_stay();
CREATE TRIGGER decisions_stay_all BEFORE TRUNCATE ON permissions.decisions
    FOR EACH STATEMENT EXECUTE FUNCTION permissions.decisions_stay();

-- jsonb ids take no foreign key, so the lock a foreign key takes is taken here: a delete of a cited row that came
-- first makes the insert fail, and one that comes after waits for the writer and then withdraws its decision.
CREATE FUNCTION permissions.decisions_cite() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    cited record;
BEGIN
    IF jsonb_typeof(NEW.evidence -> 'sources') <> 'array' OR EXISTS (
        SELECT FROM jsonb_array_elements(NEW.evidence -> 'sources') AS s(ref)
        WHERE jsonb_typeof(s.ref) <> 'object' OR s.ref - ARRAY['kind', 'id'] <> '{}'
            OR jsonb_typeof(s.ref -> 'kind') IS DISTINCT FROM 'string'
            OR jsonb_typeof(s.ref -> 'id') IS DISTINCT FROM 'number' OR s.ref ->> 'id' !~ '^[0-9]+$'
    ) THEN
        RAISE EXCEPTION 'evidence.sources is a list of {"kind", "id"}: the ids of stored sources, never their text'
            USING ERRCODE = 'check_violation';
    END IF;
    -- A row before the rows a delete of it takes along, the order such a delete locks them in: the other order
    -- can leave the writer and the delete each waiting for the other.
    FOR cited IN
        SELECT s.ref ->> 'kind' AS kind, (s.ref ->> 'id')::bigint AS id
        FROM jsonb_array_elements(NEW.evidence -> 'sources') AS s(ref)
        GROUP BY 1, 2
        ORDER BY array_position(ARRAY['message', 'channel_message', 'source', 'span', 'line'], s.ref ->> 'kind'), 2
    LOOP
        CASE cited.kind
            WHEN 'message' THEN
                PERFORM FROM talk.messages WHERE message_id = cited.id FOR KEY SHARE;
            WHEN 'source' THEN
                PERFORM FROM memory.sources WHERE source_id = cited.id FOR KEY SHARE;
            WHEN 'span' THEN
                PERFORM FROM memory.spans WHERE span_id = cited.id FOR KEY SHARE;
            WHEN 'line' THEN
                PERFORM FROM memory.lines WHERE line_id = cited.id FOR KEY SHARE;
            WHEN 'channel_message' THEN
                PERFORM FROM memory.channel_messages WHERE message_id = cited.id FOR KEY SHARE;
            ELSE
                RAISE EXCEPTION 'a decision cites no source of kind %', cited.kind USING ERRCODE = 'check_violation';
        END CASE;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'the decision cites % %, which is not stored', cited.kind, cited.id
                USING ERRCODE = 'foreign_key_violation';
        END IF;
    END LOOP;
    RETURN NEW;
END $$;
CREATE TRIGGER decisions_cite BEFORE INSERT ON permissions.decisions
    FOR EACH ROW WHEN (NEW.evidence ? 'sources') EXECUTE FUNCTION permissions.decisions_cite();

-- As the owner: the one who deletes a source may not read every agent's decisions.
CREATE FUNCTION permissions.withdraw_grounds() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    ids bigint[];
BEGIN
    CASE TG_ARGV[0]
        WHEN 'message', 'channel_message' THEN ids := ARRAY(SELECT message_id FROM gone);
        WHEN 'source' THEN ids := ARRAY(SELECT source_id FROM gone);
        WHEN 'span' THEN ids := ARRAY(SELECT span_id FROM gone);
        WHEN 'line' THEN ids := ARRAY(SELECT line_id FROM gone);
    END CASE;
    INSERT INTO permissions.decisions (agent_id, kind, what, choice, evidence)
    SELECT d.agent_id, 'withdrawn', 'the grounds of decision ' || d.decision_id,
        'left it out of later judgments: a source it rests on is gone',
        jsonb_build_object('decision', d.decision_id, 'gone', went.ref)
    FROM (SELECT jsonb_build_object('kind', TG_ARGV[0], 'id', id) AS ref FROM unnest(ids) AS id) AS went
    JOIN permissions.decisions AS d
        ON d.evidence ? 'sources' AND d.evidence -> 'sources' @> jsonb_build_array(went.ref)
    ORDER BY d.decision_id, went.ref -> 'id';
    RETURN NULL;
END $$;

CREATE TRIGGER decisions_withdraw AFTER DELETE ON talk.messages
    REFERENCING OLD TABLE AS gone FOR EACH STATEMENT EXECUTE FUNCTION permissions.withdraw_grounds('message');
CREATE TRIGGER decisions_withdraw AFTER DELETE ON memory.sources
    REFERENCING OLD TABLE AS gone FOR EACH STATEMENT EXECUTE FUNCTION permissions.withdraw_grounds('source');
CREATE TRIGGER decisions_withdraw AFTER DELETE ON memory.spans
    REFERENCING OLD TABLE AS gone FOR EACH STATEMENT EXECUTE FUNCTION permissions.withdraw_grounds('span');
CREATE TRIGGER decisions_withdraw AFTER DELETE ON memory.lines
    REFERENCING OLD TABLE AS gone FOR EACH STATEMENT EXECUTE FUNCTION permissions.withdraw_grounds('line');
CREATE TRIGGER decisions_withdraw AFTER DELETE ON memory.channel_messages
    REFERENCING OLD TABLE AS gone FOR EACH STATEMENT
    EXECUTE FUNCTION permissions.withdraw_grounds('channel_message');

-- A migration that adds a column to the table adds it here at the end, the one change CREATE OR REPLACE VIEW takes,
-- so the readers of these columns are not affected.
CREATE VIEW permissions.standing_decisions WITH (security_invoker = true) AS
SELECT d.decision_id, d.agent_id, d.conversation_id, d.kind, d.what, d.choice, d.evidence, d.undo, d.at, d.spent_by
FROM permissions.decisions AS d
WHERE d.kind <> 'withdrawn'
    AND NOT EXISTS (
        SELECT FROM permissions.decisions AS w
        WHERE w.kind = 'withdrawn' AND w.evidence -> 'decision' = to_jsonb(d.decision_id)
    );
REVOKE ALL ON permissions.standing_decisions FROM lina_app;
GRANT SELECT ON permissions.standing_decisions TO lina_app;
