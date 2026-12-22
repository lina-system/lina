-- Cached answers for `ask` (lina#1944) and invalidation triggers matching the forget/correction cascade (lina#1933).
-- Rollback: DROP TRIGGER ask_cache_drop_span ON memory.spans;
--     DROP TRIGGER ask_cache_drop_source ON memory.sources;
--     DROP TRIGGER ask_cache_drop_message ON talk.messages;
--     DROP TRIGGER ask_cache_drop_summary ON memory.summaries;
--     DROP TRIGGER ask_cache_drop_page ON memory.pages;
--     DROP TRIGGER ask_cache_drop_line_channel_source ON memory.line_channel_sources;
--     DROP TRIGGER ask_cache_drop_line_source ON memory.line_sources;
--     DROP TRIGGER ask_cache_drop_line_insert ON memory.lines;
--     DROP TRIGGER ask_cache_drop_line_change ON memory.lines;
--     DROP FUNCTION memory.ask_cache_drop_span(), memory.ask_cache_drop_source(),
--         memory.ask_cache_drop_message(), memory.ask_cache_drop_summary(),
--         memory.ask_cache_drop_page(), memory.ask_cache_drop_line_channel_source(),
--         memory.ask_cache_drop_line_source(), memory.ask_cache_drop_line_insert(),
--         memory.ask_cache_drop_line_change();
--     DROP TABLE memory.ask_cache_deps, memory.ask_cache;
--     ALTER TABLE public.model_calls DROP CONSTRAINT model_calls_purpose_check,
--         ADD CONSTRAINT model_calls_purpose_check CHECK (purpose IN (
--             'turn', 'goal_turn', 'summary', 'extraction', 'promotion', 'consolidation', 'person', 'sentence',
--             'subagent', 'comparison', 'index', 'search', 'probe', 'worker', 'judge', 'learning_review', 'intake'
--         ));

CREATE TABLE memory.ask_cache (
    cache_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    agent_id text NOT NULL DEFAULT public.lina_current_agent(),
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (public.lina_valid_holder(holder)),
    question_key text NOT NULL CHECK (question_key <> ''),
    about_key text NOT NULL,
    holders_key text NOT NULL,
    versions_hash text NOT NULL CHECK (versions_hash <> ''),
    answer text NOT NULL,
    citations jsonb NOT NULL CHECK (jsonb_typeof(citations) = 'array'),
    unknown text,
    external_block text,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (cache_id, agent_id, holder),
    UNIQUE (agent_id, holder, question_key, about_key, holders_key, versions_hash)
);

CREATE TABLE memory.ask_cache_deps (
    cache_id bigint NOT NULL,
    agent_id text NOT NULL DEFAULT public.lina_current_agent(),
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (public.lina_valid_holder(holder)),
    kind text NOT NULL CHECK (kind IN ('line', 'page', 'sum', 'msg', 'source', 'span')),
    item_id bigint NOT NULL,
    PRIMARY KEY (cache_id, kind, item_id),
    FOREIGN KEY (cache_id, agent_id, holder) REFERENCES memory.ask_cache (cache_id, agent_id, holder) ON DELETE CASCADE
);

CREATE INDEX ask_cache_deps_item ON memory.ask_cache_deps (kind, item_id, cache_id);

-- Cached answers may synthesize an agent's private rows: the event trigger attaches `lina_agent_rows`
-- (agent_id = public.lina_current_agent()) and we layer restrictive holder RLS on top.
SELECT public.lina_apply_holder_rls('memory.ask_cache'::regclass);
SELECT public.lina_apply_holder_rls('memory.ask_cache_deps'::regclass);

REVOKE ALL ON memory.ask_cache, memory.ask_cache_deps FROM PUBLIC, lina_app;
GRANT SELECT, INSERT ON memory.ask_cache, memory.ask_cache_deps TO lina_app;

-- Invalidation triggers run SECURITY DEFINER so a change or forget on a shared row drops every agent's
-- dependent cache entry without exposing another agent's cached rows.
CREATE FUNCTION memory.ask_cache_drop_line_insert() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NEW.page_slug IS NOT NULL THEN
        DELETE FROM memory.ask_cache AS c
        USING memory.ask_cache_deps AS d
        JOIN memory.pages AS p ON d.kind = 'page' AND p.page_id = d.item_id
        WHERE c.cache_id = d.cache_id AND p.slug = NEW.page_slug;
    END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.ask_cache_drop_line_insert() FROM PUBLIC;
CREATE TRIGGER ask_cache_drop_line_insert AFTER INSERT ON memory.lines
    FOR EACH ROW EXECUTE FUNCTION memory.ask_cache_drop_line_insert();

CREATE FUNCTION memory.ask_cache_drop_line_change() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    line_ids bigint[];
    slugs text[];
BEGIN
    line_ids := ARRAY[OLD.line_id];
    IF OLD.contested_with IS NOT NULL THEN
        line_ids := array_append(line_ids, OLD.contested_with);
    END IF;
    slugs := '{}'::text[];
    IF OLD.page_slug IS NOT NULL THEN
        slugs := array_append(slugs, OLD.page_slug);
    END IF;
    IF TG_OP = 'UPDATE' THEN
        IF NEW.contested_with IS NOT NULL THEN
            line_ids := array_append(line_ids, NEW.contested_with);
        END IF;
        IF NEW.page_slug IS NOT NULL THEN
            slugs := array_append(slugs, NEW.page_slug);
        END IF;
    END IF;

    DELETE FROM memory.ask_cache AS c
    WHERE EXISTS (
        SELECT 1 FROM memory.ask_cache_deps AS d
        WHERE d.cache_id = c.cache_id
            AND (
                (d.kind = 'line' AND d.item_id = ANY (line_ids))
                OR (cardinality(slugs) > 0 AND d.kind = 'page' AND EXISTS (
                    SELECT 1 FROM memory.pages AS p
                    WHERE p.page_id = d.item_id AND p.slug = ANY (slugs)
                ))
            )
    );
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.ask_cache_drop_line_change() FROM PUBLIC;
CREATE TRIGGER ask_cache_drop_line_change AFTER UPDATE OR DELETE ON memory.lines
    FOR EACH ROW EXECUTE FUNCTION memory.ask_cache_drop_line_change();

CREATE FUNCTION memory.ask_cache_drop_line_source() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    line_ids bigint[] := '{}'::bigint[];
    msg_ids bigint[] := '{}'::bigint[];
    span_ids bigint[] := '{}'::bigint[];
BEGIN
    IF TG_OP IN ('UPDATE', 'DELETE') THEN
        line_ids := array_append(line_ids, OLD.line_id);
        IF OLD.message_id IS NOT NULL THEN
            msg_ids := array_append(msg_ids, OLD.message_id);
        END IF;
        IF OLD.span_id IS NOT NULL THEN
            span_ids := array_append(span_ids, OLD.span_id);
        END IF;
    END IF;
    IF TG_OP IN ('INSERT', 'UPDATE') THEN
        line_ids := array_append(line_ids, NEW.line_id);
        IF NEW.message_id IS NOT NULL THEN
            msg_ids := array_append(msg_ids, NEW.message_id);
        END IF;
        IF NEW.span_id IS NOT NULL THEN
            span_ids := array_append(span_ids, NEW.span_id);
        END IF;
    END IF;

    DELETE FROM memory.ask_cache AS c
    WHERE EXISTS (
        SELECT 1 FROM memory.ask_cache_deps AS d
        WHERE d.cache_id = c.cache_id
            AND (
                (d.kind = 'line' AND d.item_id = ANY (line_ids))
                OR (cardinality(msg_ids) > 0 AND d.kind = 'msg' AND d.item_id = ANY (msg_ids))
                OR (cardinality(span_ids) > 0 AND d.kind = 'span' AND d.item_id = ANY (span_ids))
            )
    );
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.ask_cache_drop_line_source() FROM PUBLIC;
CREATE TRIGGER ask_cache_drop_line_source AFTER INSERT OR UPDATE OR DELETE ON memory.line_sources
    FOR EACH ROW EXECUTE FUNCTION memory.ask_cache_drop_line_source();

CREATE FUNCTION memory.ask_cache_drop_line_channel_source() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    line_ids bigint[] := '{}'::bigint[];
BEGIN
    IF TG_OP IN ('UPDATE', 'DELETE') THEN
        line_ids := array_append(line_ids, OLD.line_id);
    END IF;
    IF TG_OP IN ('INSERT', 'UPDATE') THEN
        line_ids := array_append(line_ids, NEW.line_id);
    END IF;
    DELETE FROM memory.ask_cache AS c
    USING memory.ask_cache_deps AS d
    WHERE c.cache_id = d.cache_id AND d.kind = 'line' AND d.item_id = ANY (line_ids);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.ask_cache_drop_line_channel_source() FROM PUBLIC;
CREATE TRIGGER ask_cache_drop_line_channel_source AFTER INSERT OR UPDATE OR DELETE ON memory.line_channel_sources
    FOR EACH ROW EXECUTE FUNCTION memory.ask_cache_drop_line_channel_source();

CREATE FUNCTION memory.ask_cache_drop_page() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM memory.ask_cache AS c
    USING memory.ask_cache_deps AS d
    WHERE c.cache_id = d.cache_id AND d.kind = 'page' AND d.item_id = OLD.page_id;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.ask_cache_drop_page() FROM PUBLIC;
CREATE TRIGGER ask_cache_drop_page AFTER UPDATE OR DELETE ON memory.pages
    FOR EACH ROW EXECUTE FUNCTION memory.ask_cache_drop_page();

CREATE FUNCTION memory.ask_cache_drop_summary() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM memory.ask_cache AS c
    USING memory.ask_cache_deps AS d
    WHERE c.cache_id = d.cache_id AND d.kind = 'sum' AND d.item_id = OLD.summary_id;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.ask_cache_drop_summary() FROM PUBLIC;
CREATE TRIGGER ask_cache_drop_summary AFTER UPDATE OR DELETE ON memory.summaries
    FOR EACH ROW EXECUTE FUNCTION memory.ask_cache_drop_summary();

CREATE FUNCTION memory.ask_cache_drop_message() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM memory.ask_cache AS c
    WHERE EXISTS (
        SELECT 1 FROM memory.ask_cache_deps AS d
        WHERE d.cache_id = c.cache_id
            AND (
                (d.kind = 'msg' AND d.item_id = OLD.message_id)
                OR (d.kind = 'line' AND EXISTS (
                    SELECT 1 FROM memory.line_sources AS ls
                    WHERE ls.line_id = d.item_id AND ls.message_id = OLD.message_id
                ))
                OR (d.kind = 'source' AND EXISTS (
                    SELECT 1 FROM memory.sources AS src
                    WHERE src.source_id = d.item_id AND src.message_id = OLD.message_id
                ))
                OR (d.kind = 'span' AND EXISTS (
                    SELECT 1 FROM memory.spans AS sp
                    JOIN memory.sources AS src ON src.source_id = sp.source_id
                    WHERE sp.span_id = d.item_id AND src.message_id = OLD.message_id
                ))
            )
    );
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.ask_cache_drop_message() FROM PUBLIC;
CREATE TRIGGER ask_cache_drop_message
    AFTER UPDATE OF content, forgotten_at, grade, scope, role OR DELETE ON talk.messages
    FOR EACH ROW EXECUTE FUNCTION memory.ask_cache_drop_message();

CREATE FUNCTION memory.ask_cache_drop_source() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM memory.ask_cache AS c
    WHERE EXISTS (
        SELECT 1 FROM memory.ask_cache_deps AS d
        WHERE d.cache_id = c.cache_id
            AND (
                (d.kind = 'source' AND d.item_id = OLD.source_id)
                OR (d.kind = 'span' AND EXISTS (
                    SELECT 1 FROM memory.spans AS sp
                    WHERE sp.span_id = d.item_id AND sp.source_id = OLD.source_id
                ))
                OR (d.kind = 'line' AND EXISTS (
                    SELECT 1 FROM memory.line_sources AS ls
                    JOIN memory.spans AS sp ON sp.span_id = ls.span_id
                    WHERE ls.line_id = d.item_id AND sp.source_id = OLD.source_id
                ))
            )
    );
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.ask_cache_drop_source() FROM PUBLIC;
CREATE TRIGGER ask_cache_drop_source AFTER UPDATE OR DELETE ON memory.sources
    FOR EACH ROW EXECUTE FUNCTION memory.ask_cache_drop_source();

CREATE FUNCTION memory.ask_cache_drop_span() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM memory.ask_cache AS c
    WHERE EXISTS (
        SELECT 1 FROM memory.ask_cache_deps AS d
        WHERE d.cache_id = c.cache_id
            AND (
                (d.kind = 'span' AND d.item_id = OLD.span_id)
                OR (d.kind = 'line' AND EXISTS (
                    SELECT 1 FROM memory.line_sources AS ls
                    WHERE ls.line_id = d.item_id AND ls.span_id = OLD.span_id
                ))
            )
    );
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.ask_cache_drop_span() FROM PUBLIC;
CREATE TRIGGER ask_cache_drop_span AFTER UPDATE OR DELETE ON memory.spans
    FOR EACH ROW EXECUTE FUNCTION memory.ask_cache_drop_span();

-- Allow memory `ask` synthesis calls in public.model_calls (lina#1944).
ALTER TABLE public.model_calls
    DROP CONSTRAINT model_calls_purpose_check,
    ADD CONSTRAINT model_calls_purpose_check CHECK (purpose IN (
        'turn', 'goal_turn', 'summary', 'extraction', 'promotion', 'consolidation', 'person', 'sentence',
        'subagent', 'comparison', 'index', 'search', 'probe', 'worker', 'judge', 'learning_review', 'intake',
        'ask'
    ));
