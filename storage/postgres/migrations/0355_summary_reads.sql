-- Record summary receipts in memory.reads (via = 'summary') with ON DELETE CASCADE (lina#1928).
-- Rollback: drop reads_summary, restore visible_read_items from 0353_goal_scoped_rules.sql, restore CHECK
-- constraints and UNIQUE constraint from 0276_memory_reads.sql, revoke INSERT (summary_id) on memory.reads,
-- and drop column summary_id.

ALTER TABLE memory.reads
    ADD COLUMN summary_id bigint REFERENCES memory.summaries (summary_id) ON DELETE CASCADE;

DO $$
DECLARE
    one_item_check name;
    via_check name;
    unique_item name;
BEGIN
    SELECT conname INTO STRICT one_item_check
    FROM pg_constraint
    WHERE conrelid = 'memory.reads'::regclass
      AND contype = 'c'
      AND pg_get_constraintdef(oid) LIKE '%num_nonnulls(line_id, span_id, skill, rule_id, inner_id)%';
    EXECUTE format('ALTER TABLE memory.reads DROP CONSTRAINT %I', one_item_check);

    SELECT conname INTO STRICT via_check
    FROM pg_constraint
    WHERE conrelid = 'memory.reads'::regclass
      AND contype = 'c'
      AND pg_get_constraintdef(oid) LIKE '%CASE via%';
    EXECUTE format('ALTER TABLE memory.reads DROP CONSTRAINT %I', via_check);

    SELECT conname INTO STRICT unique_item
    FROM pg_constraint
    WHERE conrelid = 'memory.reads'::regclass
      AND contype = 'u';
    EXECUTE format('ALTER TABLE memory.reads DROP CONSTRAINT %I', unique_item);
END $$;

ALTER TABLE memory.reads
    ADD CONSTRAINT reads_one_item_check
        CHECK (num_nonnulls(line_id, span_id, skill, rule_id, inner_id, summary_id) = 1),
    ADD CONSTRAINT reads_via_check
        CHECK (CASE via WHEN 'briefing' THEN line_id IS NOT NULL AND run_id IS NULL
                        WHEN 'search' THEN line_id IS NOT NULL OR span_id IS NOT NULL
                        WHEN 'open' THEN line_id IS NOT NULL OR span_id IS NOT NULL
                        WHEN 'skill' THEN skill IS NOT NULL
                        WHEN 'rule' THEN rule_id IS NOT NULL
                        WHEN 'inner' THEN inner_id IS NOT NULL AND run_id IS NULL
                        WHEN 'summary' THEN summary_id IS NOT NULL
                        ELSE false END),
    ADD CONSTRAINT reads_unique_item
        UNIQUE NULLS NOT DISTINCT (turn_id, run_id, via, line_id, span_id, skill, skill_version, rule_id, rule_version, inner_id, summary_id);

CREATE INDEX reads_summary ON memory.reads (summary_id) WHERE summary_id IS NOT NULL;

GRANT INSERT (summary_id) ON memory.reads TO lina_app;

ALTER POLICY visible_read_items ON memory.reads TO lina_app WITH CHECK (
    (run_id IS NULL OR EXISTS (
        SELECT FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
        WHERE r.run_id = reads.run_id AND g.agent = public.lina_current_agent()))
    AND (line_id IS NULL OR EXISTS (SELECT FROM memory.lines l WHERE l.line_id = reads.line_id))
    AND (span_id IS NULL OR EXISTS (SELECT FROM memory.spans s WHERE s.span_id = reads.span_id))
    AND (summary_id IS NULL OR EXISTS (SELECT FROM memory.summaries s WHERE s.summary_id = reads.summary_id))
    AND (rule_id IS NULL OR EXISTS (
        SELECT FROM memory.standing_rules s
        WHERE s.rule_id = reads.rule_id
          AND s.version = reads.rule_version
          AND s.kind = 'conduct'
          AND (
              s.scope IN ('all', 'agent')
              OR (s.scope = 'place' AND s.place_ref LIKE 'goal:%' AND (
                  (reads.run_id IS NOT NULL AND s.place_ref = 'goal:' || goals.goal_id_of_run(reads.run_id)::text)
                  OR (reads.turn_id IS NOT NULL AND EXISTS (
                      SELECT FROM talk.turns t
                      WHERE t.turn_id = reads.turn_id
                        AND t.agent_id = public.lina_current_agent()
                        AND s.place_ref = 'goal:' || goals.goal_id_of_conversation(t.conversation_id)::text
                  ))
              ))
          )
          AND (s.status = 'active' OR (reads.turn_id IS NOT NULL AND s.status IN ('replaced', 'ended')))))
    AND (via <> 'inner' OR (run_id IS NULL AND EXISTS (
        SELECT FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
        WHERE t.turn_id = reads.turn_id AND c.kind = 'app')))
);
