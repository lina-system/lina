-- Keep only references and digests here. Source text and its access rules stay with the original rows.
-- Rollback: remove the baseline and tracking triggers, capture_refinement_baseline, track_refinement,
-- accept_refinement, prepare_refinement, refinement_can_compile, shared_line_forgotten,
-- refinement_versions and refinement_heads.
-- Existing pages need no conversion.
CREATE TABLE memory.refinement_heads (
    page_id bigint PRIMARY KEY REFERENCES memory.pages(page_id) ON DELETE CASCADE,
    tracked bigint[] NOT NULL DEFAULT '{}',
    compiled boolean NOT NULL DEFAULT false,
    initial_summary text NOT NULL DEFAULT '',
    initial_lines bigint[] NOT NULL DEFAULT '{}',
    initial_contested_left bigint[] NOT NULL DEFAULT '{}',
    initial_contested_right bigint[] NOT NULL DEFAULT '{}',
    generation bigint NOT NULL DEFAULT 1,
    saved bigint NOT NULL DEFAULT 0,
    digest text
);
CREATE TABLE memory.refinement_versions (
    page_id bigint NOT NULL,
    revision bigint NOT NULL,
    digest text NOT NULL,
    lines bigint[] NOT NULL,
    contested_left bigint[] NOT NULL DEFAULT '{}',
    contested_right bigint[] NOT NULL DEFAULT '{}',
    hidden bigint[] NOT NULL DEFAULT '{}',
    compiled boolean NOT NULL DEFAULT false,
    summary_chars integer NOT NULL,
    PRIMARY KEY (page_id, digest)
);
REVOKE ALL ON memory.refinement_heads, memory.refinement_versions FROM lina_app;
GRANT SELECT ON memory.refinement_heads, memory.refinement_versions TO lina_app;

CREATE FUNCTION memory.refinement_can_compile(page bigint) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT FROM memory.pages p
        WHERE p.page_id = $1 AND p.agent_id = '*' AND p.path IS NULL
          AND NOT EXISTS (SELECT FROM memory.pages f WHERE f.path IS NOT NULL AND f.marked_person = p.person))
$$;

-- Row security hides an agent's messages from the shared caller, so only a definer sees that a source was forgotten.
CREATE FUNCTION memory.shared_line_forgotten(line bigint) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT FROM memory.lines l JOIN memory.line_sources s USING (line_id)
        JOIN talk.messages m USING (message_id)
        WHERE l.line_id = $1 AND l.agent_id = '*' AND m.forgotten_at IS NOT NULL)
$$;

CREATE FUNCTION memory.capture_refinement_baseline() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    target_page bigint;
    page_key text;
    page_summary text;
    init_lines bigint[];
    init_left bigint[];
    init_right bigint[];
BEGIN
    IF TG_TABLE_NAME = 'pages' THEN
        target_page := NEW.page_id;
        page_key := NEW.slug;
        page_summary := OLD.compiled_truth;
    ELSE
        IF TG_OP = 'INSERT' THEN
            page_key := NEW.page_slug;
        ELSE
            page_key := OLD.page_slug;
        END IF;
        SELECT p.page_id, p.compiled_truth INTO target_page, page_summary
        FROM memory.pages p WHERE p.slug = page_key AND p.agent_id = '*' FOR UPDATE;
        IF NOT FOUND THEN
            IF TG_OP = 'DELETE' THEN RETURN OLD; ELSE RETURN NEW; END IF;
        END IF;
    END IF;
    IF EXISTS (SELECT FROM memory.refinement_heads WHERE page_id = target_page) THEN
        IF TG_OP = 'DELETE' THEN RETURN OLD; ELSE RETURN NEW; END IF;
    END IF;
    SELECT coalesce(array_agg(l.line_id ORDER BY l.line_id), '{}') INTO init_lines
    FROM memory.lines l
    WHERE l.page_slug = page_key AND l.agent_id = '*' AND NOT l.in_file AND l.grade <> 'owner'
        AND l.state = 'current' AND (l.grade <> 'external' OR l.confirmed);
    SELECT coalesce(array_agg(a.line_id ORDER BY a.line_id), '{}'),
        coalesce(array_agg(b.line_id ORDER BY a.line_id), '{}')
    INTO init_left, init_right
    FROM memory.lines a
    JOIN memory.lines b ON b.line_id = a.contested_with
    WHERE a.page_slug = page_key AND b.page_slug = page_key
        AND a.state = 'contested' AND b.state = 'contested'
        AND a.contested_with = b.line_id AND b.contested_with = a.line_id
        AND a.line_id < b.line_id
        AND ((a.agent_id = '*' AND NOT a.in_file AND a.grade <> 'owner')
            OR (b.agent_id = '*' AND NOT b.in_file AND b.grade <> 'owner'));
    INSERT INTO memory.refinement_heads (
        page_id, initial_summary, initial_lines, initial_contested_left, initial_contested_right, generation, saved
    )
    VALUES (target_page, page_summary, init_lines, init_left, init_right, 0, 0)
    ON CONFLICT (page_id) DO NOTHING;
    IF TG_OP = 'DELETE' THEN RETURN OLD; ELSE RETURN NEW; END IF;
