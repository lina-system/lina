ALTER TABLE talk.conversations ADD COLUMN prompt_rules jsonb NOT NULL DEFAULT '[]'::jsonb;

-- A receipt belongs to a turn or to the brief of a run. A retry cannot replace the original receipt.
CREATE TABLE memory.reads (
    agent_id text NOT NULL DEFAULT public.lina_current_agent(),
    turn_id uuid,
    run_id uuid REFERENCES goals.runs (run_id) ON DELETE CASCADE,
    via text NOT NULL,
    received_at timestamptz NOT NULL DEFAULT statement_timestamp(),
    line_id bigint REFERENCES memory.lines (line_id) ON DELETE CASCADE,
    span_id bigint REFERENCES memory.spans (span_id) ON DELETE CASCADE,
    line_spans bigint[],
    skill text,
    skill_version text,
    rule_id uuid,
    rule_version integer,
    words text,
    inner_id text,
    source_message_id bigint REFERENCES talk.messages (message_id) ON DELETE CASCADE,
    FOREIGN KEY (turn_id, agent_id) REFERENCES talk.turns (turn_id, agent_id) ON DELETE CASCADE,
    FOREIGN KEY (rule_id, rule_version) REFERENCES memory.standing_rules (rule_id, version) ON DELETE CASCADE,
    CHECK (num_nonnulls(turn_id, run_id) = 1),
    CHECK ((line_id IS NULL) = (line_spans IS NULL)),
    CHECK (num_nonnulls(line_id, span_id, skill, rule_id, inner_id) = 1),
    CHECK (CASE via WHEN 'briefing' THEN line_id IS NOT NULL AND run_id IS NULL
                    WHEN 'search' THEN line_id IS NOT NULL OR span_id IS NOT NULL
                    WHEN 'open' THEN line_id IS NOT NULL OR span_id IS NOT NULL
                    WHEN 'skill' THEN skill IS NOT NULL
                    WHEN 'rule' THEN rule_id IS NOT NULL
                    WHEN 'inner' THEN inner_id IS NOT NULL AND run_id IS NULL
                    ELSE false END),
    CHECK ((skill IS NULL) = (skill_version IS NULL) AND btrim(skill) <> '' AND btrim(skill_version) <> ''),
    CHECK ((rule_id IS NULL) = (rule_version IS NULL)),
    CHECK ((rule_id IS NULL AND inner_id IS NULL) = (words IS NULL) AND btrim(words) <> ''),
    CHECK (inner_id IS NULL OR btrim(inner_id) <> ''),
    CHECK (source_message_id IS NULL OR via = 'inner'),
    UNIQUE NULLS NOT DISTINCT (turn_id, run_id, via, line_id, span_id, skill, skill_version, rule_id, rule_version, inner_id)
);
CREATE INDEX reads_run ON memory.reads (run_id) WHERE run_id IS NOT NULL;
CREATE INDEX reads_line ON memory.reads (line_id) WHERE line_id IS NOT NULL;
CREATE INDEX reads_span ON memory.reads (span_id) WHERE span_id IS NOT NULL;
CREATE INDEX reads_rule ON memory.reads (rule_id, rule_version) WHERE rule_id IS NOT NULL;
CREATE INDEX reads_source_message ON memory.reads (source_message_id) WHERE source_message_id IS NOT NULL;

REVOKE ALL ON memory.reads FROM lina_app;
GRANT SELECT, INSERT (turn_id, run_id, via, line_id, line_spans, span_id, skill, skill_version, rule_id, rule_version, words, inner_id, source_message_id)
    ON memory.reads TO lina_app;

