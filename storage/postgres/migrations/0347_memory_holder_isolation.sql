-- Give every memory row a person or group holder and isolate reads and writes via restrictive RLS (lina#144).
-- Rollback: remove restrictive lina_holder_* / lina_owner_holder_* policies; restore functions replaced below from
-- 0197, 0206, 0254, 0269, 0274, 0276, 0285, 0292, 0312, 0317, 0321, 0325, 0336, and 0339; restore
-- CHECK (holder = 'owner') and DEFAULT 'owner' on memory.summaries and memory.summary_inputs; drop the added holder
-- columns on tables that gained them; drop public.lina_apply_holder_rls, public.lina_current_person,
-- public.lina_current_holders, public.lina_valid_holder, memory.group_members, and memory.groups.

CREATE TABLE memory.groups (
    group_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name text NOT NULL CHECK (btrim(name) <> ''),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE memory.group_members (
    group_id bigint NOT NULL REFERENCES memory.groups (group_id) ON DELETE CASCADE,
    person_id bigint NOT NULL REFERENCES memory.people (person_id) ON DELETE CASCADE,
    added_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (group_id, person_id)
);
CREATE INDEX group_members_person ON memory.group_members (person_id);

REVOKE ALL ON memory.groups, memory.group_members FROM PUBLIC, lina_app;

CREATE FUNCTION public.lina_valid_holder(h text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT h = 'owner'
        OR h ~ '^roster:[1-9][0-9]{0,17}$'
        OR h ~ '^group:[1-9][0-9]{0,17}$';
$$;

-- Returns the active person holder followed by any group:<id> holders that person belongs to.
-- When lina.holder is unset, lina.holder_default_owner ('on' by default) falls back to 'owner'.
-- Flipping the default literal below from 'on' to 'off' closes the unnamed-person fallback.
CREATE FUNCTION public.lina_current_holders() RETURNS text[]
    LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    named text := nullif(current_setting('lina.holder', true), '');
    default_owner boolean := coalesce(nullif(current_setting('lina.holder_default_owner', true), ''), 'on') = 'on';
    person_mark text;
    pid bigint;
BEGIN
    IF named IS NULL THEN
        IF NOT default_owner THEN
            RETURN '{}'::text[];
        END IF;
        person_mark := 'owner';
    ELSE
        person_mark := named;
    END IF;

    IF person_mark = 'owner' THEN
        SELECT p.person_id INTO pid FROM memory.people AS p WHERE p.owner;
    ELSIF person_mark ~ '^roster:[1-9][0-9]{0,17}$' THEN
        SELECT p.person_id INTO pid
        FROM memory.people AS p
        WHERE p.person_id = substr(person_mark, 8)::bigint AND NOT p.owner;
    ELSE
        RETURN '{}'::text[];
    END IF;

    IF pid IS NULL THEN
        RETURN '{}'::text[];
    END IF;

    RETURN ARRAY[person_mark] || coalesce(
        (SELECT array_agg('group:' || gm.group_id::text ORDER BY gm.group_id)
         FROM memory.group_members AS gm
         WHERE gm.person_id = pid),
        '{}'::text[]
    );
END $$;

-- Returns only the active person holder (never a group) or NULL when none is active.
CREATE FUNCTION public.lina_current_person() RETURNS text
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT h[1] FROM (SELECT public.lina_current_holders() AS h) AS s WHERE cardinality(h) > 0;
$$;

REVOKE ALL ON FUNCTION public.lina_valid_holder(text), public.lina_current_holders(), public.lina_current_person() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.lina_valid_holder(text), public.lina_current_holders(), public.lina_current_person() TO lina_app;

-- Restrictive holder policies combine with permissive agent policies via AND: callers read their person holder
-- plus groups they belong to, and may write/update/delete only their own person holder.
CREATE FUNCTION public.lina_apply_holder_rls(rel regclass) RETURNS void
    LANGUAGE plpgsql AS $$
BEGIN
    IF NOT (SELECT relrowsecurity FROM pg_class WHERE oid = rel) THEN
        EXECUTE format('ALTER TABLE %s ENABLE ROW LEVEL SECURITY', rel);
    END IF;
    IF NOT (SELECT relforcerowsecurity FROM pg_class WHERE oid = rel) THEN
        EXECUTE format('ALTER TABLE %s FORCE ROW LEVEL SECURITY', rel);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_policy WHERE polrelid = rel AND polname = 'lina_holder_select') THEN
        EXECUTE format(
            'CREATE POLICY lina_holder_select ON %s AS RESTRICTIVE FOR SELECT '
            'USING (holder = ANY (public.lina_current_holders()))',
            rel
        );
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_policy WHERE polrelid = rel AND polname = 'lina_holder_insert') THEN
        EXECUTE format(
            'CREATE POLICY lina_holder_insert ON %s AS RESTRICTIVE FOR INSERT '
            'WITH CHECK (holder = public.lina_current_person())',
            rel
        );
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_policy WHERE polrelid = rel AND polname = 'lina_holder_update') THEN
        EXECUTE format(
            'CREATE POLICY lina_holder_update ON %s AS RESTRICTIVE FOR UPDATE '
            'USING (holder = public.lina_current_person()) '
            'WITH CHECK (holder = public.lina_current_person())',
            rel
        );
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_policy WHERE polrelid = rel AND polname = 'lina_holder_delete') THEN
        EXECUTE format(
            'CREATE POLICY lina_holder_delete ON %s AS RESTRICTIVE FOR DELETE '
            'USING (holder = public.lina_current_person())',
            rel
        );
    END IF;
END $$;
REVOKE ALL ON FUNCTION public.lina_apply_holder_rls(regclass) FROM PUBLIC;

-- Tables that already carry holder = 'owner' for summaries: widen to owner, roster:<n>, group:<n>.
ALTER TABLE memory.summaries
    DROP CONSTRAINT summaries_holder_check,
    ADD CONSTRAINT summaries_holder_check CHECK (public.lina_valid_holder(holder)),
    ALTER COLUMN holder SET DEFAULT public.lina_current_person();
ALTER TABLE memory.summary_inputs
    DROP CONSTRAINT summary_inputs_holder_check,
    ADD CONSTRAINT summary_inputs_holder_check CHECK (public.lina_valid_holder(holder)),
    ALTER COLUMN holder SET DEFAULT public.lina_current_person();
SELECT public.lina_apply_holder_rls('memory.summaries'::regclass);
SELECT public.lina_apply_holder_rls('memory.summary_inputs'::regclass);

-- Keep reverse summary-input lookup index-only under restrictive holder RLS.
DROP INDEX memory.summary_inputs_source;
CREATE INDEX summary_inputs_source
    ON memory.summary_inputs (source_kind, source_id, summary_id, agent_id, holder);

-- Owner-only memory tables keep CHECK (holder = 'owner') and enforce restrictive holder RLS.
ALTER TABLE memory.routine_bindings ALTER COLUMN holder SET DEFAULT public.lina_current_person();
ALTER TABLE memory.routine_evidence ALTER COLUMN holder SET DEFAULT public.lina_current_person();
SELECT public.lina_apply_holder_rls('memory.routine_bindings'::regclass);
SELECT public.lina_apply_holder_rls('memory.routine_evidence'::regclass);

ALTER TABLE memory.standing_rules ADD COLUMN holder text NOT NULL DEFAULT 'owner' CHECK (holder = 'owner');
ALTER TABLE memory.standing_rules ALTER COLUMN holder SET DEFAULT public.lina_current_person();
SELECT public.lina_apply_holder_rls('memory.standing_rules'::regclass);

ALTER TABLE memory.routine_periods ADD COLUMN holder text NOT NULL DEFAULT 'owner' CHECK (holder = 'owner');
ALTER TABLE memory.routine_periods ALTER COLUMN holder SET DEFAULT public.lina_current_person();
SELECT public.lina_apply_holder_rls('memory.routine_periods'::regclass);

ALTER TABLE memory.routine_records ADD COLUMN holder text NOT NULL DEFAULT 'owner' CHECK (holder = 'owner');
ALTER TABLE memory.routine_records ALTER COLUMN holder SET DEFAULT public.lina_current_person();
SELECT public.lina_apply_holder_rls('memory.routine_records'::regclass);

ALTER TABLE memory.pending_repo_purges ADD COLUMN holder text NOT NULL DEFAULT 'owner' CHECK (holder = 'owner');
ALTER TABLE memory.pending_repo_purges ALTER COLUMN holder SET DEFAULT public.lina_current_person();
SELECT public.lina_apply_holder_rls('memory.pending_repo_purges'::regclass);

-- All remaining memory tables with agent_id and the talk source tables backing lines/summaries.
DO $$
DECLARE
    rel text;
BEGIN
    FOREACH rel IN ARRAY ARRAY[
        'memory.chunks',
        'memory.claim_evidence',
        'memory.claims',
        'memory.corrections',
        'memory.embeddings',
        'memory.embeddings_2048',
        'memory.extraction_jobs',
        'memory.forgotten',
        'memory.line_sources',
        'memory.lines',
        'memory.milestones',
        'memory.notebook',
        'memory.notebook_tries',
        'memory.pages',
        'memory.reads',
        'memory.sources',
        'memory.spans',
        'memory.turn_outbox',
        'memory.world_interpretations',
        'talk.conversations',
        'talk.messages'
    ] LOOP
        EXECUTE format(
            'ALTER TABLE %s ADD COLUMN holder text NOT NULL DEFAULT ''owner'' CHECK (public.lina_valid_holder(holder))',
            rel
        );
        EXECUTE format(
            'ALTER TABLE %s ALTER COLUMN holder SET DEFAULT public.lina_current_person()',
            rel
        );
        PERFORM public.lina_apply_holder_rls(rel::regclass);
    END LOOP;
END $$;

-- Allow one app conversation per (agent_id, holder) so adding another person needs no second migration.
DROP INDEX talk.conversations_one_app;
CREATE UNIQUE INDEX conversations_one_app ON talk.conversations (agent_id, holder) WHERE kind = 'app';

-- Allow different holders to keep independent person pages about the same subject.
ALTER TABLE memory.pages
    DROP CONSTRAINT pages_agent_id_person_key,
    ADD CONSTRAINT pages_agent_id_person_holder_key UNIQUE (agent_id, person, holder);

-- Allow different holders to open notebook entries about the same idea independently.
DROP INDEX memory.notebook_idea;
CREATE UNIQUE INDEX notebook_idea ON memory.notebook (agent_id, holder, memory.fold(idea));