END $$;

CREATE FUNCTION memory.track_refinement() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    target_page bigint;
    newly_confirmed boolean := false;
BEGIN
    IF TG_TABLE_NAME = 'pages' THEN
        INSERT INTO memory.refinement_heads AS h (page_id, compiled, initial_summary)
        VALUES (NEW.page_id, true, OLD.compiled_truth)
        ON CONFLICT (page_id) DO UPDATE SET
            compiled = true,
            initial_summary = CASE WHEN h.compiled THEN h.initial_summary ELSE OLD.compiled_truth END,
            generation = h.generation + 1;
    ELSIF TG_OP = 'INSERT' THEN
        SELECT p.page_id INTO target_page FROM memory.pages p
        WHERE p.slug = NEW.page_slug AND p.agent_id = '*' FOR UPDATE;
        IF FOUND THEN
            INSERT INTO memory.refinement_heads AS h (page_id, tracked)
            VALUES (target_page, ARRAY[NEW.line_id])
            ON CONFLICT (page_id) DO UPDATE SET tracked = h.tracked || excluded.tracked, generation = h.generation + 1;
        END IF;
    ELSE
        IF TG_OP = 'UPDATE' THEN
            newly_confirmed := NEW.grade <> 'owner' AND NEW.state IN ('current', 'contested')
                AND OLD.grade = 'external' AND NOT OLD.confirmed
                AND (NEW.grade <> 'external' OR NEW.confirmed);
        END IF;
        SELECT p.page_id INTO target_page FROM memory.pages p
        WHERE p.slug = OLD.page_slug AND p.agent_id = '*' FOR UPDATE;
        IF FOUND THEN
            UPDATE memory.refinement_heads h SET generation = h.generation + 1,
                tracked = CASE
                    WHEN TG_OP = 'DELETE' THEN array_remove(h.tracked, OLD.line_id)
                    WHEN newly_confirmed AND NOT OLD.line_id = ANY(h.tracked) THEN h.tracked || OLD.line_id
                    ELSE h.tracked
                END
            WHERE h.page_id = target_page
                AND (OLD.line_id = ANY(h.tracked)
                    OR OLD.line_id = ANY(h.initial_lines)
                    OR OLD.line_id = ANY(h.initial_contested_left)
                    OR OLD.line_id = ANY(h.initial_contested_right)
                    OR newly_confirmed);
            IF FOUND AND (TG_OP = 'DELETE' OR (OLD.grade = 'external' AND OLD.confirmed AND NOT NEW.confirmed)) THEN
                PERFORM memory.stale_compiled(OLD.page_slug);
            END IF;
        END IF;
    END IF;
    RETURN NULL;
END $$;
CREATE TRIGGER capture_new_refinement_baseline BEFORE INSERT ON memory.lines FOR EACH ROW
    WHEN (NEW.agent_id = '*' AND NOT NEW.in_file AND NEW.grade <> 'owner' AND NEW.page_slug IS NOT NULL)
    EXECUTE FUNCTION memory.capture_refinement_baseline();
CREATE TRIGGER capture_changed_refinement_baseline BEFORE DELETE OR UPDATE OF state, grade, confirmed_by, confirmed_by_channel ON memory.lines
    FOR EACH ROW WHEN (OLD.agent_id = '*' AND NOT OLD.in_file AND OLD.page_slug IS NOT NULL)
    EXECUTE FUNCTION memory.capture_refinement_baseline();
CREATE TRIGGER capture_compilation_baseline BEFORE UPDATE OF compiled_truth ON memory.pages FOR EACH ROW
    WHEN (NEW.agent_id = '*' AND NEW.path IS NULL AND OLD.compiled_truth IS DISTINCT FROM NEW.compiled_truth)
    EXECUTE FUNCTION memory.capture_refinement_baseline();