-- Foreign keys alone would let a caller name a private span, a run belonging to another agent, or an inner note on a goal session.
CREATE POLICY visible_read_items ON memory.reads AS RESTRICTIVE FOR INSERT TO lina_app WITH CHECK (
    (run_id IS NULL OR EXISTS (
        SELECT FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
        WHERE r.run_id = reads.run_id AND g.agent = public.lina_current_agent()))
    AND (line_id IS NULL OR EXISTS (SELECT FROM memory.lines l WHERE l.line_id = reads.line_id))
    AND (span_id IS NULL OR EXISTS (SELECT FROM memory.spans s WHERE s.span_id = reads.span_id))
    AND (rule_id IS NULL OR EXISTS (
        SELECT FROM memory.standing_rules s WHERE s.rule_id = reads.rule_id AND s.version = reads.rule_version
            AND s.kind = 'conduct' AND s.scope IN ('all', 'agent')
            AND (s.status = 'active' OR (reads.turn_id IS NOT NULL AND s.status IN ('replaced', 'ended')))))
    AND (via <> 'inner' OR (run_id IS NULL AND EXISTS (
        SELECT FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
        WHERE t.turn_id = reads.turn_id AND c.kind = 'app')))
);

-- A repeated line may gain sources later. Freeze only the links visible with this line.
CREATE FUNCTION memory.capture_line_spans() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    -- A frozen briefing supplies its original subset. A fresh read captures the links now.
    NEW.line_spans := ARRAY(SELECT p.span_id FROM memory.line_sources s JOIN memory.spans p USING (span_id)
                            WHERE s.line_id = NEW.line_id AND (NEW.line_spans IS NULL OR p.span_id = ANY(NEW.line_spans))
                            ORDER BY p.span_id);
    RETURN NEW;
END $$;
CREATE TRIGGER capture_line_spans BEFORE INSERT ON memory.reads
    FOR EACH ROW WHEN (NEW.line_id IS NOT NULL) EXECUTE FUNCTION memory.capture_line_spans();

-- A shared line, rule, or inner note can rest on a private message. Lock its sources without exposing their contents.
CREATE FUNCTION memory.check_read_sources() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    source record;
    rule_source text;
BEGIN
    IF NEW.rule_id IS NOT NULL THEN
        SELECT source_uid INTO rule_source FROM memory.standing_rules
        WHERE rule_id = NEW.rule_id AND version = NEW.rule_version AND forgotten_at IS NULL FOR SHARE;
        IF rule_source IS NULL THEN
            RAISE EXCEPTION 'rule is unavailable' USING ERRCODE = 'insufficient_privilege';
        END IF;
    END IF;
    FOR source IN
        SELECT m.uid, m.forgotten_at FROM talk.messages m WHERE m.message_id IN (
            SELECT message_id FROM memory.line_sources WHERE line_id = NEW.line_id
            UNION ALL
            SELECT s.message_id FROM memory.spans p JOIN memory.sources s USING (source_id) WHERE p.span_id = NEW.span_id
            UNION ALL
            SELECT message_id FROM talk.messages WHERE uid = rule_source
            UNION ALL
            SELECT NEW.source_message_id WHERE NEW.source_message_id IS NOT NULL
        ) FOR SHARE
    LOOP
        IF source.forgotten_at IS NOT NULL THEN
            RAISE EXCEPTION 'source is unavailable' USING ERRCODE = 'insufficient_privilege';
        END IF;
    END LOOP;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.check_read_sources() FROM PUBLIC;
CREATE TRIGGER check_read_sources AFTER INSERT ON memory.reads
    FOR EACH ROW WHEN (NEW.skill IS NULL) EXECUTE FUNCTION memory.check_read_sources();

CREATE FUNCTION memory.forget_message_reads() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM memory.reads r USING memory.line_sources l
        WHERE l.message_id = OLD.message_id AND r.line_id = l.line_id;
    DELETE FROM memory.reads r USING memory.sources s JOIN memory.spans p USING (source_id)
        WHERE s.message_id = OLD.message_id AND r.span_id = p.span_id;
    DELETE FROM memory.reads r USING memory.standing_rules s
        WHERE s.source_uid = OLD.uid AND r.rule_id = s.rule_id AND r.rule_version = s.version;
    DELETE FROM memory.reads r
        WHERE r.source_message_id = OLD.message_id;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.forget_message_reads() FROM PUBLIC;
CREATE TRIGGER forget_message_reads AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION memory.forget_message_reads();
CREATE TRIGGER drop_message_reads AFTER DELETE ON talk.messages
    FOR EACH ROW EXECUTE FUNCTION memory.forget_message_reads();