-- Goals, to-dos, and decisions are visible only in owner conversations (lina#144).
DO $$
DECLARE
    rel text;
BEGIN
    FOREACH rel IN ARRAY ARRAY[
        'goals.goals',
        'goals.todos',
        'goals.decisions'
    ] LOOP
        EXECUTE format('ALTER TABLE %s ENABLE ROW LEVEL SECURITY', rel);
        EXECUTE format('ALTER TABLE %s FORCE ROW LEVEL SECURITY', rel);
        EXECUTE format(
            'CREATE POLICY lina_work_all ON %s USING (true) WITH CHECK (true)',
            rel
        );
        EXECUTE format(
            'CREATE POLICY lina_owner_holder_select ON %s AS RESTRICTIVE FOR SELECT '
            'USING (''owner'' = ANY (public.lina_current_holders()))',
            rel
        );
        EXECUTE format(
            'CREATE POLICY lina_owner_holder_insert ON %s AS RESTRICTIVE FOR INSERT '
            'WITH CHECK (public.lina_current_person() = ''owner'')',
            rel
        );
        EXECUTE format(
            'CREATE POLICY lina_owner_holder_update ON %s AS RESTRICTIVE FOR UPDATE '
            'USING (public.lina_current_person() = ''owner'') '
            'WITH CHECK (public.lina_current_person() = ''owner'')',
            rel
        );
        EXECUTE format(
            'CREATE POLICY lina_owner_holder_delete ON %s AS RESTRICTIVE FOR DELETE '
            'USING (public.lina_current_person() = ''owner'')',
            rel
        );
    END LOOP;
END $$;

-- Internal holder-aware page matcher used by page_for and pages_one_page without changing matching_pages's signature.
CREATE FUNCTION memory.matching_pages_for_holder(
    kind text,
    name text,
    codes text[],
    owner text,
    holder text
) RETURNS SETOF text
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    WITH given AS (
        SELECT coalesce(array_agg(DISTINCT memory.name_key(c)), '{}') AS codes
        FROM unnest(matching_pages_for_holder.codes) AS c
    ), wanted AS (
        SELECT memory.name_key(matching_pages_for_holder.name) AS key
    ), open AS (
        SELECT p.slug, p.title, memory.all_codes(p.codes, p.person) AS codes
        FROM memory.pages AS p, given
        WHERE p.type = matching_pages_for_holder.kind
            AND p.agent_id = matching_pages_for_holder.owner
            AND p.holder = matching_pages_for_holder.holder
            AND (p.type <> 'agent' OR p.title COLLATE "C" = matching_pages_for_holder.name)
            AND NOT EXISTS (
                SELECT 1 FROM unnest(memory.all_codes(p.codes, p.person)) AS held(code)
                WHERE EXISTS (SELECT 1 FROM unnest(given.codes) AS g(code)
                              WHERE split_part(g.code, ':', 1) = split_part(held.code, ':', 1))
                    AND NOT EXISTS (SELECT 1 FROM unnest(given.codes) AS g(code)
                                    WHERE g.code = ANY (memory.all_codes(p.codes, p.person))
                                        AND split_part(g.code, ':', 1) = split_part(held.code, ':', 1)))
    ), by_code AS (
        SELECT open.slug FROM open, given WHERE open.codes && given.codes
    ), wanted_name AS (
        SELECT wanted.key FROM wanted, given
        WHERE wanted.key <> ''
            AND NOT EXISTS (SELECT 1 FROM unnest(given.codes) AS g(code) WHERE g.code LIKE 'person:%')
    ), by_title AS (
        SELECT open.slug FROM open, wanted_name AS wanted
        WHERE memory.name_key(open.title) = wanted.key
    ), by_alias AS (
        SELECT open.slug FROM open, wanted_name AS wanted
        WHERE EXISTS (SELECT 1 FROM memory.aliases AS a
                      WHERE a.slug = open.slug AND memory.name_key(a.alias) = wanted.key)
    )
    SELECT slug FROM by_code
    UNION ALL
    SELECT slug FROM by_title WHERE NOT EXISTS (SELECT 1 FROM by_code)
    UNION ALL
    SELECT slug FROM by_alias WHERE NOT EXISTS (SELECT 1 FROM by_code) AND NOT EXISTS (SELECT 1 FROM by_title);
END;
REVOKE ALL ON FUNCTION memory.matching_pages_for_holder(text, text, text[], text, text) FROM PUBLIC, lina_app;

CREATE OR REPLACE FUNCTION memory.matching_pages(kind text, name text, codes text[], owner text) RETURNS SETOF text
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT m FROM memory.matching_pages_for_holder(
        matching_pages.kind,
        matching_pages.name,
        matching_pages.codes,
        matching_pages.owner,
        public.lina_current_person()
    ) AS m;
END;

CREATE OR REPLACE FUNCTION memory.page_for(kind text, name text, codes text[], private boolean, make boolean)
 RETURNS text
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    owner text := CASE WHEN page_for.private THEN public.lina_current_agent() ELSE '*' END;
    caller_holder text := public.lina_current_person();
    given text[];
    persons text[];
    found text[];
    page text;
    made text;
BEGIN
    IF caller_holder IS NULL THEN
        RAISE EXCEPTION 'no active person holder' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF page_for.name IS NULL OR btrim(page_for.name) = '' THEN
        RAISE EXCEPTION 'a page needs a name' USING ERRCODE = 'invalid_parameter_value';
    END IF;
    IF EXISTS (SELECT 1 FROM unnest(coalesce(page_for.codes, '{}')) AS c
               WHERE c IS NULL OR strpos(c, ':') = 0
                   OR btrim(split_part(c, ':', 1)) = '' OR btrim(substr(c, strpos(c, ':') + 1)) = '') THEN
        RAISE EXCEPTION 'a code is scheme:value, with both parts' USING ERRCODE = 'invalid_parameter_value';
    END IF;
    SELECT coalesce(array_agg(memory.name_key(c) ORDER BY n), '{}') INTO given
    FROM (SELECT DISTINCT ON (memory.name_key(c)) c, n
          FROM unnest(coalesce(page_for.codes, '{}')) WITH ORDINALITY AS u(c, n)
          ORDER BY memory.name_key(c), n) AS first;
    SELECT coalesce(array_agg(DISTINCT substr(c, strpos(c, ':') + 1)), '{}') INTO persons
    FROM unnest(coalesce(page_for.codes, '{}')) AS c WHERE memory.name_key(split_part(c, ':', 1)) = 'person';
    IF cardinality(persons) > 1 THEN
        RAISE EXCEPTION 'a page has one person' USING ERRCODE = 'invalid_parameter_value';
    END IF;

    -- Keep the lock key aligned with memory.forget_page and memory.extraction_page.
    IF page_for.make OR cardinality(given) > 0 THEN
        PERFORM pg_advisory_xact_lock(hashtextextended('memory.page_for:' || page_for.kind || ':' || owner, 0));
    END IF;
    SELECT coalesce(array_agg(m), '{}') INTO found
    FROM memory.matching_pages_for_holder(page_for.kind, page_for.name, given, owner, caller_holder) AS m;

    IF cardinality(found) > 1 THEN
        RETURN NULL;
    ELSIF cardinality(found) = 1 THEN
        page := found[1];
        UPDATE memory.pages AS p
        SET codes = p.codes || (SELECT array_agg(g) FROM unnest(given) AS g
                                WHERE g <> ALL (memory.all_codes(p.codes, p.person)) AND g NOT LIKE 'person:%')
        WHERE p.slug = page AND p.holder = caller_holder
            AND EXISTS (SELECT 1 FROM unnest(given) AS g
                        WHERE g <> ALL (memory.all_codes(p.codes, p.person)) AND g NOT LIKE 'person:%');
        IF owner = '*' THEN
            INSERT INTO memory.aliases (alias_key, slug, alias, origin)
            SELECT memory.name_key(page_for.name), p.slug, page_for.name, 'name'
            FROM memory.pages AS p
            WHERE p.slug = page AND p.holder = caller_holder
                AND memory.name_key(p.title) <> memory.name_key(page_for.name)
                AND NOT EXISTS (SELECT 1 FROM memory.aliases AS a
                                WHERE a.slug = page AND memory.name_key(a.alias) = memory.name_key(page_for.name))
            ON CONFLICT ON CONSTRAINT aliases_pkey DO NOTHING;
        END IF;
        RETURN page;
    ELSIF NOT page_for.make THEN
        RETURN NULL;
    END IF;

    made := normalize(
        CASE WHEN cardinality(persons) = 1 THEN 'person:' || persons[1]
             ELSE page_for.kind || ':' || page_for.name
                 || coalesce(' (' || (SELECT g FROM unnest(given) AS g WHERE g NOT LIKE 'person:%' LIMIT 1) || ')', '')
        END
        || CASE WHEN page_for.private THEN '@' || owner ELSE '' END
        || CASE WHEN caller_holder = 'owner' THEN '' ELSE '~' || caller_holder END,
        NFC);
    INSERT INTO memory.pages (slug, agent_id, holder, person, type, title, compiled_truth, codes)
    VALUES (made, owner, caller_holder, persons[1], page_for.kind, page_for.name, '',
            coalesce((SELECT array_agg(g) FROM unnest(given) AS g WHERE g NOT LIKE 'person:%'), '{}'));
    RETURN made;
END $function$;

CREATE OR REPLACE FUNCTION memory.pages_one_page()
 RETURNS trigger
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    rows_only boolean := TG_OP = 'INSERT' AND NEW.path IS NULL;
    existing text;
    scheme text;
BEGIN
    IF NOT rows_only AND cardinality(NEW.codes) = 0 THEN
        RETURN NEW;
    END IF;
    NEW.codes := coalesce((SELECT array_agg(DISTINCT memory.name_key(c)) FROM unnest(NEW.codes) AS c), '{}');
    SELECT split_part(c, ':', 1) INTO scheme FROM unnest(memory.all_codes(NEW.codes, NEW.person)) AS c
    GROUP BY 1 HAVING count(*) > 1 LIMIT 1;
    IF scheme IS NOT NULL THEN
        RAISE EXCEPTION 'page % would hold two % codes', NEW.slug, scheme USING ERRCODE = 'check_violation';
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended('memory.page_for:' || NEW.type || ':' || NEW.agent_id, 0));
    SELECT p.slug INTO existing FROM memory.pages AS p
    WHERE p.type = NEW.type AND p.agent_id = NEW.agent_id AND p.holder = NEW.holder AND p.slug <> NEW.slug
        AND memory.all_codes(p.codes, p.person) && memory.all_codes(NEW.codes, NEW.person)
    LIMIT 1;
    IF existing IS NULL AND rows_only THEN
        SELECT m INTO existing
        FROM memory.matching_pages_for_holder(
            NEW.type, NEW.title, memory.all_codes(NEW.codes, NEW.person), NEW.agent_id, NEW.holder
        ) AS m
        WHERE m <> NEW.slug LIMIT 1;
    END IF;
    IF existing IS NOT NULL THEN
        RAISE EXCEPTION 'a % page already names this: %', NEW.type, existing USING ERRCODE = 'unique_violation';
    END IF;
    RETURN NEW;
END $function$;

CREATE OR REPLACE FUNCTION memory.check_sources(sources bigint[])
 RETURNS void
 LANGUAGE plpgsql
 STABLE SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    caller_holder text := public.lina_current_person();