CREATE TRIGGER track_new_refinement AFTER INSERT ON memory.lines FOR EACH ROW
    WHEN (NEW.agent_id = '*' AND NOT NEW.in_file AND NEW.grade <> 'owner' AND NEW.page_slug IS NOT NULL)
    EXECUTE FUNCTION memory.track_refinement();
CREATE TRIGGER track_changed_refinement AFTER DELETE OR UPDATE OF state, grade, confirmed_by, confirmed_by_channel ON memory.lines
    FOR EACH ROW WHEN (OLD.agent_id = '*' AND NOT OLD.in_file AND OLD.page_slug IS NOT NULL)
    EXECUTE FUNCTION memory.track_refinement();
CREATE TRIGGER track_compilation AFTER UPDATE OF compiled_truth ON memory.pages FOR EACH ROW
    WHEN (NEW.agent_id = '*' AND NEW.path IS NULL AND OLD.compiled_truth IS DISTINCT FROM NEW.compiled_truth)
    EXECUTE FUNCTION memory.track_refinement();

CREATE FUNCTION memory.prepare_refinement(page bigint, version text, ids bigint[], chars integer, revision bigint)
    RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    INSERT INTO memory.refinement_versions (
        page_id, revision, digest, lines, contested_left, contested_right, hidden, compiled, summary_chars
    )
    SELECT page, revision, version, ids, coalesce(c.lefts, '{}'), coalesce(c.rights, '{}'),
        coalesce(hd.hidden_ids, '{}'), h.compiled, chars
    FROM memory.refinement_heads h
    JOIN memory.pages p ON p.page_id = h.page_id AND p.agent_id = '*'
    LEFT JOIN LATERAL (
        SELECT array_agg(a.line_id ORDER BY a.line_id) AS lefts,
            array_agg(b.line_id ORDER BY a.line_id) AS rights
        FROM memory.lines a
        JOIN memory.lines b ON b.line_id = a.contested_with
        WHERE a.page_slug = p.slug AND b.page_slug = p.slug
            AND a.state = 'contested' AND b.state = 'contested'
            AND a.contested_with = b.line_id AND b.contested_with = a.line_id
            AND a.line_id < b.line_id
            AND ((a.agent_id = '*' AND NOT a.in_file AND a.grade <> 'owner')
                OR (b.agent_id = '*' AND NOT b.in_file AND b.grade <> 'owner'))
    ) c ON true
    LEFT JOIN LATERAL (
        SELECT array_agg(l.line_id ORDER BY l.line_id) AS hidden_ids
        FROM memory.lines l
        WHERE l.page_slug = p.slug AND l.agent_id = '*' AND NOT l.in_file AND l.grade <> 'owner'
            AND l.line_id = ANY(h.initial_lines || h.initial_contested_left || h.initial_contested_right)
            AND l.state IN ('replaced', 'ended')
            AND NOT memory.shared_line_forgotten(l.line_id)
    ) hd ON true
    WHERE h.page_id = page AND h.generation = revision AND ids <@ h.tracked
        AND (chars = 0 OR memory.refinement_can_compile(page))
        AND NOT EXISTS (SELECT FROM memory.lines l WHERE l.line_id = ANY(ids)
                        AND (l.in_file OR l.grade = 'owner' OR (l.grade = 'external' AND NOT l.confirmed)))
        AND NOT EXISTS (SELECT FROM unnest(ids) AS id WHERE memory.shared_line_forgotten(id))
    ON CONFLICT (page_id, digest) DO UPDATE SET
        revision = excluded.revision;
    RETURN FOUND;
END $$;

-- A revert switches the visible set of existing lines. No markdown can create a source or change a grade.
-- A replaced line returns only when the last line of its replacement chain is ended, deleted, or leaves with this revert,
-- so a published removal of that last line cannot strand it and an unpublished successor is never shown beside it.
-- A restored line settles its contest: a partner this page publishes ends, and any other partner returns to current.
CREATE FUNCTION memory.accept_refinement(page bigint, body text) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    h memory.refinement_heads;
    target memory.refinement_versions;
    prior bigint[];
    prior_hidden bigint[];
    baseline_lines bigint[];
    version text := encode(sha256(convert_to(body, 'UTF8')), 'hex');
    page_key text;
    locked_key text;