-- Forgetting keeps the newest rule version as a tombstone. Its words must leave every agent's history too.
CREATE FUNCTION memory.forget_rule_reads() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM memory.reads WHERE rule_id = OLD.rule_id;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.forget_rule_reads() FROM PUBLIC;
CREATE TRIGGER forget_rule_reads AFTER UPDATE OF forgotten_at ON memory.standing_rules
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION memory.forget_rule_reads();

CREATE VIEW memory.goal_rule_reads WITH (security_invoker = true) AS
    SELECT g.goal_id, r.turn_id, r.run_id, r.rule_id, r.rule_version, r.words, r.received_at
    FROM memory.reads r JOIN talk.turns t USING (turn_id) JOIN goals.goals g USING (conversation_id)
    WHERE r.via = 'rule'
    UNION ALL
    SELECT t.goal_id, r.turn_id, r.run_id, r.rule_id, r.rule_version, r.words, r.received_at
    FROM memory.reads r JOIN goals.runs u USING (run_id) JOIN goals.tasks t USING (task_id)
    WHERE r.via = 'rule';
GRANT SELECT ON memory.goal_rule_reads TO lina_app;

-- A direct span has no line. Recheck access and both digests when reading either kind of passage.
CREATE FUNCTION memory.received_spans(turn uuid)
    RETURNS TABLE (via text, line_id bigint, span_id bigint, source_id bigint, passage text)
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT r.via, r.line_id, s.span_id, s.source_id, checked.text
    FROM memory.reads r
    CROSS JOIN LATERAL unnest(CASE WHEN r.line_id IS NULL THEN ARRAY[r.span_id] ELSE r.line_spans END) p(id)
    JOIN memory.spans s ON s.span_id = p.id
    CROSS JOIN LATERAL memory.read_span(s.span_id) checked
    WHERE r.turn_id = received_spans.turn AND checked.state = 'ok'
        AND (r.line_id IS NULL OR EXISTS (SELECT FROM memory.lines l WHERE l.line_id = r.line_id));
END;
REVOKE ALL ON FUNCTION memory.received_spans(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.received_spans(uuid) TO lina_app;

-- Checks whether a line or span is visible to the current agent and has no forgotten source message.
CREATE FUNCTION memory.line_readable(line bigint) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (
        SELECT FROM memory.lines l
        WHERE l.line_id = line_readable.line
          AND l.agent_id IN ('*', public.lina_current_agent())
    ) AND NOT EXISTS (
        SELECT FROM memory.line_sources s
        JOIN talk.messages m USING (message_id)
        WHERE s.line_id = line_readable.line AND m.forgotten_at IS NOT NULL
    );
END;
REVOKE ALL ON FUNCTION memory.line_readable(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.line_readable(bigint) TO lina_app;

CREATE FUNCTION memory.span_readable(span bigint) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (
        SELECT FROM memory.spans p
        WHERE p.span_id = span_readable.span
          AND p.agent_id = public.lina_current_agent()
    ) AND NOT EXISTS (
        SELECT FROM memory.spans p
        JOIN memory.sources s USING (source_id)
        JOIN talk.messages m USING (message_id)
        WHERE p.span_id = span_readable.span AND m.forgotten_at IS NOT NULL
    );
END;
REVOKE ALL ON FUNCTION memory.span_readable(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.span_readable(bigint) TO lina_app;

CREATE FUNCTION memory.rule_readable(rule uuid, ver integer) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (
        SELECT FROM memory.standing_rules s
        WHERE s.rule_id = rule_readable.rule
          AND s.version = rule_readable.ver
          AND s.kind = 'conduct'
          AND s.scope IN ('all', 'agent')
          AND s.status IN ('active', 'replaced', 'ended')
          AND s.forgotten_at IS NULL
          AND (s.agent_id = '*' OR s.agent_id = 'agent:' || public.lina_current_agent())
          AND NOT EXISTS (
              SELECT FROM talk.messages m
              WHERE m.uid = s.source_uid AND m.forgotten_at IS NOT NULL
          )
    );
END;
REVOKE ALL ON FUNCTION memory.rule_readable(uuid, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.rule_readable(uuid, integer) TO lina_app;