BEGIN
    IF caller_holder IS NULL THEN
        RAISE EXCEPTION 'no active person holder' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF EXISTS (SELECT 1 FROM unnest(check_sources.sources) AS s(message_id)
               WHERE NOT EXISTS (SELECT 1 FROM talk.messages AS m
                                 WHERE m.message_id = s.message_id
                                     AND m.holder = caller_holder
                                     AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents'))) THEN
        RAISE EXCEPTION 'a source of the line is not a message the caller may read'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
END $function$;

-- Internal helpers in talk so memory trigger/checker functions do not add new cross-schema table reads.
CREATE FUNCTION talk.conversation_holder(conv uuid) RETURNS text
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT c.holder FROM talk.conversations AS c WHERE c.conversation_id = conversation_holder.conv;
END;
REVOKE ALL ON FUNCTION talk.conversation_holder(uuid) FROM PUBLIC, lina_app;

CREATE FUNCTION talk.owner_said_message(msg_id bigint) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (
        SELECT 1 FROM talk.messages AS m
        WHERE m.message_id = owner_said_message.msg_id
            AND m.agent_id = public.lina_current_agent()
            AND m.holder = public.lina_current_person()
            AND m.speaker = 'owner' AND m.grade = 'owner'
            AND m.forgotten_at IS NULL
    );
END;
REVOKE ALL ON FUNCTION talk.owner_said_message(bigint) FROM PUBLIC, lina_app;

CREATE OR REPLACE FUNCTION memory.person_said(sources bigint[]) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT public.lina_current_person() IS NOT NULL
        AND coalesce(cardinality(person_said.sources), 0) > 0
        AND NOT EXISTS (
            SELECT 1 FROM unnest(person_said.sources) AS s(message_id)
            WHERE NOT talk.owner_said_message(s.message_id)
        );
END;

CREATE OR REPLACE FUNCTION memory.similar_line(page text, who text, text text, other bigint) RETURNS bigint
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    WITH terms AS (
        SELECT DISTINCT memory.term(word) AS term
        FROM regexp_split_to_table(similar_line.text, '[[:space:]]+') AS word
        WHERE memory.term(word) <> ''
    )
    SELECT l.line_id
    FROM memory.lines AS l,
        LATERAL (SELECT count(*) FILTER (WHERE strpos(memory.fold(l.text), terms.term) > 0)::numeric
                     / nullif(count(*), 0) AS share
                 FROM terms) AS held
    WHERE (l.page_slug = similar_line.page
           OR (similar_line.page IS NULL AND l.page_slug IS NULL AND l.who = similar_line.who))
        AND l.agent_id IN ('*', public.lina_current_agent())
        AND l.holder = public.lina_current_person()
        AND l.state IN ('current', 'contested')
        AND l.line_id IS DISTINCT FROM similar_line.other
        AND held.share >= 0.8
    ORDER BY held.share DESC, l.at DESC, l.line_id DESC
    LIMIT 1;
END;

CREATE OR REPLACE FUNCTION memory.write_line(
    page text,
    who text,
    at date,
    text text,
    sources bigint[],
    channel_source bigint,
    spans bigint[],
    use_state text,
    replaces bigint,
    keeps bigint,
    subject_key text DEFAULT NULL
)
 RETURNS TABLE(outcome text, line_id bigint)
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
#variable_conflict use_column
DECLARE
    caller_holder text := public.lina_current_person();
    page_owner text := '*';
    page_type text;
    page_holder text;
    prior memory.lines;
    earlier memory.lines;
    rival memory.lines;
    held_row memory.lines;
    alike bigint;
    held bigint;
    split_held bigint;
    made bigint;
    norm_subject text := nullif(btrim(write_line.subject_key), '');
    effective_subject text;
    effective_at date := write_line.at;
    reconcile boolean := false;
    has_newer boolean := false;
BEGIN
    IF caller_holder IS NULL THEN
        RAISE EXCEPTION 'no active person holder' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF write_line.channel_source IS NOT NULL AND caller_holder <> 'owner' THEN
        RAISE EXCEPTION 'channel sources are owner-only' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF write_line.use_state IS NULL OR write_line.use_state NOT IN ('read', 'used') THEN
        RAISE EXCEPTION 'use_state % is neither read nor used', write_line.use_state
            USING ERRCODE = 'check_violation';
    END IF;
    IF write_line.page IS NOT NULL THEN
        SELECT p.agent_id, p.type, p.holder INTO page_owner, page_type, page_holder
        FROM memory.pages AS p WHERE p.slug = write_line.page;
        IF NOT coalesce(page_owner IN ('*', public.lina_current_agent()) AND page_holder = caller_holder, false) THEN
            RAISE EXCEPTION 'page % is neither shared nor the caller''s', write_line.page
                USING ERRCODE = 'insufficient_privilege';
        END IF;
    END IF;
    PERFORM memory.check_sources(write_line.sources);
    IF page_owner = '*' AND page_type = 'agent'
       AND (write_line.channel_source IS NOT NULL OR cardinality(write_line.spans) > 0
            OR NOT memory.person_said(write_line.sources)
            OR EXISTS (SELECT 1 FROM talk.messages AS m WHERE m.message_id = ANY(write_line.sources)
                       AND (m.role IS DISTINCT FROM 'user' OR m.source <> 'agent'))) THEN
        RAISE EXCEPTION 'each source on a shared agent page must be the person''s own message'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF EXISTS (SELECT 1 FROM unnest(write_line.spans) AS c(span_id)
               WHERE NOT EXISTS (SELECT 1 FROM memory.spans AS p
                                 WHERE p.span_id = c.span_id
                                     AND p.agent_id = public.lina_current_agent()
                                     AND p.holder = caller_holder)) THEN
        RAISE EXCEPTION 'a span of the line is not a passage of a source of the caller'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF write_line.replaces IS NOT NULL THEN
        SELECT l.* INTO prior
        FROM memory.lines AS l
        WHERE l.line_id = write_line.replaces
            AND l.agent_id IN ('*', public.lina_current_agent())
            AND l.holder = caller_holder
            AND (l.page_slug = write_line.page
                 OR (write_line.page IS NULL AND l.page_slug IS NULL AND l.who = write_line.who)
                 -- A card shows the lines of a person's marked files beside those of the person's shared page, and
                 -- a file takes no line from here: the line that corrects one goes on the shared page.
                 OR EXISTS (SELECT 1 FROM memory.pages AS file, memory.pages AS shared
                            WHERE file.slug = l.page_slug AND file.path IS NOT NULL
                                AND file.holder = caller_holder
                                AND shared.slug = write_line.page AND shared.agent_id = '*'
                                AND shared.holder = caller_holder
                                AND shared.person = file.marked_person))
        FOR UPDATE OF l;
        IF NOT FOUND THEN
            RETURN QUERY SELECT 'missing', write_line.replaces;
            RETURN;
        END IF;
    END IF;
    IF write_line.keeps IS NOT NULL
        AND NOT EXISTS (SELECT 1 FROM memory.lines AS l
                        WHERE l.line_id = write_line.keeps
                            AND l.agent_id IN ('*', public.lina_current_agent())
                            AND l.holder = caller_holder
                            AND (l.page_slug = write_line.page
                                 OR (write_line.page IS NULL AND l.page_slug IS NULL AND l.who = write_line.who))) THEN
        RETURN QUERY SELECT 'missing', write_line.keeps;
        RETURN;
    END IF;
    IF write_line.replaces IS NOT NULL THEN
        IF prior.state NOT IN ('current', 'contested') THEN
            RETURN QUERY SELECT 'closed', coalesce(prior.replaced_by, prior.line_id);
            RETURN;
        END IF;
        IF (prior.grade = 'owner' OR prior.in_file) AND NOT memory.person_said(write_line.sources) THEN
            INSERT INTO memory.line_events (line_id, kind, reason, sources, channel_source, before)
            VALUES (prior.line_id, 'refused', 'owner_line', write_line.sources, write_line.channel_source,
                    left(prior.text, 300));
            RETURN QUERY SELECT 'refused', prior.line_id;
            RETURN;
        END IF;
        IF norm_subject IS NULL AND prior.subject_key IS NOT NULL THEN
            norm_subject := nullif(btrim(prior.subject_key), '');
        END IF;
    END IF;

    SELECT l.* INTO held_row
    FROM memory.lines AS l
    WHERE (l.page_slug = write_line.page
           OR (write_line.page IS NULL AND l.page_slug IS NULL AND l.who = write_line.who))
        AND l.agent_id IN ('*', public.lina_current_agent())
        AND l.holder = caller_holder
        AND l.state IN ('current', 'contested')
        AND memory.fold(l.text) = memory.fold(write_line.text)
        AND (norm_subject IS NULL
             OR l.subject_key IS NULL
             OR memory.fold(l.subject_key) = memory.fold(norm_subject))
    ORDER BY CASE WHEN norm_subject IS NOT NULL AND l.subject_key IS NOT NULL THEN 0 ELSE 1 END, l.line_id
    LIMIT 1
    FOR UPDATE;
    IF FOUND THEN
        effective_subject := coalesce(norm_subject, nullif(btrim(held_row.subject_key), ''));
        IF write_line.page IS NOT NULL
            AND effective_subject IS NOT NULL
            AND write_line.at > held_row.at
            AND NOT ((held_row.grade = 'owner' OR held_row.in_file) AND NOT memory.person_said(write_line.sources))
        THEN
            IF held_row.subject_key IS NULL AND norm_subject IS NOT NULL THEN
                UPDATE memory.lines SET subject_key = norm_subject WHERE line_id = held_row.line_id;
            END IF;
            -- Preserve held_row.at for refinement-history restoration by inserting a newer row and superseding held_row.
            split_held := held_row.line_id;
            held := NULL;
        ELSE
            held := held_row.line_id;
        END IF;
    ELSE
        effective_subject := norm_subject;
    END IF;
    IF held IS NULL AND write_line.keeps IS NULL
        AND NOT (
            effective_subject IS NOT NULL AND write_line.page IS NOT NULL AND EXISTS (
                SELECT 1 FROM memory.lines AS l
                WHERE l.page_slug = write_line.page
                    AND l.agent_id IN ('*', public.lina_current_agent())
                    AND l.holder = caller_holder
                    AND l.state IN ('current', 'contested')
                    AND l.subject_key IS NOT NULL
                    AND memory.fold(l.subject_key) = memory.fold(effective_subject)
                    AND (memory.fold(l.text) <> memory.fold(write_line.text) OR l.at < write_line.at)
            )
        )
    THEN
        alike := memory.similar_line(write_line.page, write_line.who, write_line.text, write_line.replaces);
        IF alike IS NOT NULL THEN
            RETURN QUERY SELECT 'similar', alike;
            RETURN;
        END IF;
    END IF;

    IF held IS NOT NULL THEN
        IF write_line.use_state = 'used' THEN
            UPDATE memory.lines AS l SET use_state = 'used' WHERE l.line_id = held AND l.use_state = 'read';
        END IF;
        made := held;
        IF write_line.page IS NOT NULL AND effective_subject IS NOT NULL THEN
            IF held_row.subject_key IS NULL AND norm_subject IS NOT NULL THEN
                UPDATE memory.lines SET subject_key = norm_subject WHERE line_id = held;
                reconcile := true;
            END IF;
            effective_at := held_row.at;
        END IF;
    ELSE
        INSERT INTO memory.lines (agent_id, holder, page_slug, who, at, grade, text, use_state, subject_key)
        VALUES (page_owner, caller_holder, write_line.page, write_line.who, write_line.at,
                CASE WHEN write_line.channel_source IS NOT NULL OR cardinality(write_line.spans) > 0 THEN 'external'
                     ELSE (SELECT memory.lowest_grade(ARRAY[memory.lowest_grade(array_agg(m.grade)), 'agent'])
                           FROM talk.messages AS m WHERE m.message_id = ANY (write_line.sources))
                END,
                write_line.text, write_line.use_state, effective_subject)
        RETURNING line_id INTO made;
        IF write_line.channel_source IS NOT NULL THEN
            INSERT INTO memory.line_channel_sources (line_id, message_id) VALUES (made, write_line.channel_source);
        END IF;
        effective_at := write_line.at;
        reconcile := effective_subject IS NOT NULL AND write_line.page IS NOT NULL;
    END IF;
    INSERT INTO memory.line_sources (line_id, message_id, agent_id, holder, seen)
    SELECT DISTINCT made, s.message_id, page_owner, caller_holder, write_line.at
    FROM unnest(write_line.sources) AS s(message_id)
    ON CONFLICT DO NOTHING;
    INSERT INTO memory.line_sources (line_id, message_id, agent_id, holder, seen, span_id)
    SELECT DISTINCT made, s.message_id, page_owner, caller_holder, write_line.at, p.span_id
    FROM unnest(write_line.spans) AS c(span_id)
    JOIN memory.spans AS p ON p.span_id = c.span_id
    JOIN memory.sources AS s ON s.source_id = p.source_id
    ON CONFLICT DO NOTHING;
    INSERT INTO memory.line_events (line_id, kind, sources, channel_source, after)
    VALUES (made, CASE WHEN held IS NULL THEN 'added' ELSE 'repeated' END, write_line.sources,
            write_line.channel_source, left(write_line.text, 300));

    IF write_line.replaces IS NOT NULL AND write_line.replaces <> made THEN
        UPDATE memory.lines SET state = 'replaced', replaced_by = made, contested_with = NULL
        WHERE line_id = prior.line_id;
        UPDATE memory.lines AS l
        SET state = CASE
                WHEN EXISTS (
                    SELECT 1 FROM memory.lines AS o
                    WHERE o.line_id <> l.line_id AND o.line_id <> prior.line_id
                        AND o.holder = caller_holder
                        AND o.state = 'contested'
                        AND (o.contested_with = l.line_id
                             OR (l.page_slug IS NOT NULL AND l.subject_key IS NOT NULL
                                 AND o.page_slug = l.page_slug
                                 AND memory.fold(o.subject_key) = memory.fold(l.subject_key)
                                 AND o.at = l.at))
                ) THEN 'contested'
                ELSE 'current'
            END,
            contested_with = (
                SELECT o.line_id FROM memory.lines AS o
                WHERE o.line_id <> l.line_id AND o.line_id <> prior.line_id
                    AND o.holder = caller_holder
                    AND o.state = 'contested'
                    AND (o.contested_with = l.line_id
                         OR (l.page_slug IS NOT NULL AND l.subject_key IS NOT NULL
                             AND o.page_slug = l.page_slug
                             AND memory.fold(o.subject_key) = memory.fold(l.subject_key)
                             AND o.at = l.at))
                ORDER BY o.line_id LIMIT 1
            )
        WHERE l.holder = caller_holder AND l.state = 'contested'
            AND (l.line_id = prior.contested_with OR l.contested_with = prior.line_id);
        INSERT INTO memory.line_events (line_id, kind, sources, channel_source, before)
        VALUES (prior.line_id, 'replaced', write_line.sources, write_line.channel_source, left(prior.text, 300));
        PERFORM memory.stale_compiled(prior.page_slug);
    END IF;
    IF reconcile AND effective_subject IS NOT NULL AND write_line.page IS NOT NULL THEN
        SELECT EXISTS (
            SELECT 1 FROM memory.lines AS l
            WHERE l.page_slug = write_line.page
                AND l.line_id <> made
                AND l.agent_id IN ('*', public.lina_current_agent())
                AND l.holder = caller_holder
                AND l.state IN ('current', 'contested')
                AND l.subject_key IS NOT NULL
                AND memory.fold(l.subject_key) = memory.fold(effective_subject)
                AND memory.fold(l.text) <> memory.fold(write_line.text)
                AND l.at > effective_at
        ) INTO has_newer;

        IF has_newer THEN
            IF held IS NULL
                OR NOT ((held_row.grade = 'owner' OR held_row.in_file) AND NOT memory.person_said(write_line.sources))
            THEN
                UPDATE memory.lines
                SET state = 'ended', ended_at = now(), end_reason = 'superseded', contested_with = NULL
                WHERE line_id = made;
                INSERT INTO memory.line_events (line_id, kind, reason, sources, channel_source, before)
                VALUES (made, 'ended', 'superseded', write_line.sources, write_line.channel_source,
                        left(write_line.text, 300));
            END IF;
            IF split_held IS NOT NULL THEN
                UPDATE memory.lines
                SET state = 'ended', ended_at = now(), end_reason = 'superseded', contested_with = NULL
                WHERE line_id = split_held AND state IN ('current', 'contested');
                IF FOUND THEN
                    INSERT INTO memory.line_events (line_id, kind, reason, sources, channel_source, before)
                    VALUES (split_held, 'ended', 'superseded', write_line.sources, write_line.channel_source,
                            left(held_row.text, 300));
                END IF;
            END IF;
        ELSE
            FOR earlier IN
                SELECT l.*
                FROM memory.lines AS l
                WHERE l.page_slug = write_line.page
                    AND l.line_id <> made
                    AND l.agent_id IN ('*', public.lina_current_agent())
                    AND l.holder = caller_holder
                    AND l.state IN ('current', 'contested')
                    AND l.subject_key IS NOT NULL
                    AND memory.fold(l.subject_key) = memory.fold(effective_subject)
                    AND l.at < effective_at
                ORDER BY l.line_id
                FOR UPDATE
            LOOP
                IF (earlier.grade = 'owner' OR earlier.in_file) AND NOT memory.person_said(write_line.sources) THEN
                    INSERT INTO memory.line_events (line_id, kind, reason, sources, channel_source, before)
                    VALUES (earlier.line_id, 'refused', 'owner_line', write_line.sources, write_line.channel_source,
                            left(earlier.text, 300));
                ELSE
                    UPDATE memory.lines
                    SET state = 'ended', ended_at = now(), end_reason = 'superseded', contested_with = NULL
                    WHERE line_id = earlier.line_id;
                    UPDATE memory.lines AS l
                    SET state = CASE
                            WHEN EXISTS (
                                SELECT 1 FROM memory.lines AS o
                                WHERE o.line_id <> l.line_id AND o.line_id <> earlier.line_id
                                    AND o.holder = caller_holder
                                    AND o.state = 'contested'
                                    AND (o.contested_with = l.line_id
                                         OR (l.page_slug IS NOT NULL AND l.subject_key IS NOT NULL
                                             AND o.page_slug = l.page_slug
                                             AND memory.fold(o.subject_key) = memory.fold(l.subject_key)
                                             AND o.at = l.at))
                            ) THEN 'contested'
                            ELSE 'current'
                        END,
                        contested_with = (
                            SELECT o.line_id FROM memory.lines AS o
                            WHERE o.line_id <> l.line_id AND o.line_id <> earlier.line_id
                                AND o.holder = caller_holder
                                AND o.state = 'contested'
                                AND (o.contested_with = l.line_id
                                     OR (l.page_slug IS NOT NULL AND l.subject_key IS NOT NULL
                                         AND o.page_slug = l.page_slug
                                         AND memory.fold(o.subject_key) = memory.fold(l.subject_key)
                                         AND o.at = l.at))
                            ORDER BY o.line_id LIMIT 1
                        )
                    WHERE l.holder = caller_holder AND l.state = 'contested'
                        AND (l.line_id = earlier.contested_with OR l.contested_with = earlier.line_id);
                    INSERT INTO memory.line_events (line_id, kind, reason, sources, channel_source, before)
                    VALUES (earlier.line_id, 'ended', 'superseded', write_line.sources, write_line.channel_source,
                            left(earlier.text, 300));
                    PERFORM memory.stale_compiled(write_line.page);
                END IF;
            END LOOP;

            SELECT l.* INTO rival
            FROM memory.lines AS l
            WHERE l.page_slug = write_line.page
                AND l.line_id <> made
                AND l.agent_id IN ('*', public.lina_current_agent())
                AND l.holder = caller_holder
                AND l.state IN ('current', 'contested')
                AND l.subject_key IS NOT NULL
                AND memory.fold(l.subject_key) = memory.fold(effective_subject)
                AND memory.fold(l.text) <> memory.fold(write_line.text)
                AND l.at = effective_at
            ORDER BY l.line_id
            LIMIT 1
            FOR UPDATE;
            IF FOUND THEN
                UPDATE memory.lines
                SET state = 'contested', contested_with = rival.line_id
                WHERE line_id = made;
                INSERT INTO memory.line_events (line_id, kind, sources, channel_source, before)
                VALUES (made, 'contested', write_line.sources, write_line.channel_source,
                        left(write_line.text, 300));

                WITH promoted AS (
                    UPDATE memory.lines AS l
                    SET state = 'contested', contested_with = made
                    WHERE l.page_slug = write_line.page
                        AND l.line_id <> made
                        AND l.agent_id IN ('*', public.lina_current_agent())
                        AND l.holder = caller_holder
                        AND l.state = 'current'
                        AND l.subject_key IS NOT NULL
                        AND memory.fold(l.subject_key) = memory.fold(effective_subject)
                        AND memory.fold(l.text) <> memory.fold(write_line.text)
                        AND l.at = effective_at
                    RETURNING l.line_id, l.text
                )
                INSERT INTO memory.line_events (line_id, kind, sources, channel_source, before)
                SELECT p.line_id, 'contested', write_line.sources, write_line.channel_source, left(p.text, 300)
                FROM promoted AS p;

                PERFORM memory.stale_compiled(write_line.page);
            END IF;
        END IF;
    END IF;
    RETURN QUERY SELECT CASE WHEN held IS NULL THEN 'added' ELSE 'repeated' END, made;
END $function$;

CREATE OR REPLACE FUNCTION memory.partner_gone() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
    replacement bigint;
BEGIN
    IF NEW.page_slug IS NOT NULL AND NEW.subject_key IS NOT NULL THEN
        SELECT o.line_id INTO replacement
        FROM memory.lines AS o
        WHERE o.line_id <> NEW.line_id
            AND o.page_slug = NEW.page_slug
            AND o.agent_id IN ('*', NEW.agent_id)
            AND o.holder = NEW.holder
            AND o.state IN ('current', 'contested')
            AND o.subject_key IS NOT NULL
            AND memory.fold(o.subject_key) = memory.fold(NEW.subject_key)
            AND memory.fold(o.text) <> memory.fold(NEW.text)
            AND o.at = NEW.at
        ORDER BY o.line_id
        LIMIT 1;
    END IF;
    IF replacement IS NOT NULL THEN
        NEW.contested_with := replacement;
    ELSE
        NEW.state := 'current';
    END IF;
    RETURN NEW;
END $function$;

CREATE OR REPLACE FUNCTION memory.set_compiled(page text, text text)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    caller_holder text := public.lina_current_person();
    old text;
BEGIN
    SELECT p.compiled_truth INTO old
    FROM memory.pages AS p
    WHERE p.slug = set_compiled.page
        AND p.agent_id IN ('*', public.lina_current_agent())
        AND p.holder = caller_holder
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'page % is neither shared nor the caller''s', set_compiled.page
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE memory.pages SET compiled_truth = set_compiled.text, compiled_at = now()
    WHERE slug = set_compiled.page AND holder = caller_holder;
    IF old IS DISTINCT FROM set_compiled.text THEN
        INSERT INTO memory.line_events (page_slug, kind, before, after)
        VALUES (set_compiled.page, 'replaced', left(old, 300), left(set_compiled.text, 300));
    END IF;
END $function$;

CREATE OR REPLACE FUNCTION memory.use_line(line bigint)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    UPDATE memory.lines SET use_state = 'used'
    WHERE line_id = use_line.line
        AND agent_id IN ('*', public.lina_current_agent())
        AND holder = public.lina_current_person();
    IF NOT FOUND THEN
        RAISE EXCEPTION 'line % is neither shared nor the caller''s', use_line.line
            USING ERRCODE = 'insufficient_privilege';
    END IF;
END $function$;

CREATE OR REPLACE FUNCTION memory.contest_lines(line bigint, other bigint, sources bigint[])
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    caller_holder text := public.lina_current_person();
BEGIN
    PERFORM memory.check_sources(contest_lines.sources);
    PERFORM 1
    FROM memory.lines AS a, memory.lines AS b
    WHERE a.line_id = contest_lines.line AND b.line_id = contest_lines.other AND a.line_id <> b.line_id
        AND a.state = 'current' AND b.state = 'current'
        AND a.agent_id IN ('*', public.lina_current_agent()) AND b.agent_id IN ('*', public.lina_current_agent())
        AND a.holder = caller_holder AND b.holder = caller_holder
        AND (a.page_slug = b.page_slug OR (a.page_slug IS NULL AND b.page_slug IS NULL AND a.who = b.who))
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'lines % and % are not two current lines of one place that the caller reads',
            contest_lines.line, contest_lines.other
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE memory.lines
    SET state = 'contested',
        contested_with = CASE WHEN line_id = contest_lines.line THEN contest_lines.other ELSE contest_lines.line END
    WHERE line_id IN (contest_lines.line, contest_lines.other);
    INSERT INTO memory.line_events (line_id, kind, sources, before)
    SELECT l.line_id, 'contested', contest_lines.sources, left(l.text, 300)
    FROM memory.lines AS l WHERE l.line_id IN (contest_lines.line, contest_lines.other);
END $function$;

CREATE OR REPLACE FUNCTION memory.end_line(line bigint, reason text, sources bigint[])
 RETURNS boolean
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    caller_holder text := public.lina_current_person();
    prior memory.lines;
BEGIN
    PERFORM memory.check_sources(end_line.sources);
    SELECT l.* INTO prior
    FROM memory.lines AS l
    WHERE l.line_id = end_line.line
        AND l.agent_id IN ('*', public.lina_current_agent())
        AND l.holder = caller_holder
        AND l.state IN ('current', 'contested')
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'line % is not a shown line the caller reads', end_line.line
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF (prior.grade = 'owner' OR prior.in_file) AND NOT memory.person_said(end_line.sources) THEN
        INSERT INTO memory.line_events (line_id, kind, reason, sources, before)
        VALUES (prior.line_id, 'refused', 'owner_line', end_line.sources, left(prior.text, 300));
        RETURN false;
    END IF;
    UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = end_line.reason, contested_with = NULL
    WHERE line_id = prior.line_id;
    UPDATE memory.lines AS l
    SET state = CASE
            WHEN EXISTS (
                SELECT 1 FROM memory.lines AS o
                WHERE o.line_id <> l.line_id AND o.line_id <> prior.line_id
                    AND o.holder = caller_holder
                    AND o.state = 'contested'
                    AND (o.contested_with = l.line_id
                         OR o.contested_with = prior.line_id
                         OR o.line_id = prior.contested_with
                         OR (l.page_slug IS NOT NULL AND l.subject_key IS NOT NULL
                             AND o.page_slug = l.page_slug
                             AND memory.fold(o.subject_key) = memory.fold(l.subject_key)
                             AND o.at = l.at))
            ) THEN 'contested'
            ELSE 'current'
        END,
        contested_with = (
            SELECT o.line_id FROM memory.lines AS o
            WHERE o.line_id <> l.line_id AND o.line_id <> prior.line_id
                AND o.holder = caller_holder
                AND o.state = 'contested'
                AND (o.contested_with = l.line_id
                     OR o.contested_with = prior.line_id
                     OR o.line_id = prior.contested_with
                     OR (l.page_slug IS NOT NULL AND l.subject_key IS NOT NULL
                         AND o.page_slug = l.page_slug
                         AND memory.fold(o.subject_key) = memory.fold(l.subject_key)
                         AND o.at = l.at))
            ORDER BY o.line_id LIMIT 1
        )
    WHERE l.holder = caller_holder AND l.state = 'contested'
        AND (l.line_id = prior.contested_with OR l.contested_with = prior.line_id);
    INSERT INTO memory.line_events (line_id, kind, reason, sources, before)
    VALUES (prior.line_id, 'ended', end_line.reason, end_line.sources, left(prior.text, 300));
    PERFORM memory.stale_compiled(prior.page_slug);
    RETURN true;
END $function$;

CREATE OR REPLACE FUNCTION memory.lock_compilation_page(page text) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM FROM memory.pages AS p
    WHERE p.slug = lock_compilation_page.page AND p.path IS NULL
        AND p.agent_id IN ('*', public.lina_current_agent())
        AND p.holder = public.lina_current_person()
    FOR NO KEY UPDATE;
    RETURN FOUND;
END $$;

CREATE OR REPLACE FUNCTION memory.add_span(source bigint, start_char integer, end_char integer) RETURNS bigint
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    caller_holder text := public.lina_current_person();
    held record;
    made bigint;
BEGIN
    SELECT s.body, s.sha256, s.agent_id, s.holder INTO held
    FROM memory.sources AS s
    WHERE s.source_id = add_span.source
        AND s.agent_id = public.lina_current_agent()
        AND s.holder = caller_holder
    FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'source % is not one of the caller''s', add_span.source
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF held.body IS NULL THEN
        RAISE EXCEPTION 'source % is kept by reference, so no span of it can be checked', add_span.source
            USING ERRCODE = 'object_not_in_prerequisite_state';
    END IF;
    IF encode(sha256(convert_to(held.body, 'UTF8')), 'hex') <> held.sha256 THEN
        RAISE EXCEPTION 'source % no longer matches its digest', add_span.source
            USING ERRCODE = 'data_corrupted';
    END IF;
    IF add_span.start_char < 0 OR add_span.end_char <= add_span.start_char
       OR add_span.end_char > char_length(held.body) THEN
        RAISE EXCEPTION 'characters % to % are outside source %', add_span.start_char, add_span.end_char,
            add_span.source USING ERRCODE = 'invalid_parameter_value';
    END IF;
    IF EXISTS (
        SELECT 1 FROM memory.forgotten AS fg
        WHERE fg.kind = 'span'
            AND fg.span_source_id = add_span.source
            AND fg.span_start < add_span.end_char
            AND add_span.start_char < fg.span_end
    ) THEN
        RETURN NULL;
    END IF;
    INSERT INTO memory.spans (source_id, agent_id, holder, start_char, end_char, sha256)
    VALUES (add_span.source, held.agent_id, held.holder, add_span.start_char, add_span.end_char,
            encode(sha256(convert_to(substr(held.body, add_span.start_char + 1,
                                            add_span.end_char - add_span.start_char), 'UTF8')), 'hex'))
    ON CONFLICT DO NOTHING
    RETURNING span_id INTO made;
    IF made IS NULL THEN
        SELECT p.span_id INTO made FROM memory.spans AS p
        WHERE p.source_id = add_span.source AND p.start_char = add_span.start_char AND p.end_char = add_span.end_char;
    END IF;
    RETURN made;
END $$;

CREATE OR REPLACE FUNCTION memory.put_vector(kind text, item_id bigint, model text, embedding vector, digest text)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    caller_holder text := public.lina_current_person();
    row_owner text;
    row_holder text;
    body text;
BEGIN
    IF caller_holder IS NULL THEN
        RAISE EXCEPTION 'no active person holder' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF put_vector.kind = 'msg' THEN
        SELECT CASE WHEN m.scope = 'agents' THEN '*' ELSE m.agent_id END, m.holder, m.content
        INTO row_owner, row_holder, body
        FROM talk.messages AS m
        WHERE m.message_id = put_vector.item_id
            AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
            AND m.holder = caller_holder
            AND m.role IN ('user', 'assistant') AND m.forgotten_at IS NULL
        FOR SHARE;
    ELSIF put_vector.kind = 'sum' THEN
        SELECT s.agent_id, s.holder, s.text INTO row_owner, row_holder, body
        FROM memory.summaries AS s
        WHERE s.summary_id = put_vector.item_id
            AND s.agent_id = public.lina_current_agent()
            AND s.holder = caller_holder
        FOR SHARE;
    ELSIF put_vector.kind = 'line' THEN
        SELECT l.agent_id, l.holder, l.text INTO row_owner, row_holder, body
        FROM memory.lines AS l
        WHERE l.line_id = put_vector.item_id
            AND l.agent_id IN ('*', public.lina_current_agent())
            AND l.holder = caller_holder
        FOR SHARE;
    ELSIF put_vector.kind = 'page' THEN
        SELECT p.agent_id, p.holder, p.title || ' ' || p.compiled_truth INTO row_owner, row_holder, body
        FROM memory.pages AS p
        WHERE p.page_id = put_vector.item_id
            AND p.agent_id IN ('*', public.lina_current_agent())
            AND p.holder = caller_holder
        FOR SHARE;
    END IF;
    IF row_owner IS NULL THEN
        RAISE EXCEPTION 'no % row % that the caller may read', put_vector.kind, put_vector.item_id
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF md5(body) IS DISTINCT FROM put_vector.digest THEN
        RETURN;
    END IF;
    IF public.vector_dims(put_vector.embedding) = 2048 THEN
        INSERT INTO memory.embeddings_2048 (kind, item_id, agent_id, holder, model, embedding)
        VALUES (put_vector.kind, put_vector.item_id, row_owner, row_holder, put_vector.model, put_vector.embedding::public.halfvec(2048))
        ON CONFLICT ON CONSTRAINT embeddings_2048_pkey
        DO UPDATE SET agent_id = excluded.agent_id, holder = excluded.holder, embedding = excluded.embedding;
        RETURN;
    END IF;
    INSERT INTO memory.embeddings (kind, item_id, agent_id, holder, model, dim, embedding)
    VALUES (put_vector.kind, put_vector.item_id, row_owner, row_holder, put_vector.model, public.vector_dims(put_vector.embedding), put_vector.embedding)
    ON CONFLICT ON CONSTRAINT embeddings_pkey
    DO UPDATE SET agent_id = excluded.agent_id, holder = excluded.holder, dim = excluded.dim, embedding = excluded.embedding;
END $function$;

CREATE OR REPLACE FUNCTION memory.store_summary(conv uuid, level_no integer, first_seq bigint, last_seq bigint,
    sources text[], result_text text) RETURNS void
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    input_kind text;
    source_ids text[];
    revisions text[];
    new_summary_id bigint;
    caller text := public.lina_current_agent();
    caller_holder text := public.lina_current_person();
BEGIN
    IF caller_holder IS NULL THEN
        RETURN;
    END IF;
    -- talk.lock_conversation runs as invoker under talk.conversations's restrictive holder RLS.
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
                AND s.holder = caller_holder
                AND s.from_turn >= first_seq AND s.to_turn <= last_seq
        ) r;
    END IF;
    IF revisions = sources THEN
        INSERT INTO memory.summaries (
            agent_id, holder, stream_kind, stream_id, conversation_id, depth, from_turn, to_turn, text
        )
        VALUES (
            caller, caller_holder, 'talk', conv::text, conv, level_no, first_seq, last_seq, result_text
        )
        ON CONFLICT DO NOTHING
        RETURNING summary_id INTO new_summary_id;
        IF new_summary_id IS NOT NULL THEN
            INSERT INTO memory.summary_inputs (
                summary_id, ordinal, agent_id, holder, source_kind, source_id, revision
            )
            SELECT new_summary_id, (u.ord - 1)::integer, caller, caller_holder, input_kind, u.source_id, u.revision
            FROM unnest(source_ids, revisions) WITH ORDINALITY AS u(source_id, revision, ord);
        END IF;
    END IF;
END $$;

CREATE OR REPLACE FUNCTION memory.queue_turn() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    conv_holder text := talk.conversation_holder(NEW.conversation_id);
BEGIN
    INSERT INTO memory.turn_outbox (turn_id, agent_id, holder)
    VALUES (NEW.turn_id, NEW.agent_id, coalesce(conv_holder, 'owner'))
    ON CONFLICT DO NOTHING;
    RETURN NEW;
END $$;

-- Preserve 0312's width-cast planning guard and 0336's memory.summaries table, adding holder isolation to every leg
-- and restricting goals, to-dos, and decisions to owner conversations.
CREATE OR REPLACE FUNCTION memory.search(terms text[], query_vector vector, model text, n integer)
    RETURNS TABLE (ref text, kind text, at timestamptz, grade text, text text, score double precision)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp SET hnsw.iterative_scan = strict_order
BEGIN ATOMIC
    WITH wanted AS (
        SELECT array_agg(DISTINCT memory.term(word)) AS terms FROM unnest(terms) AS word WHERE memory.term(word) <> ''
    ), holders AS (
        SELECT public.lina_current_holders() AS list
    ), held AS (
        SELECT found.message_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT m.message_id FROM talk.messages AS m
                     WHERE memory.grams(m.content) @> memory.grams(term)
                         AND m.role IS DISTINCT FROM 'tool' AND length(m.content) <= 20000
                         AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
                         AND m.holder = ANY (holders.list)
                         AND m.forgotten_at IS NULL
                         AND strpos(memory.fold(m.content), term) > 0
                     UNION ALL
                     SELECT m.message_id FROM talk.messages AS m
                     WHERE m.role IS DISTINCT FROM 'tool' AND length(m.content) > 20000
                         AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
                         AND m.holder = ANY (holders.list)
                         AND m.forgotten_at IS NULL
                         AND strpos(memory.fold(m.content), term) > 0) AS found
        GROUP BY found.message_id
    ), summed AS (
        SELECT found.summary_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT s.summary_id FROM memory.summaries AS s
                     WHERE memory.grams(s.text) @> memory.grams(term)
                         AND s.agent_id = public.lina_current_agent()
                         AND s.holder = ANY (holders.list)
                         AND strpos(memory.fold(s.text), term) > 0) AS found
        GROUP BY found.summary_id
    ), lined AS (
        SELECT found.line_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT l.line_id FROM memory.lines AS l
                     WHERE memory.grams(l.text) @> memory.grams(term)
                         AND l.agent_id IN ('*', public.lina_current_agent())
                         AND l.holder = ANY (holders.list)
                         AND l.state IN ('current', 'contested')
                         AND NOT EXISTS (SELECT 1 FROM memory.line_sources AS s
                                             JOIN talk.messages AS m USING (message_id)
                                         WHERE s.line_id = l.line_id AND m.forgotten_at IS NOT NULL)
                         AND strpos(memory.fold(l.text), term) > 0) AS found
        GROUP BY found.line_id
    ), paged AS (
        SELECT found.slug, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT p.slug FROM memory.pages AS p
                     WHERE memory.grams(p.title || ' ' || p.compiled_truth) @> memory.grams(term)
                         AND p.agent_id IN ('*', public.lina_current_agent())
                         AND p.holder = ANY (holders.list)
                         AND strpos(memory.fold(p.title || ' ' || p.compiled_truth), term) > 0) AS found
        GROUP BY found.slug
    ), goaled AS (
        SELECT found.goal_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT g.goal_id FROM goals.goals AS g
                     WHERE 'owner' = ANY (holders.list)
                         AND strpos(memory.fold(concat_ws(' ', g.title, g.direction, nullif(g.line, ''))), term) > 0)
                AS found
        GROUP BY found.goal_id
    ), todoed AS (
        SELECT found.todo_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT t.todo_id FROM goals.todos AS t
                     WHERE 'owner' = ANY (holders.list)
                         AND strpos(memory.fold(concat_ws(' ', t.what, nullif(t.why, ''), nullif(t.line, ''),
                             nullif(t.note, ''), nullif(t.answer, ''))), term) > 0) AS found
        GROUP BY found.todo_id
    ), decided AS (
        SELECT found.decision_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT d.decision_id FROM goals.decisions AS d
                     WHERE 'owner' = ANY (holders.list)
                         AND strpos(memory.fold(coalesce(d.sentence, d.data::text)), term) > 0) AS found
        GROUP BY found.decision_id
    ), hits AS (
        SELECT 'msg:' || m.uid AS ref, 'msg' AS kind, coalesce(m.ts, m.observed_at) AS at,
            coalesce(m.grade, 'external') AS grade, m.content AS body, held.terms, m.message_id AS id
        FROM held JOIN talk.messages AS m USING (message_id)
        UNION ALL
        SELECT 'sum:' || s.summary_id, 'sum', s.made_at, s.grade, s.text, summed.terms, s.summary_id
        FROM summed JOIN memory.summaries AS s USING (summary_id)
        UNION ALL
        -- Midnight UTC, whatever the session's time zone: the tool prints the date in UTC.
        SELECT 'line:' || l.line_id, 'line', l.at::timestamp AT TIME ZONE 'UTC', l.grade, l.text, lined.terms,
            l.line_id
        FROM lined JOIN memory.lines AS l USING (line_id)
        UNION ALL
        SELECT 'page:' || p.slug, 'page', p.compiled_at, 'agent', p.title || ' ' || p.compiled_truth, paged.terms,
            p.page_id
        FROM paged JOIN memory.pages AS p USING (slug)
        UNION ALL
        SELECT 'goal:' || g.goal_id, 'goal', g.changed_at, 'agent',
            concat_ws(' ', g.title, g.direction, nullif(g.line, '')), goaled.terms, 0::bigint
        FROM goaled JOIN goals.goals AS g USING (goal_id)
        UNION ALL
        SELECT 'todo:' || t.todo_id, 'todo', t.state_at,
            CASE WHEN t.opened_by = 'person' THEN 'owner' ELSE 'agent' END,
            concat_ws(' ', t.what, nullif(t.why, ''), nullif(t.line, ''), nullif(t.note, ''), nullif(t.answer, '')),
            todoed.terms, 0::bigint
        FROM todoed JOIN goals.todos AS t USING (todo_id)
        UNION ALL
        SELECT 'decision:' || d.decision_id, 'decision', d.at,
            CASE d.origin WHEN 'person' THEN 'owner' WHEN 'agent' THEN 'agent' ELSE d.origin END,
            coalesce(d.sentence, d.data::text), decided.terms, d.decision_id
        FROM decided JOIN goals.decisions AS d USING (decision_id)
    ), lexical AS (
        SELECT hits.ref, hits.kind, hits.at, hits.grade, hits.body,
            row_number() OVER (ORDER BY hits.terms DESC, hits.at DESC, hits.kind COLLATE "C", hits.id DESC,
                                     hits.ref COLLATE "C") AS lex_rank
        FROM hits
        ORDER BY lex_rank
        LIMIT 50
    ), near_1024 AS (
        SELECT e.kind, e.item_id, e.embedding <=> search.query_vector AS distance
        FROM memory.embeddings AS e, holders
        WHERE public.vector_dims(search.query_vector) = 1024 AND e.model = search.model
            AND e.kind IN ('msg', 'sum', 'line', 'page')
            AND e.agent_id IN ('*', public.lina_current_agent())
            AND e.holder = ANY (holders.list)
            -- Before the limit: a replaced or ended line, or one whose source is forgotten, keeps its vector, and must
            -- not take a shown line's place.
            AND (e.kind <> 'line' OR EXISTS (
                SELECT 1 FROM memory.lines AS l
                WHERE l.line_id = e.item_id
                    AND l.holder = ANY (holders.list)
                    AND l.state IN ('current', 'contested')
                    AND NOT EXISTS (SELECT 1 FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id)
                                    WHERE s.line_id = l.line_id AND m.forgotten_at IS NOT NULL)))
        ORDER BY e.embedding <=> search.query_vector
        LIMIT 50
    ), near_2048 AS (
        SELECT e.kind, e.item_id, e.embedding <=> CASE WHEN public.vector_dims(search.query_vector) = 2048 THEN search.query_vector::public.halfvec(2048) END AS distance
        FROM memory.embeddings_2048 AS e, holders
        WHERE public.vector_dims(search.query_vector) = 2048 AND e.model = search.model
            AND e.kind IN ('msg', 'sum', 'line', 'page')
            AND e.agent_id IN ('*', public.lina_current_agent())
            AND e.holder = ANY (holders.list)
            -- Before the limit: a replaced or ended line, or one whose source is forgotten, keeps its vector, and must
            -- not take a shown line's place.
            AND (e.kind <> 'line' OR EXISTS (
                SELECT 1 FROM memory.lines AS l
                WHERE l.line_id = e.item_id
                    AND l.holder = ANY (holders.list)
                    AND l.state IN ('current', 'contested')
                    AND NOT EXISTS (SELECT 1 FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id)
                                    WHERE s.line_id = l.line_id AND m.forgotten_at IS NOT NULL)))
        ORDER BY e.embedding <=> CASE WHEN public.vector_dims(search.query_vector) = 2048 THEN search.query_vector::public.halfvec(2048) END
        LIMIT 50
    ), near AS (
        SELECT * FROM near_1024 UNION ALL SELECT * FROM near_2048
    ), meant AS (
        SELECT 'msg:' || m.uid AS ref, 'msg' AS kind, coalesce(m.ts, m.observed_at) AS at,
            coalesce(m.grade, 'external') AS grade, m.content AS body, near.distance
        FROM near, holders, talk.messages AS m
        WHERE near.kind = 'msg' AND m.message_id = near.item_id
            AND m.role IS DISTINCT FROM 'tool' AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
            AND m.holder = ANY (holders.list)
            AND m.forgotten_at IS NULL
        UNION ALL
        SELECT 'sum:' || s.summary_id, 'sum', s.made_at, s.grade, s.text, near.distance
        FROM near, holders, memory.summaries AS s
        WHERE near.kind = 'sum' AND s.summary_id = near.item_id
            AND s.agent_id = public.lina_current_agent()
            AND s.holder = ANY (holders.list)
        UNION ALL
        SELECT 'line:' || l.line_id, 'line', l.at::timestamp AT TIME ZONE 'UTC', l.grade, l.text, near.distance
        FROM near, holders, memory.lines AS l
        WHERE near.kind = 'line' AND l.line_id = near.item_id
            AND l.agent_id IN ('*', public.lina_current_agent())
            AND l.holder = ANY (holders.list)
        UNION ALL
        SELECT 'page:' || p.slug, 'page', p.compiled_at, 'agent', p.title || ' ' || p.compiled_truth, near.distance
        FROM near, holders, memory.pages AS p
        WHERE near.kind = 'page' AND p.page_id = near.item_id
            AND p.agent_id IN ('*', public.lina_current_agent())
            AND p.holder = ANY (holders.list)
    ), legs AS (
        SELECT lexical.ref, lexical.kind, lexical.at, lexical.grade, lexical.body, lexical.lex_rank AS rank
        FROM lexical
        UNION ALL
        SELECT meant.ref, meant.kind, meant.at, meant.grade, meant.body,
            row_number() OVER (ORDER BY meant.distance, meant.ref COLLATE "C") AS vec_rank
        FROM meant
    ), fused AS (
        SELECT legs.ref, legs.kind, legs.at, legs.grade, legs.body,
            sum(1.0 / (60 + legs.rank))::double precision AS score
        FROM legs
        GROUP BY legs.ref, legs.kind, legs.at, legs.grade, legs.body
    )
    SELECT fused.ref, fused.kind, fused.at, fused.grade, memory.excerpt(fused.body, wanted.terms), fused.score
    FROM fused, wanted
    ORDER BY fused.score DESC, fused.at DESC, fused.kind COLLATE "C", fused.ref COLLATE "C"
    LIMIT least(greatest(n, 1), 50);
