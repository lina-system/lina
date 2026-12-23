-- Two plain facts of the message an inner note rests on (lina#568): the person shared heavy news about their own
-- life, and what the agent has to say goes against what it wants. They stand only while the note stands.
-- Rollback: DROP FUNCTION memory.set_inner_note_facts(uuid, boolean, boolean);
--     ALTER TABLE memory.inner_notes DROP COLUMN heavy_news, DROP COLUMN reluctance;

ALTER TABLE memory.inner_notes
    ADD COLUMN heavy_news boolean NOT NULL DEFAULT false,
    ADD COLUMN reluctance boolean NOT NULL DEFAULT false;

CREATE FUNCTION memory.set_inner_note_facts(
    p_note_id uuid,
    p_heavy_news boolean,
    p_reluctance boolean
) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE memory.inner_notes SET heavy_news = p_heavy_news, reluctance = p_reluctance
    WHERE note_id = p_note_id
      AND agent_id = public.lina_current_agent()
      AND holder = public.lina_current_person()
$$;
REVOKE ALL ON FUNCTION memory.set_inner_note_facts(uuid, boolean, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.set_inner_note_facts(uuid, boolean, boolean) TO lina_app;
