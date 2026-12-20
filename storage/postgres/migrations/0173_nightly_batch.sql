-- The nightly batch (lina#1412, R4). Two writers with the owner's rights, each holding its rule: brain.confirm_line
-- confirms an external line, and brain.set_compiled writes a page's compiled truth. A routine may now run a core job
-- instead of a turn: such a row names its job and no keeper, conversation or prompt, and it starts no turn, so it has
-- no fire row. The two jobs are the nightly batch, at 03:00 UTC, and keep, every 5 minutes.
-- Rollback: DELETE FROM work.routines WHERE job IS NOT NULL; ALTER TABLE work.routines DROP COLUMN job, ALTER COLUMN
-- keeper SET NOT NULL, ALTER COLUMN conversation_id SET NOT NULL, ALTER COLUMN prompt SET NOT NULL; DROP FUNCTION
-- brain.confirm_line(bigint, bigint), brain.set_compiled(text, text); DELETE FROM memory.refine_marks WHERE refiner
-- IN ('promote', 'consolidate').

-- Sets confirmed_by on an external *line* the caller reads. *by* is the person's message to the calling agent, or an
-- external message from another room than every source of the line; any other message is refused.
CREATE FUNCTION brain.confirm_line(line bigint, by bigint) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM brain.lines AS l
                   WHERE l.line_id = confirm_line.line AND l.grade = 'external'
                       AND l.agent_id IN ('*', public.lina_current_agent())) THEN
        RAISE EXCEPTION 'line % is not an external line the caller reads', confirm_line.line
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF NOT EXISTS (SELECT 1 FROM memory.messages AS m
                   WHERE m.message_id = confirm_line.by AND m.forgotten_at IS NULL
                       AND ((m.agent_id = public.lina_current_agent() AND m.speaker = 'owner' AND m.grade = 'owner')
                            OR (m.source = 'messages' AND m.grade = 'external'
                                AND NOT EXISTS (SELECT 1 FROM brain.line_sources AS s
                                                JOIN memory.messages AS source USING (message_id)
                                                WHERE s.line_id = confirm_line.line
                                                    AND source.conversation_id IS NOT DISTINCT FROM m.conversation_id)))) THEN
        RAISE EXCEPTION 'message % does not confirm line %', confirm_line.by, confirm_line.line
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE brain.lines SET confirmed_by = confirm_line.by WHERE line_id = confirm_line.line;
END $$;

-- Writes the compiled truth of *page*, a shared page or the caller's own.
CREATE FUNCTION brain.set_compiled(page text, text text) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    UPDATE brain.pages SET compiled_truth = set_compiled.text, compiled_at = now()
    WHERE slug = set_compiled.page AND agent_id IN ('*', public.lina_current_agent());
    IF NOT FOUND THEN
        RAISE EXCEPTION 'page % is neither shared nor the caller''s', set_compiled.page
            USING ERRCODE = 'insufficient_privilege';
    END IF;
END $$;

ALTER TABLE work.routines
    ADD COLUMN job text UNIQUE CHECK (job IN ('keep', 'nightly')),
    ALTER COLUMN keeper DROP NOT NULL,
    ALTER COLUMN conversation_id DROP NOT NULL,
    ALTER COLUMN prompt DROP NOT NULL,
    ADD CHECK (num_nonnulls(keeper, conversation_id, prompt) = CASE WHEN job IS NULL THEN 3 ELSE 0 END);

INSERT INTO work.routines (routine_id, job, name, cron, zone, next_due)
VALUES (gen_random_uuid(), 'keep', 'keep', '*/5 * * * *', 'UTC', now()),
    (gen_random_uuid(), 'nightly', 'nightly', '0 3 * * *', 'UTC',
     date_trunc('day', now() AT TIME ZONE 'UTC' - interval '3 hours') AT TIME ZONE 'UTC' + interval '1 day 3 hours');