END;

CREATE OR REPLACE FUNCTION memory.search_channels(terms text[], by_channel text, by_person text, n integer)
    RETURNS TABLE (ref text, at timestamptz, origin text, excerpt text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    WITH params AS (
        SELECT nullif(btrim(search_channels.by_channel), '') AS ch,
            nullif(btrim(search_channels.by_person), '') AS who,
            coalesce(
                (SELECT array_agg(DISTINCT memory.term(word))
                 FROM unnest(coalesce(search_channels.terms, '{}'::text[])) AS word
                 WHERE memory.term(word) <> ''),
                '{}'::text[]
            ) AS terms
    ),
    allowed AS (
        SELECT 'owner' = ANY (public.lina_current_holders()) AS ok
    ),
    direct_people AS (
        SELECT p.person_id
        FROM params CROSS JOIN allowed CROSS JOIN memory.people AS p
        WHERE allowed.ok AND params.who IS NOT NULL AND NOT p.owner
            AND (
                (params.who ~ '^roster:[1-9][0-9]{0,17}$' AND p.person_id = substr(params.who, 8)::bigint)
                OR memory.fold(p.name) = memory.fold(params.who)
                OR EXISTS (
                    SELECT 1 FROM memory.person_links AS l
                    JOIN memory.channel_accounts AS a USING (account_id)
                    WHERE l.person_id = p.person_id
                        AND (
                            memory.fold(coalesce(a.name, '')) = memory.fold(params.who)
                            OR a.key = params.who
                            OR (strpos(params.who, ':') > 0
                                AND a.channel = split_part(params.who, ':', 1)
                                AND a.key = substr(params.who, strpos(params.who, ':') + 1))
                        )
                )
                OR EXISTS (
                    SELECT 1 FROM memory.pages AS pg
                    WHERE pg.roster_person = p.person_id
                        AND pg.holder = 'owner'
                        AND pg.agent_id IN ('*', public.lina_current_agent())
                        AND (pg.slug = params.who OR memory.fold(pg.title) = memory.fold(params.who))
                )
            )
    ),
    linked_accounts AS (
        SELECT DISTINCT l.account_id
        FROM direct_people AS dp
        JOIN memory.person_links AS l USING (person_id)
    ),
    unlinked_account AS (
        SELECT a.account_id
        FROM params CROSS JOIN allowed CROSS JOIN memory.channel_accounts AS a
        WHERE allowed.ok AND params.who IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM linked_accounts)
            AND params.who !~ '^roster:[1-9][0-9]{0,17}$'
            AND a.read_since IS NULL
            AND NOT EXISTS (SELECT 1 FROM memory.person_links AS l WHERE l.account_id = a.account_id)
            AND (params.ch IS NULL OR memory.fold(a.channel) = memory.fold(params.ch))
            AND (
                (strpos(params.who, ':') > 0
                    AND a.channel = split_part(params.who, ':', 1)
                    AND a.key = substr(params.who, strpos(params.who, ':') + 1))
                OR a.key = params.who
                OR memory.fold(coalesce(a.name, '')) = memory.fold(params.who)
            )
        ORDER BY a.account_id
        LIMIT 1
    ),
    person_accounts AS (
        SELECT account_id FROM linked_accounts
        UNION
        SELECT account_id FROM unlinked_account
    ),
    matched AS (
        SELECT m.message_id, m.ts,
            own.channel || ':' || coalesce(s.name, s.key) || ' in ' || coalesce(r.name, r.key) AS origin,
            m.text, 0::bigint AS terms
        FROM params
        CROSS JOIN allowed
        CROSS JOIN memory.channel_messages AS m
        JOIN memory.channel_rooms AS r USING (room_id)
        JOIN memory.channel_accounts AS own ON own.account_id = r.account_id
        JOIN memory.channel_accounts AS s ON s.account_id = m.sender
        WHERE allowed.ok AND cardinality(params.terms) = 0
            AND (params.ch IS NOT NULL OR params.who IS NOT NULL)
            AND NOT r.left_out
            AND (params.ch IS NULL OR memory.fold(own.channel) = memory.fold(params.ch))
            AND (params.who IS NULL OR m.sender IN (SELECT account_id FROM person_accounts))
        UNION ALL
        SELECT found.message_id, found.ts, found.origin, found.text, count(*) AS terms
        FROM params, allowed, unnest(params.terms) AS term,
            LATERAL (
                SELECT m.message_id, m.ts,
                    own.channel || ':' || coalesce(s.name, s.key) || ' in ' || coalesce(r.name, r.key) AS origin,
                    m.text
                FROM memory.channel_messages AS m
                JOIN memory.channel_rooms AS r USING (room_id)
                JOIN memory.channel_accounts AS own ON own.account_id = r.account_id
                JOIN memory.channel_accounts AS s ON s.account_id = m.sender
                WHERE allowed.ok AND memory.grams(m.text) @> memory.grams(term)
                    AND length(m.text) <= 20000
                    AND (params.ch IS NOT NULL OR params.who IS NOT NULL)
                    AND NOT r.left_out
                    AND (params.ch IS NULL OR memory.fold(own.channel) = memory.fold(params.ch))
                    AND (params.who IS NULL OR m.sender IN (SELECT account_id FROM person_accounts))
                    AND strpos(memory.fold(m.text), term) > 0
                UNION ALL
                SELECT m.message_id, m.ts,
                    own.channel || ':' || coalesce(s.name, s.key) || ' in ' || coalesce(r.name, r.key) AS origin,
                    m.text
                FROM memory.channel_messages AS m
                JOIN memory.channel_rooms AS r USING (room_id)
                JOIN memory.channel_accounts AS own ON own.account_id = r.account_id
                JOIN memory.channel_accounts AS s ON s.account_id = m.sender
                WHERE allowed.ok AND length(m.text) > 20000
                    AND (params.ch IS NOT NULL OR params.who IS NOT NULL)
                    AND NOT r.left_out
                    AND (params.ch IS NULL OR memory.fold(own.channel) = memory.fold(params.ch))
                    AND (params.who IS NULL OR m.sender IN (SELECT account_id FROM person_accounts))
                    AND strpos(memory.fold(m.text), term) > 0
            ) AS found
        GROUP BY found.message_id, found.ts, found.origin, found.text
    )
    SELECT 'chan:' || matched.message_id, matched.ts, matched.origin,
        memory.excerpt(matched.text, params.terms)
    FROM matched CROSS JOIN params
    ORDER BY matched.terms DESC, matched.ts ASC, matched.message_id ASC
    LIMIT least(greatest(search_channels.n, 1), 50);
