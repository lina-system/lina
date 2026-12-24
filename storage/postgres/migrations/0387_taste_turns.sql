-- A taste that turned (lina#96): two later episodes against an adopted taste send it back to candidate (0346). What came
-- before that is settled and counts for neither side any more, or no taste could ever grow where its opposite stood.
-- Restated from 0385: world.independent_episode_stats (same signature). Every existing row is kept, and none has turned as
-- far as the store knows.
-- Rollback: DROP TRIGGER taste_turned ON world.tastes; DROP FUNCTION world.taste_turned();
--     restore world.independent_episode_stats from 0385, then drop the two columns of world.tastes.

ALTER TABLE world.tastes
    -- The last piece of evidence for the side it turned from.
    ADD COLUMN turned_after_seq bigint,
    ADD COLUMN turned_from world.taste_valence,
    ADD CONSTRAINT tastes_turned_check CHECK ((turned_after_seq IS NULL) = (turned_from IS NULL));

CREATE FUNCTION world.taste_turned() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    -- Two episodes can also prove to be one, which leaves too few and turns nothing.
    IF (SELECT s.episode_count < 2
        FROM world.independent_episode_stats(
            OLD.agent_id, OLD.id, CASE WHEN OLD.valence = 'like' THEN -1 ELSE 1 END::smallint, OLD.adopted_after_seq
        ) AS s) THEN
        RETURN NEW;
    END IF;
    SELECT max(e.evidence_seq) INTO NEW.turned_after_seq
    FROM world.taste_evidence AS e
    WHERE e.agent_id = OLD.agent_id
      AND e.taste_id = OLD.id
      AND e.eligible
      AND e.sign = CASE WHEN OLD.valence = 'like' THEN 1 ELSE -1 END;
    NEW.turned_from := OLD.valence;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION world.taste_turned() FROM PUBLIC, lina_app;
CREATE TRIGGER taste_turned
    BEFORE UPDATE ON world.tastes
    FOR EACH ROW WHEN (OLD.entry_mode = 'episode' AND OLD.record_kind = 'taste'
        AND OLD.status = 'adopted' AND NEW.status = 'candidate')
    EXECUTE FUNCTION world.taste_turned();

CREATE OR REPLACE FUNCTION world.independent_episode_stats(
    p_agent_id text,
    p_taste_id bigint,
    p_sign smallint,
    p_after_seq bigint
) RETURNS TABLE (
    episode_count integer,
    day_count integer
)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH RECURSIVE dated_rows AS (
        SELECT e.evidence_seq AS id,
               e.episode_key,
               e.observed_on,
               e.eligible,
               CASE WHEN cardinality(e.root_source_keys) > 0
                    THEN e.root_source_keys
                    ELSE ARRAY[e.episode_key]
               END AS roots
        FROM world.taste_evidence AS e
        JOIN world.tastes AS t ON t.agent_id = e.agent_id AND t.id = e.taste_id
        WHERE e.agent_id = p_agent_id
          AND e.taste_id = p_taste_id
          AND NOT e.is_legacy
          AND (e.eligible OR e.lacks_only_reason)
          AND e.sign = p_sign
          AND e.evidence_seq > coalesce(greatest(p_after_seq, t.turned_after_seq), 0)
    ),
    eligible_rows AS (
        SELECT id, episode_key, observed_on, roots FROM dated_rows WHERE eligible
    ),
    edges(a, b) AS (
        SELECT r1.id, r2.id
        FROM eligible_rows AS r1
        JOIN eligible_rows AS r2
          ON r1.episode_key = r2.episode_key
          OR r1.roots && r2.roots
    ),
    closure(start_id, reach_id) AS (
        SELECT id, id FROM eligible_rows
        UNION
        SELECT c.start_id, ed.b
        FROM closure AS c
        JOIN edges AS ed ON ed.a = c.reach_id
    ),
    row_comp AS (
        SELECT c.start_id AS id, min(c.reach_id) AS comp_id
        FROM closure AS c
        GROUP BY c.start_id
    ),
    components AS (
        SELECT rc.comp_id, min(d.observed_on) AS first_day
        FROM row_comp AS rc
        JOIN eligible_rows AS er ON er.id = rc.id
        JOIN dated_rows AS d
          ON d.id = er.id
          OR (NOT d.eligible AND (d.episode_key = er.episode_key OR d.roots && er.roots))
        GROUP BY rc.comp_id
    )
    SELECT coalesce(count(*), 0)::integer,
           coalesce(count(DISTINCT first_day), 0)::integer
    FROM components;
$$;