BEGIN
    SELECT p.slug INTO page_key FROM memory.pages p WHERE p.page_id = page AND p.agent_id = '*';
    IF NOT FOUND THEN RETURN; END IF;
    PERFORM FROM memory.lines l WHERE l.page_slug = page_key ORDER BY l.line_id FOR UPDATE;
    SELECT p.slug INTO locked_key FROM memory.pages p WHERE p.page_id = page AND p.agent_id = '*' FOR UPDATE;
    IF NOT FOUND OR locked_key IS DISTINCT FROM page_key THEN RETURN; END IF;
    SELECT * INTO h FROM memory.refinement_heads WHERE page_id = page FOR UPDATE;
    IF NOT FOUND THEN RETURN; END IF;
    IF body IS NULL THEN
        target.lines := '{}';
        target.contested_left := '{}';
        target.contested_right := '{}';
        target.hidden := '{}';
        target.compiled := false;
        target.summary_chars := 0;
    ELSE
        SELECT * INTO target FROM memory.refinement_versions WHERE page_id = page AND digest = version;
        IF NOT FOUND THEN RETURN; END IF;
    END IF;
    IF target.revision > h.saved THEN
        UPDATE memory.refinement_heads SET digest = version, saved = target.revision WHERE page_id = page;
        RETURN;
    END IF;
    IF h.digest IS NOT DISTINCT FROM version THEN RETURN; END IF;
    SELECT lines || contested_left || contested_right, hidden INTO prior, prior_hidden
    FROM memory.refinement_versions WHERE page_id = page AND digest = h.digest;
    prior := coalesce(prior, '{}');
    prior_hidden := coalesce(prior_hidden, '{}');
    IF body IS NULL THEN
        SELECT coalesce(array_agg(a.line_id ORDER BY a.line_id), '{}'),
            coalesce(array_agg(b.line_id ORDER BY a.line_id), '{}')
        INTO target.contested_left, target.contested_right
        FROM unnest(h.initial_contested_left, h.initial_contested_right) AS pair(left_id, right_id)
        JOIN memory.lines a ON a.line_id = pair.left_id AND a.page_slug = page_key
        JOIN memory.lines b ON b.line_id = pair.right_id AND b.page_slug = page_key
        WHERE (a.line_id = ANY(prior_hidden) OR b.line_id = ANY(prior_hidden)
                OR a.line_id = ANY(prior) OR b.line_id = ANY(prior))
            AND (NOT (a.in_file OR a.grade = 'owner') OR a.state IN ('current', 'contested'))
            AND (NOT (b.in_file OR b.grade = 'owner') OR b.state IN ('current', 'contested'))
            AND (a.grade <> 'external' OR a.confirmed)
            AND (b.grade <> 'external' OR b.confirmed)
            AND NOT memory.shared_line_forgotten(a.line_id)
            AND NOT memory.shared_line_forgotten(b.line_id)
            AND (a.in_file OR EXISTS (SELECT FROM memory.line_sources s WHERE s.line_id = a.line_id)
                OR EXISTS (SELECT FROM memory.line_channel_sources s WHERE s.line_id = a.line_id))
            AND (b.in_file OR EXISTS (SELECT FROM memory.line_sources s WHERE s.line_id = b.line_id)
                OR EXISTS (SELECT FROM memory.line_channel_sources s WHERE s.line_id = b.line_id));
    END IF;
    SELECT coalesce(array_agg(l.line_id ORDER BY l.line_id), '{}') INTO baseline_lines
    FROM memory.lines l
    WHERE l.line_id = ANY(h.initial_lines || h.initial_contested_left || h.initial_contested_right)
        AND (l.line_id = ANY(prior_hidden) OR l.line_id = ANY(prior))
        AND NOT l.line_id = ANY(target.hidden)
        AND NOT l.line_id = ANY(target.lines)
        AND NOT l.line_id = ANY(target.contested_left)
        AND NOT l.line_id = ANY(target.contested_right)
        AND l.page_slug = page_key
        AND l.agent_id = '*' AND NOT l.in_file AND l.grade <> 'owner'
        AND (l.grade <> 'external' OR l.confirmed)
        AND NOT memory.shared_line_forgotten(l.line_id)
        AND (EXISTS (SELECT FROM memory.line_sources s WHERE s.line_id = l.line_id)
            OR EXISTS (SELECT FROM memory.line_channel_sources s WHERE s.line_id = l.line_id));
    target.lines := target.lines || baseline_lines;
    IF EXISTS (
        WITH RECURSIVE successor(origin, line_id, visited) AS (
            SELECT l.line_id, l.replaced_by, ARRAY[l.line_id]
            FROM memory.lines l WHERE l.line_id = ANY(target.lines) AND l.state = 'replaced'
            UNION ALL
            SELECT successor.origin, step.replaced_by, successor.visited || step.line_id
            FROM successor JOIN memory.lines step ON step.line_id = successor.line_id
            WHERE step.page_slug = page_key AND step.agent_id = '*' AND step.state = 'replaced'
                AND NOT (step.line_id = ANY(successor.visited))
        )
        SELECT FROM unnest(target.lines) AS id WHERE NOT EXISTS (
            SELECT FROM memory.lines l WHERE l.line_id = id AND l.page_slug = page_key
                AND l.agent_id = '*' AND l.grade <> 'owner' AND NOT l.in_file
                AND (l.grade <> 'external' OR l.confirmed)
                AND (l.state IN ('current', 'ended', 'contested')
                    OR (l.state = 'replaced' AND EXISTS (
                        SELECT FROM successor LEFT JOIN memory.lines tail ON tail.line_id = successor.line_id
                        WHERE successor.origin = l.line_id
                            AND (successor.line_id IS NULL
                                OR (tail.page_slug = page_key AND tail.agent_id = '*'
                                    AND (tail.state = 'ended' OR (tail.state IN ('current', 'contested')
                                        AND tail.line_id = ANY(prior)
                                        AND NOT tail.line_id = ANY(target.lines || target.contested_left || target.contested_right))))))))
                AND NOT memory.shared_line_forgotten(id)
                AND (EXISTS (SELECT FROM memory.line_sources s WHERE s.line_id = id)
                    OR EXISTS (SELECT FROM memory.line_channel_sources s WHERE s.line_id = id))
        )
    ) THEN
        RETURN;
    END IF;
    IF EXISTS (
        WITH RECURSIVE successor(origin, line_id, visited) AS (
            SELECT l.line_id, l.replaced_by, ARRAY[l.line_id]
            FROM memory.lines l
            WHERE l.line_id = ANY(target.contested_left || target.contested_right)
                AND l.state = 'replaced' AND l.agent_id = '*' AND NOT l.in_file AND l.grade <> 'owner'
            UNION ALL
            SELECT successor.origin, step.replaced_by, successor.visited || step.line_id
            FROM successor JOIN memory.lines step ON step.line_id = successor.line_id
            WHERE step.page_slug = page_key AND step.agent_id = '*' AND step.state = 'replaced'
                AND NOT (step.line_id = ANY(successor.visited))
        )
        SELECT FROM unnest(target.contested_left, target.contested_right) AS pair(left_id, right_id)
        WHERE NOT EXISTS (
            SELECT FROM memory.lines a JOIN memory.lines b ON b.line_id = pair.right_id
            WHERE a.line_id = pair.left_id AND a.page_slug = page_key AND b.page_slug = page_key
                AND (a.state IN ('current', 'ended', 'contested')
                    OR (a.state = 'replaced' AND a.agent_id = '*' AND NOT a.in_file AND a.grade <> 'owner'
                        AND EXISTS (
                            SELECT FROM successor LEFT JOIN memory.lines tail ON tail.line_id = successor.line_id
                            WHERE successor.origin = a.line_id
                                AND (successor.line_id IS NULL
                                    OR (tail.page_slug = page_key AND tail.agent_id = '*'
                                        AND (tail.state = 'ended' OR (tail.state IN ('current', 'contested')
                                            AND tail.line_id = ANY(prior)
                                            AND NOT tail.line_id = ANY(target.lines || target.contested_left || target.contested_right))))))))
                AND (b.state IN ('current', 'ended', 'contested')
                    OR (b.state = 'replaced' AND b.agent_id = '*' AND NOT b.in_file AND b.grade <> 'owner'
                        AND EXISTS (
                            SELECT FROM successor LEFT JOIN memory.lines tail ON tail.line_id = successor.line_id
                            WHERE successor.origin = b.line_id
                                AND (successor.line_id IS NULL
                                    OR (tail.page_slug = page_key AND tail.agent_id = '*'
                                        AND (tail.state = 'ended' OR (tail.state IN ('current', 'contested')
                                            AND tail.line_id = ANY(prior)
                                            AND NOT tail.line_id = ANY(target.lines || target.contested_left || target.contested_right))))))))
                AND (NOT (a.in_file OR a.grade = 'owner') OR a.state IN ('current', 'contested'))
                AND (NOT (b.in_file OR b.grade = 'owner') OR b.state IN ('current', 'contested'))
                AND (a.grade <> 'external' OR a.confirmed)
                AND (b.grade <> 'external' OR b.confirmed)
                AND NOT memory.shared_line_forgotten(a.line_id) AND NOT memory.shared_line_forgotten(b.line_id)
                AND (a.in_file OR EXISTS (SELECT FROM memory.line_sources s WHERE s.line_id = a.line_id)
                    OR EXISTS (SELECT FROM memory.line_channel_sources s WHERE s.line_id = a.line_id))
                AND (b.in_file OR EXISTS (SELECT FROM memory.line_sources s WHERE s.line_id = b.line_id)
                    OR EXISTS (SELECT FROM memory.line_channel_sources s WHERE s.line_id = b.line_id))
        )
    ) THEN
        RETURN;
    END IF;
    WITH ended AS (
        UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'forge_revert', contested_with = NULL
        WHERE page_slug = page_key AND agent_id = '*' AND NOT in_file AND grade <> 'owner'
            AND NOT line_id = ANY(target.lines)
            AND NOT line_id = ANY(target.contested_left)
            AND NOT line_id = ANY(target.contested_right)
            AND ((state IN ('current', 'contested')
                    AND (line_id = ANY(prior) OR line_id = ANY(target.hidden)))
                OR (state = 'contested' AND contested_with = ANY(target.lines)))
        RETURNING line_id
    ) INSERT INTO memory.line_events (line_id, kind, reason) SELECT line_id, 'ended', 'forge_revert' FROM ended;
    UPDATE memory.lines SET state = 'current', contested_with = NULL
    WHERE page_slug = page_key AND state = 'contested'
        AND ((contested_with = ANY(target.lines) AND NOT line_id = ANY(target.lines))
            OR (contested_with = ANY(target.contested_left || target.contested_right)
                AND NOT line_id = ANY(target.contested_left || target.contested_right))
            OR (NOT line_id = ANY(target.lines)
                AND NOT line_id = ANY(target.contested_left || target.contested_right)
                AND EXISTS (SELECT FROM memory.lines partner
                    WHERE partner.line_id = memory.lines.contested_with AND partner.state <> 'contested')));
    WITH restored AS (
        UPDATE memory.lines SET state = 'current', ended_at = NULL, end_reason = NULL, replaced_by = NULL,
            contested_with = NULL
        WHERE page_slug = page_key AND agent_id = '*' AND NOT in_file AND grade <> 'owner'
            AND line_id = ANY(target.lines) AND state <> 'current'
        RETURNING line_id
    ) INSERT INTO memory.line_events (line_id, kind) SELECT line_id, 'added' FROM restored;
    WITH pairs AS (
        SELECT left_id AS line_id, right_id AS partner
        FROM unnest(target.contested_left, target.contested_right) AS p(left_id, right_id)
        UNION ALL
        SELECT right_id AS line_id, left_id AS partner
        FROM unnest(target.contested_left, target.contested_right) AS p(left_id, right_id)
    ), contested_restored AS (
        UPDATE memory.lines l
        SET state = 'contested', ended_at = NULL, end_reason = NULL, replaced_by = NULL,
            contested_with = p.partner
        FROM pairs p
        WHERE l.line_id = p.line_id AND l.page_slug = page_key
            AND (l.state <> 'contested' OR l.contested_with IS DISTINCT FROM p.partner)
        RETURNING l.line_id
    ) INSERT INTO memory.line_events (line_id, kind) SELECT line_id, 'contested' FROM contested_restored;
    IF h.compiled AND memory.refinement_can_compile(page) THEN
        PERFORM memory.set_compiled(
            page_key,
            CASE WHEN target.compiled THEN left(body, target.summary_chars) ELSE h.initial_summary END
        );
    END IF;
    UPDATE memory.refinement_heads SET digest = version,
        saved = CASE WHEN h.saved = h.generation THEN generation ELSE h.saved END WHERE page_id = page;
END $$;
REVOKE ALL ON FUNCTION memory.refinement_can_compile(bigint), memory.shared_line_forgotten(bigint),
    memory.capture_refinement_baseline(), memory.track_refinement(),
    memory.prepare_refinement(bigint, text, bigint[], integer, bigint), memory.accept_refinement(bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.refinement_can_compile(bigint), memory.shared_line_forgotten(bigint),
    memory.prepare_refinement(bigint, text, bigint[], integer, bigint), memory.accept_refinement(bigint, text) TO lina_app;