END;

CREATE OR REPLACE FUNCTION memory.open_channel_message(id bigint, at integer, chars integer)
    RETURNS TABLE (date text, text text, length integer, origin text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT to_char(m.ts AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"'),
        substr(m.text, open_channel_message.at + 1, open_channel_message.chars),
        length(m.text),
        own.channel || ':' || coalesce(s.name, s.key) || ' in ' || coalesce(r.name, r.key)
    FROM memory.channel_messages AS m
    JOIN memory.channel_rooms AS r USING (room_id)
    JOIN memory.channel_accounts AS own ON own.account_id = r.account_id
    JOIN memory.channel_accounts AS s ON s.account_id = m.sender
    WHERE m.message_id = open_channel_message.id
        AND NOT r.left_out
        AND 'owner' = ANY (public.lina_current_holders());
END;

CREATE OR REPLACE FUNCTION memory.line_channel_refs(line bigint) RETURNS text[]
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT coalesce(
        ARRAY(SELECT 'chan:' || s.message_id
              FROM memory.line_channel_sources AS s
              JOIN memory.channel_messages AS m USING (message_id)
              JOIN memory.channel_rooms AS r USING (room_id)
              WHERE s.line_id = line_channel_refs.line
                  AND NOT r.left_out
                  AND 'owner' = ANY (public.lina_current_holders())
                  AND EXISTS (SELECT 1 FROM memory.lines AS l
                              WHERE l.line_id = line_channel_refs.line
                                  AND l.agent_id IN ('*', public.lina_current_agent())
                                  AND l.holder = ANY (public.lina_current_holders()))
              ORDER BY s.message_id),
        '{}'::text[]);
END;

CREATE OR REPLACE FUNCTION memory.add_channel_line_sources(page text, who text, at date, text text, sources bigint[]) RETURNS bigint
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    distinct_sources bigint[];
    found_count integer;
    sender_count integer;
    unlinked_count integer;
    person_count integer;
    res record;
BEGIN
    IF public.lina_current_person() IS DISTINCT FROM 'owner' THEN
        RAISE EXCEPTION 'channel sources are owner-only' USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT array_agg(DISTINCT id ORDER BY id) INTO distinct_sources
    FROM unnest(coalesce(add_channel_line_sources.sources, '{}'::bigint[])) AS id
    WHERE id IS NOT NULL;
    IF distinct_sources IS NULL OR cardinality(distinct_sources) = 0 THEN
        RAISE EXCEPTION 'channel line requires at least one channel message'
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT count(*),
        count(DISTINCT m.sender) FILTER (WHERE s.read_since IS NULL),
        count(DISTINCT m.sender) FILTER (WHERE s.read_since IS NULL AND l.person_id IS NULL),
        count(DISTINCT l.person_id) FILTER (WHERE s.read_since IS NULL AND l.person_id IS NOT NULL)
    INTO found_count, sender_count, unlinked_count, person_count
    FROM memory.channel_messages AS m
    JOIN memory.channel_rooms AS r USING (room_id)
    JOIN memory.channel_accounts AS s ON s.account_id = m.sender
    LEFT JOIN memory.person_links AS l ON l.account_id = m.sender
    WHERE m.message_id = ANY (distinct_sources) AND NOT r.left_out;

    IF found_count <> cardinality(distinct_sources) THEN
        RAISE EXCEPTION 'channel message is not readable'
            USING ERRCODE = 'insufficient_privilege';
    END IF;

    IF sender_count > 1 AND (unlinked_count > 0 OR person_count <> 1) THEN
        RAISE EXCEPTION 'channel sources belong to unlinked accounts'
            USING ERRCODE = 'insufficient_privilege';
    END IF;

    SELECT outcome, line_id INTO res
    FROM memory.write_line(add_channel_line_sources.page, add_channel_line_sources.who, add_channel_line_sources.at,
                           add_channel_line_sources.text, '{}', distinct_sources[1], '{}', 'read', NULL, NULL);
    IF res.outcome = 'added' THEN
        INSERT INTO memory.line_channel_sources (line_id, message_id)
        SELECT res.line_id, id
        FROM unnest(distinct_sources) AS id
        ON CONFLICT DO NOTHING;
        RETURN res.line_id;
    END IF;
    IF res.outcome = 'repeated' AND EXISTS (
        SELECT 1 FROM memory.lines AS l
        WHERE l.line_id = res.line_id
            AND l.agent_id IN ('*', public.lina_current_agent())
            AND l.holder = 'owner'
            AND l.grade = 'external'
    ) THEN
        SELECT count(DISTINCT m.sender) FILTER (WHERE s.read_since IS NULL),
            count(DISTINCT m.sender) FILTER (WHERE s.read_since IS NULL AND l.person_id IS NULL),
            count(DISTINCT l.person_id) FILTER (WHERE s.read_since IS NULL AND l.person_id IS NOT NULL)
        INTO sender_count, unlinked_count, person_count
        FROM (
            SELECT unnest(distinct_sources) AS message_id
            UNION
            SELECT s.message_id FROM memory.line_channel_sources AS s WHERE s.line_id = res.line_id
        ) AS combined
        JOIN memory.channel_messages AS m USING (message_id)
        JOIN memory.channel_rooms AS r USING (room_id)
        JOIN memory.channel_accounts AS s ON s.account_id = m.sender
        LEFT JOIN memory.person_links AS l ON l.account_id = m.sender
        WHERE NOT r.left_out;

        IF sender_count > 1 AND (unlinked_count > 0 OR person_count <> 1) THEN
            RAISE EXCEPTION 'channel sources belong to unlinked accounts'
                USING ERRCODE = 'insufficient_privilege';
        END IF;

        INSERT INTO memory.line_channel_sources (line_id, message_id)
        SELECT res.line_id, id
        FROM unnest(distinct_sources) AS id
        ON CONFLICT DO NOTHING;
    END IF;
    RETURN NULL;
END $$;

CREATE OR REPLACE FUNCTION memory.line_readable(line bigint) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (
        SELECT FROM memory.lines l
        WHERE l.line_id = line_readable.line
          AND l.agent_id IN ('*', public.lina_current_agent())
          AND l.holder = ANY (public.lina_current_holders())
    ) AND NOT EXISTS (
        SELECT FROM memory.line_sources s
        JOIN talk.messages m USING (message_id)
        WHERE s.line_id = line_readable.line AND m.forgotten_at IS NOT NULL
    );
END;

CREATE OR REPLACE FUNCTION memory.span_readable(span bigint) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (
        SELECT FROM memory.spans p
        JOIN memory.sources s USING (source_id)
        WHERE p.span_id = span_readable.span
          AND p.agent_id = public.lina_current_agent()
          AND p.holder = ANY (public.lina_current_holders())
          AND s.holder = ANY (public.lina_current_holders())
    ) AND NOT EXISTS (
        SELECT FROM memory.spans p
        JOIN memory.sources s USING (source_id)
        JOIN talk.messages m USING (message_id)
        WHERE p.span_id = span_readable.span AND m.forgotten_at IS NOT NULL
    );
END;

CREATE OR REPLACE FUNCTION memory.rule_readable(rule uuid, ver integer) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT 'owner' = ANY (public.lina_current_holders())
      AND EXISTS (
        SELECT FROM memory.standing_rules s
        WHERE s.rule_id = rule_readable.rule
          AND s.version = rule_readable.ver
          AND s.kind = 'conduct'
          AND s.scope IN ('all', 'agent')
          AND s.status IN ('active', 'replaced', 'ended')
          AND s.forgotten_at IS NULL
          AND s.holder = 'owner'
          AND (s.agent_id = '*' OR s.agent_id = 'agent:' || public.lina_current_agent())
          AND NOT EXISTS (
              SELECT FROM talk.messages m
              WHERE m.uid = s.source_uid AND m.forgotten_at IS NOT NULL
          )
    );
END;

CREATE OR REPLACE FUNCTION memory.promotion_evidence(line bigint)
RETURNS TABLE(channel boolean, message_id bigint, room text, body text, seen date)
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT false, m.message_id, 'conversation:' || m.conversation_id, coalesce(m.content, ''), s.seen
    FROM memory.line_sources s JOIN talk.messages m USING (message_id)
    WHERE s.line_id = $1 AND m.forgotten_at IS NULL AND m.source = 'messages' AND m.grade = 'external'
        AND m.holder = s.holder
        AND s.holder = ANY (public.lina_current_holders())
        AND (m.scope = 'agents' OR m.agent_id = public.lina_current_agent())
    UNION ALL
    SELECT true, m.message_id, 'channel:' || r.room_id, m.text, m.ts::date
    FROM (
        SELECT s.message_id FROM memory.line_channel_sources s WHERE s.line_id = $1
        UNION
        SELECT e.channel_source FROM memory.line_events e WHERE e.line_id = $1 AND e.kind = 'repeated'
    ) AS src
    JOIN memory.channel_messages m USING (message_id)
    JOIN memory.channel_rooms r USING (room_id)
    WHERE 'owner' = ANY (public.lina_current_holders())
        AND m.live AND NOT r.left_out AND EXISTS (
            SELECT FROM memory.channel_messages mine WHERE mine.room_id = r.room_id AND mine.sender = r.account_id
        )
$$;

CREATE OR REPLACE FUNCTION memory.promotion_sources(line bigint)
RETURNS TABLE(channel boolean, message_id bigint, room text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT e.channel, e.message_id, e.room
    FROM memory.lines l CROSS JOIN LATERAL memory.promotion_evidence(l.line_id) e
    WHERE l.line_id = $1 AND l.grade = 'external'
        AND l.agent_id IN ('*', public.lina_current_agent())
        AND l.holder = ANY (public.lina_current_holders())
$$;

CREATE OR REPLACE FUNCTION memory.confirm_line(line bigint, by bigint, is_channel boolean) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    caller_holder text := public.lina_current_person();
    target_page text;
    candidate_room text;
    candidate_body text;
    owner_message boolean := false;
BEGIN
    SELECT l.page_slug INTO target_page FROM memory.lines l
    WHERE l.line_id = $1 AND l.grade = 'external'
        AND l.agent_id IN ('*', public.lina_current_agent())
        AND l.holder = caller_holder
    FOR UPDATE;
    IF NOT FOUND OR is_channel IS NULL THEN
        RAISE EXCEPTION 'not a readable external line' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF is_channel THEN
        IF caller_holder <> 'owner' THEN
            RAISE EXCEPTION 'channel confirmation is owner-only' USING ERRCODE = 'insufficient_privilege';
        END IF;
        SELECT e.room, e.body INTO candidate_room, candidate_body
        FROM memory.lines l CROSS JOIN LATERAL memory.promotion_evidence(l.line_id) e
        WHERE l.page_slug = target_page AND l.grade = 'external'
            AND l.agent_id IN ('*', public.lina_current_agent())
            AND l.holder = caller_holder
            AND e.channel AND e.message_id = $2 LIMIT 1;
    ELSE
        SELECT 'conversation:' || m.conversation_id, coalesce(m.content, ''), m.grade = 'owner'
        INTO candidate_room, candidate_body, owner_message
        FROM talk.messages m WHERE m.message_id = $2 AND m.forgotten_at IS NULL
            AND m.holder = caller_holder
            AND ((m.agent_id = public.lina_current_agent() AND m.speaker = 'owner' AND m.grade = 'owner')
                OR (m.source = 'messages' AND m.grade = 'external'
                    AND (m.scope = 'agents' OR m.agent_id = public.lina_current_agent())));
    END IF;
    IF NOT FOUND OR (NOT owner_message AND (candidate_room IS NULL OR NOT coalesce((
        SELECT bool_and(s.room <> candidate_room AND
            (NOT (is_channel OR s.channel) OR NOT memory.copied_evidence(candidate_body, s.body)))
        FROM memory.promotion_evidence($1) s
    ), false))) THEN
        RAISE EXCEPTION 'message does not confirm the line' USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE memory.lines SET confirmed_by = CASE WHEN NOT is_channel THEN $2 END,
        confirmed_by_channel = CASE WHEN is_channel THEN $2 END WHERE line_id = $1 AND NOT confirmed;
    IF FOUND THEN
        INSERT INTO memory.line_events (line_id, kind, sources, channel_source)
        VALUES ($1, 'confirmed', CASE WHEN is_channel THEN '{}'::bigint[] ELSE ARRAY[$2] END, CASE WHEN is_channel THEN $2 END);
    END IF;
END $$;

CREATE OR REPLACE FUNCTION memory.confirm_repeated() RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH sources AS MATERIALIZED (
        SELECT l.line_id, e.*, first_value(e.room) OVER (
            PARTITION BY l.line_id ORDER BY e.seen, e.channel, e.message_id
        ) AS first_room
        FROM memory.lines l CROSS JOIN LATERAL memory.promotion_evidence(l.line_id) e
        WHERE l.grade = 'external' AND NOT l.confirmed
            AND l.agent_id IN ('*', public.lina_current_agent())
            AND l.holder = public.lina_current_person()
    ), candidates AS (
        SELECT DISTINCT ON (s.line_id) s.line_id, s.channel, s.message_id
        FROM sources s WHERE s.room <> s.first_room AND NOT EXISTS (
            SELECT FROM sources other WHERE other.line_id = s.line_id
                AND (other.channel, other.message_id) <> (s.channel, s.message_id)
                AND memory.copied_evidence(s.body, other.body)
        ) ORDER BY s.line_id, s.seen DESC, s.channel DESC, s.message_id DESC
    ), changed AS (
        UPDATE memory.lines l SET confirmed_by = CASE WHEN NOT c.channel THEN c.message_id END,
            confirmed_by_channel = CASE WHEN c.channel THEN c.message_id END
        FROM candidates c WHERE l.line_id = c.line_id AND NOT l.confirmed
        RETURNING l.line_id, l.confirmed_by, l.confirmed_by_channel
    )
    INSERT INTO memory.line_events (line_id, kind, sources, channel_source)
    SELECT line_id, 'confirmed', CASE WHEN confirmed_by IS NULL THEN '{}'::bigint[] ELSE ARRAY[confirmed_by] END,
        confirmed_by_channel FROM changed
$$;

CREATE OR REPLACE FUNCTION memory.line_trust_evidence(ids bigint[])
 RETURNS TABLE(
    line_id bigint,
    grade text,
    at date,
    standing text,
    published_on date,
    independent_sources bigint
 )
 LANGUAGE sql
 STABLE
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
BEGIN ATOMIC
    SELECT l.line_id,
        l.grade,
        l.at,
        (
            SELECT s.standing
            FROM memory.line_sources AS ls
            JOIN memory.spans AS sp ON sp.span_id = ls.span_id
            JOIN memory.sources AS s ON s.source_id = sp.source_id
            JOIN talk.messages AS m ON m.message_id = ls.message_id
            WHERE ls.line_id = l.line_id
                AND m.forgotten_at IS NULL
                AND m.holder = l.holder
                AND s.holder = l.holder
                AND s.standing IS NOT NULL
            ORDER BY CASE s.standing
                WHEN 'official' THEN 4
                WHEN 'first_hand' THEN 3
                WHEN 'secondary' THEN 2
                WHEN 'anonymous' THEN 1
                ELSE 0
            END DESC
            LIMIT 1
        ) AS standing,
        (
            SELECT max(s.published_on)
            FROM memory.line_sources AS ls
            JOIN memory.spans AS sp ON sp.span_id = ls.span_id
            JOIN memory.sources AS s ON s.source_id = sp.source_id
            JOIN talk.messages AS m ON m.message_id = ls.message_id
            WHERE ls.line_id = l.line_id
                AND m.forgotten_at IS NULL
                AND m.holder = l.holder
                AND s.holder = l.holder
        ) AS published_on,
        (
            SELECT count(DISTINCT src_key)::bigint
            FROM (
                SELECT CASE
                    WHEN ls.span_id IS NOT NULL THEN 'source:' || coalesce(s.origin, ls.span_id::text)
                    ELSE coalesce('conversation:' || m.conversation_id, 'msg:' || m.message_id::text)
                END AS src_key
                FROM memory.line_sources AS ls
                JOIN talk.messages AS m ON m.message_id = ls.message_id
                LEFT JOIN memory.spans AS sp ON sp.span_id = ls.span_id
                LEFT JOIN memory.sources AS s ON s.source_id = sp.source_id
                WHERE ls.line_id = l.line_id
                    AND m.forgotten_at IS NULL
                    AND m.holder = l.holder
                UNION
                SELECT 'channel:' || r.room_id::text AS src_key
                FROM (
                    SELECT cs.message_id
                    FROM memory.line_channel_sources AS cs
                    WHERE cs.line_id = l.line_id
                    UNION
                    SELECT e.channel_source AS message_id
                    FROM memory.line_events AS e
                    WHERE e.line_id = l.line_id
                        AND e.kind = 'repeated'
                        AND e.channel_source IS NOT NULL
                ) AS ch
                JOIN memory.channel_messages AS cm ON cm.message_id = ch.message_id
                JOIN memory.channel_rooms AS r ON r.room_id = cm.room_id
                WHERE 'owner' = ANY (public.lina_current_holders())
                    AND cm.live
                    AND NOT r.left_out
            ) AS distinct_sources
        ) AS independent_sources
    FROM memory.lines AS l
    WHERE l.line_id = ANY(ids)
        AND l.state IN ('current', 'contested')
        AND l.agent_id IN ('*', public.lina_current_agent())
        AND l.holder = ANY (public.lina_current_holders());
END;

CREATE OR REPLACE FUNCTION memory.record_standing_rule(p_rule_id uuid, p_source_uid text, p_kind text, p_scope text, p_agent_id text, p_place_ref text, p_statement text, p_status text DEFAULT 'active'::text, p_cites text[] DEFAULT '{}'::text[], p_filter_match jsonb DEFAULT NULL::jsonb)
 RETURNS integer
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    caller text := public.lina_current_agent();
    recorder text := 'agent:' || caller;
    source_date timestamptz;
    prior memory.standing_rules%ROWTYPE;
    next_version integer;
BEGIN
    IF public.lina_current_person() IS DISTINCT FROM 'owner' THEN
        RAISE EXCEPTION 'standing rules are owner-only' USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT coalesce(m.ts, m.observed_at) INTO source_date FROM talk.messages m
        WHERE m.uid = p_source_uid AND m.source = 'agent' AND m.role = 'user'
          AND m.agent_id = caller AND m.holder = 'owner' AND nullif(m.session_id, '') IS NOT NULL
          AND m.speaker = 'owner' AND m.grade = 'owner' AND m.forgotten_at IS NULL FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'standing rule needs an owner turn from a session of the recording agent'
            USING ERRCODE = 'check_violation';
    END IF;
    IF EXISTS (SELECT FROM unnest(p_cites) AS c(uid) WHERE NOT EXISTS (
        SELECT FROM talk.messages m WHERE m.uid = c.uid AND m.agent_id = caller AND m.holder = 'owner'
            AND m.forgotten_at IS NULL AND m.grade <> 'external')) THEN
        RAISE EXCEPTION 'standing rule citation is unavailable or external' USING ERRCODE = 'check_violation';
    END IF;

    -- A row lock alone cannot serialize two first versions, when there is no row yet.
    PERFORM pg_advisory_xact_lock(hashtextextended(p_rule_id::text, 0));
    SELECT * INTO prior FROM memory.standing_rules WHERE rule_id = p_rule_id ORDER BY version DESC LIMIT 1;
    -- The target controls visibility, but the agent that recorded the latest version can also revise it.
    IF FOUND AND prior.agent_id NOT IN ('*', recorder) AND prior.recorded_by <> recorder THEN
        RAISE EXCEPTION 'standing rule unavailable' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_status NOT IN ('active', 'ended') OR prior.status = 'forgotten'
       OR (p_status = 'ended' AND prior.status IS DISTINCT FROM 'active') THEN
        RAISE EXCEPTION 'invalid standing rule transition' USING ERRCODE = 'check_violation';
    END IF;
    next_version := coalesce(prior.version, 0) + 1;
    UPDATE memory.standing_rules SET status = 'replaced', replaced_by = next_version, replaced_at = source_date
        WHERE rule_id = p_rule_id AND status = 'active';
    INSERT INTO memory.standing_rules (rule_id, version, kind, scope, agent_id, holder, place_ref, statement,
                                        source_uid, cites, said_at, recorded_by, status, filter_match, filtered_count)
    VALUES (p_rule_id, next_version, p_kind, p_scope, p_agent_id, 'owner', p_place_ref, p_statement, p_source_uid,
            p_cites, source_date, recorder, p_status, p_filter_match, CASE WHEN p_kind = 'filter' THEN 0 END);
    RETURN next_version;
END $function$;

CREATE OR REPLACE FUNCTION memory.index(head text, pages jsonb)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    IF public.lina_current_person() IS DISTINCT FROM 'owner' THEN
        RAISE EXCEPTION 'brain index is owner-only' USING ERRCODE = 'insufficient_privilege';
    END IF;
    DELETE FROM memory.pages AS p
    WHERE p.path IS NOT NULL
        AND p.holder = 'owner'
        AND NOT EXISTS (
            SELECT 1 FROM jsonb_array_elements(index.pages) AS f
            WHERE normalize(f->>'slug', NFC) = p.slug
                AND NOT EXISTS (
                    SELECT 1 FROM memory.forgotten AS fg
                    WHERE fg.kind IN ('page', 'page_history')
                        AND (fg.target_key = normalize(f->>'path', NFC)
                             OR fg.target_key = normalize(f->>'slug', NFC))
                        AND (fg.kind = 'page_history'
                             OR fg.content_sha256 IS NULL
                             OR fg.content_sha256 = f->>'sha256')
                )
        );

    WITH raw_files AS (
        SELECT normalize(f.slug, NFC) AS slug, normalize(f.path, NFC) AS path, f.type,
            normalize(f.title, NFC) AS title, f.compiled, f.sha256,
            nullif(btrim(normalize(f.person, NFC)), '') AS person
        FROM jsonb_to_recordset(index.pages)
            AS f(slug text, path text, type text, title text, compiled text, sha256 text, person text)
    ), files AS (
        SELECT rf.* FROM raw_files AS rf
        WHERE NOT EXISTS (
            SELECT 1 FROM memory.forgotten AS fg
            WHERE fg.kind IN ('page', 'page_history')
                AND (fg.target_key = rf.path OR fg.target_key = rf.slug)
                AND (fg.kind = 'page_history'
                     OR fg.content_sha256 IS NULL
                     OR fg.content_sha256 = rf.sha256)
        )
    ), changed AS (
        UPDATE memory.pages AS p
        SET path = files.path, title = files.title, compiled_truth = files.compiled, content_sha256 = files.sha256,
            type = coalesce(files.type, p.type), marked_person = files.person,
            compiled_at = CASE WHEN p.content_sha256 IS DISTINCT FROM files.sha256 THEN now() ELSE p.compiled_at END
        FROM files
        WHERE p.slug = files.slug AND p.holder = 'owner'
            AND (p.content_sha256, p.path, p.title, p.marked_person)
                IS DISTINCT FROM (files.sha256, files.path, files.title, files.person)
    )
    INSERT INTO memory.pages (slug, holder, path, type, title, compiled_truth, content_sha256, marked_person)
    SELECT files.slug, 'owner', files.path, coalesce(files.type, 'concept'), files.title, files.compiled, files.sha256,
        files.person
    FROM files
    WHERE NOT EXISTS (SELECT 1 FROM memory.pages AS p WHERE p.slug = files.slug);

    WITH allowed_pages AS (
        SELECT normalize(e.page->>'slug', NFC) AS slug,
            normalize(e.page->>'path', NFC) AS path,
            e.page->>'sha256' AS sha256,
            e.page->'lines' AS lines, e.n
        FROM jsonb_array_elements(index.pages) WITH ORDINALITY AS e(page, n)
        WHERE NOT EXISTS (
            SELECT 1 FROM memory.forgotten AS fg
            WHERE fg.kind IN ('page', 'page_history')
                AND (fg.target_key = normalize(e.page->>'path', NFC)
                     OR fg.target_key = normalize(e.page->>'slug', NFC))
                AND (fg.kind = 'page_history'
                     OR fg.content_sha256 IS NULL
                     OR fg.content_sha256 = e.page->>'sha256')
        )
    ), wanted AS (
        SELECT DISTINCT ON (f.slug, l.line->>'text') f.slug, l.line->>'text' AS text,
            (l.line->>'at')::date AS at, l.line->>'grade' AS grade, f.n, l.n AS m
        FROM allowed_pages AS f,
            jsonb_array_elements(f.lines) WITH ORDINALITY AS l(line, n)
        WHERE NOT EXISTS (
            SELECT 1 FROM memory.forgotten AS fg
            WHERE fg.kind = 'line'
                AND fg.source_message_id IS NULL
                AND fg.page_slug = f.slug
                AND fg.content_sha256 = encode(sha256(convert_to(memory.fold(l.line->>'text'), 'UTF8')), 'hex')
        )
        AND NOT (
            l.line->>'ref' LIKE 'msg:%'
            AND (
                EXISTS (
                    SELECT 1 FROM talk.messages AS m
                    WHERE m.uid = substr(l.line->>'ref', 5) AND m.holder = 'owner' AND m.forgotten_at IS NOT NULL
                )
                OR EXISTS (
                    SELECT 1 FROM memory.forgotten AS fg
                    WHERE fg.kind = 'msg' AND fg.target_key = substr(l.line->>'ref', 5)
                )
                OR EXISTS (
                    SELECT 1 FROM talk.messages AS m
                    JOIN memory.forgotten AS fg
                        ON fg.kind = 'line'
                        AND fg.source_message_id = m.message_id
                        AND fg.content_sha256 = encode(sha256(convert_to(memory.fold(l.line->>'text'), 'UTF8')), 'hex')
                    WHERE m.uid = substr(l.line->>'ref', 5) AND m.holder = 'owner'
                )
            )
        )
        ORDER BY f.slug, l.line->>'text', l.n
    ), left_file AS (
        DELETE FROM memory.lines AS b
        WHERE b.in_file AND b.holder = 'owner'
            AND NOT EXISTS (SELECT 1 FROM wanted WHERE wanted.slug = b.page_slug AND wanted.text = b.text)
    ), stayed AS (
        UPDATE memory.lines AS b SET at = coalesce(wanted.at, b.at), grade = wanted.grade
        FROM wanted
        WHERE b.page_slug = wanted.slug AND b.in_file AND b.holder = 'owner' AND b.text = wanted.text
            AND (b.at, b.grade) IS DISTINCT FROM (coalesce(wanted.at, b.at), wanted.grade)
    )
    INSERT INTO memory.lines (page_slug, holder, at, grade, text, in_file)
    SELECT wanted.slug, 'owner', coalesce(wanted.at, current_date), wanted.grade, wanted.text, true
    FROM wanted
    WHERE NOT EXISTS (SELECT 1 FROM memory.lines AS b
                      WHERE b.page_slug = wanted.slug AND b.in_file AND b.holder = 'owner' AND b.text = wanted.text)
    ORDER BY wanted.n, wanted.m;

    INSERT INTO memory.line_sources (line_id, message_id, holder)
    SELECT DISTINCT b.line_id, m.message_id, 'owner'
    FROM jsonb_array_elements(index.pages) AS f
    CROSS JOIN jsonb_array_elements(f->'lines') AS l
    JOIN talk.messages AS m ON m.uid = substr(l->>'ref', 5) AND m.holder = 'owner' AND m.forgotten_at IS NULL
    JOIN memory.lines AS b ON b.page_slug = normalize(f->>'slug', NFC) AND b.in_file AND b.holder = 'owner' AND b.text = l->>'text'
    WHERE l->>'ref' LIKE 'msg:%'
    ON CONFLICT DO NOTHING;

    INSERT INTO memory.refine_marks (refiner, subject, mark) VALUES ('index', '*', index.head)
    ON CONFLICT (refiner, subject) DO UPDATE SET mark = excluded.mark;
END $function$;

CREATE OR REPLACE FUNCTION memory.refinement_can_compile(page bigint) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT FROM memory.pages p
        WHERE p.page_id = $1 AND p.agent_id = '*' AND p.holder = 'owner' AND p.path IS NULL
          AND NOT EXISTS (SELECT FROM memory.pages f
                          WHERE f.path IS NOT NULL AND f.holder = 'owner' AND f.marked_person = p.person))
$$;

CREATE OR REPLACE FUNCTION memory.shared_line_forgotten(line bigint) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT FROM memory.lines l JOIN memory.line_sources s USING (line_id)
        JOIN talk.messages m USING (message_id)
        WHERE l.line_id = $1 AND l.agent_id = '*' AND l.holder = 'owner' AND m.forgotten_at IS NOT NULL)
$$;

CREATE OR REPLACE FUNCTION memory.milestone_for(page_id bigint, deliverable text, kind text, occurrence int, make boolean)
RETURNS uuid LANGUAGE plpgsql STRICT SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    scope text;
    page_holder text;
BEGIN
    SELECT p.agent_id, p.holder INTO scope, page_holder FROM memory.pages p
        WHERE p.page_id = $1 AND p.type = 'project'
          AND p.agent_id IN ('*', public.lina_current_agent())
          AND ((make AND p.holder = public.lina_current_person())
               OR (NOT make AND p.holder = ANY (public.lina_current_holders())))
        FOR KEY SHARE;
    IF NOT FOUND THEN RETURN NULL; END IF;
    IF make THEN
        INSERT INTO memory.milestones(agent_id, holder, project_page_id, deliverable, kind, occurrence)
            VALUES (scope, page_holder, $1, $2, $3, $4) ON CONFLICT DO NOTHING;
    END IF;
    RETURN (SELECT m.milestone_id FROM memory.milestones m WHERE m.agent_id = scope AND m.holder = page_holder
        AND m.project_page_id = $1 AND m.deliverable = $2 AND m.kind = $3 AND m.occurrence = $4);
END $$;

CREATE OR REPLACE FUNCTION memory.milestone_candidates(page_slug text, wanted_deliverable text, wanted_kind text)
RETURNS TABLE(milestone_id uuid, deliverable text, kind text, occurrence int)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT m.milestone_id, m.deliverable, m.kind, m.occurrence
    FROM memory.milestones m JOIN memory.pages p
      ON p.page_id = m.project_page_id AND p.agent_id = m.agent_id AND p.holder = m.holder
    WHERE p.slug = $1
        AND p.agent_id IN ('*', public.lina_current_agent())
        AND p.holder = ANY (public.lina_current_holders())
        AND ($2 IS NULL OR m.deliverable = $2) AND ($3 IS NULL OR m.kind = $3)
    ORDER BY m.deliverable, m.kind, m.occurrence
$$;

CREATE OR REPLACE FUNCTION memory.correct_milestone(milestone uuid, due_at timestamptz, due_date date, zone text,
    line_id bigint, origin_key text, source_key text)
RETURNS TABLE(seq bigint, claim uuid, replayed boolean)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    caller_holder text := public.lina_current_person();
    scope text;
    prior uuid;
    since timestamptz;
    boundary timestamptz;
BEGIN
    SELECT p.agent_id INTO scope FROM memory.pages p JOIN memory.milestones m
        ON m.project_page_id = p.page_id AND m.agent_id = p.agent_id AND m.holder = p.holder
        WHERE m.milestone_id = $1
          AND p.agent_id IN ('*', public.lina_current_agent())
          AND p.holder = caller_holder
        FOR KEY SHARE OF p;
    PERFORM 1 FROM memory.lines l
        WHERE l.line_id = $5 AND l.agent_id = scope AND l.holder = caller_holder FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'milestone or evidence outside scope' USING ERRCODE = 'insufficient_privilege';
    END IF;

    PERFORM 1 FROM memory.milestones m WHERE m.milestone_id = $1 FOR NO KEY UPDATE;
    SELECT c.claim_id INTO claim FROM memory.claims c
        WHERE c.milestone_id = $1 AND c.source_key = $7 FOR SHARE;
    replayed := FOUND;
    IF replayed THEN RETURN NEXT; RETURN; END IF;

    SELECT c.claim_id, c.recorded_at INTO prior, since FROM memory.claims c
        WHERE c.milestone_id = $1 AND c.replaced_at IS NULL FOR UPDATE;
    boundary := greatest(clock_timestamp(), since + interval '1 microsecond');
    UPDATE memory.claims SET replaced_at = boundary WHERE claim_id = prior;
    INSERT INTO memory.claims(agent_id, holder, milestone_id, due_at, due_date, zone, source_key, recorded_at)
        VALUES (scope, caller_holder, $1, $2, $3, $4, $7, boundary) RETURNING claim_id INTO claim;
    UPDATE memory.claims SET replaced_by = claim WHERE claim_id = prior;
    INSERT INTO memory.claim_evidence(claim_id, line_id, agent_id, holder, origin_key)
        VALUES (claim, $5, scope, caller_holder, $6);
    RETURN NEXT;
END $$;

CREATE OR REPLACE FUNCTION memory.support_claim(claim uuid, line_id bigint, origin_key text)
RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    caller_holder text := public.lina_current_person();
    scope text;
BEGIN
    SELECT l.agent_id INTO scope FROM memory.lines l
        WHERE l.line_id = $2
          AND l.agent_id IN ('*', public.lina_current_agent())
          AND l.holder = caller_holder
        FOR SHARE;
    PERFORM 1 FROM memory.claims c
        WHERE c.claim_id = $1 AND c.agent_id = scope AND c.holder = caller_holder AND c.replaced_at IS NULL
        FOR SHARE;
    IF NOT FOUND THEN RETURN false; END IF;
    INSERT INTO memory.claim_evidence(claim_id, line_id, agent_id, holder, origin_key)
        VALUES ($1, $2, scope, caller_holder, $3) ON CONFLICT DO NOTHING;
    RETURN FOUND;
END $$;

CREATE OR REPLACE FUNCTION memory.milestone_due(milestone uuid, known_at timestamptz)
RETURNS TABLE(claim_id uuid, due_at timestamptz, due_date date, zone text, state text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT c.claim_id, c.due_at, c.due_date, c.zone, c.state
    FROM memory.claims c
    WHERE c.milestone_id = $1
        AND c.agent_id IN ('*', public.lina_current_agent())
        AND c.holder = ANY (public.lina_current_holders())
        AND c.recorded_at <= $2 AND (c.replaced_at IS NULL OR c.replaced_at > $2)
$$;

CREATE OR REPLACE FUNCTION memory.current_milestone(milestone uuid)
RETURNS TABLE(claim_id uuid, due_at timestamptz, due_date date, zone text, state text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM 1 FROM memory.milestones m WHERE m.milestone_id = $1
        AND m.agent_id IN ('*', public.lina_current_agent())
        AND m.holder = ANY (public.lina_current_holders())
        FOR SHARE;
    RETURN QUERY SELECT c.claim_id, c.due_at, c.due_date, c.zone, c.state
        FROM memory.claims c WHERE c.milestone_id = $1 AND c.replaced_at IS NULL
        AND c.agent_id IN ('*', public.lina_current_agent())
        AND c.holder = ANY (public.lina_current_holders())
        FOR SHARE;
END $$;
