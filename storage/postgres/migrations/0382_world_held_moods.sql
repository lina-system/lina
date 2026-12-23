-- Two rules for a held mood (lina#179). A weaker cross mood no longer replaces a stronger one that is still held. And a
-- mood that another one replaced, or that easing ended, keeps its two phrases until it would have ended by itself, so
-- that a correction which brings it back also brings back what it was about. In world.bond_recompute, the ELSIF on
-- v_start_rank < v_strength, v_prev_ends_at and the statements on world.bond_displaced_phrases are new; the rest is the
-- function of 0358.
-- Rollback: run the CREATE FUNCTION world.bond_recompute statement of 0358 as CREATE OR REPLACE, then
--     DROP FUNCTION world.bond_drop_ended_phrases(timestamptz); DROP TABLE world.bond_displaced_phrases;

CREATE TABLE world.bond_displaced_phrases (
    entry_id uuid PRIMARY KEY REFERENCES world.bond_events (entry_id) ON DELETE CASCADE,
    agent_id text NOT NULL CHECK (btrim(agent_id) <> ''),
    person_id text NOT NULL CHECK (btrim(person_id) <> ''),
    about text CHECK (world.bond_valid_phrase(about)),
    expected text CHECK (world.bond_valid_phrase(expected)),
    ends_at timestamptz NOT NULL,
    CHECK (about IS NOT NULL OR expected IS NOT NULL)
);
CREATE INDEX bond_displaced_phrases_pair ON world.bond_displaced_phrases (agent_id, person_id);
-- Only the functions below read or write it: no request may carry the phrases of a mood that is not held.
REVOKE ALL ON world.bond_displaced_phrases FROM PUBLIC, lina_app;
ALTER POLICY lina_agent_rows ON world.bond_displaced_phrases TO lina_app
    USING (agent_id = public.lina_current_agent())
    WITH CHECK (agent_id = public.lina_current_agent());

-- Deletes the calling agent's phrases set aside for moods that would have ended by p_now.
CREATE FUNCTION world.bond_drop_ended_phrases(p_now timestamptz) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    DELETE FROM world.bond_displaced_phrases
    WHERE agent_id = public.lina_current_agent() AND ends_at <= p_now
$$;
REVOKE ALL ON FUNCTION world.bond_drop_ended_phrases(timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.bond_drop_ended_phrases(timestamptz) TO lina_app;

CREATE OR REPLACE FUNCTION world.bond_recompute(
    p_agent_id text,
    p_person_id text,
    p_now timestamptz,
    p_preserve_entry_id uuid,
    p_preserve_about text,
    p_preserve_expected text
) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_pace text;
    v_step_interval interval;
    v_prev world.bonds%ROWTYPE;
    v_has_prev boolean := false;
    v_ev record;
    v_affection text := 'steady';
    v_last_aff_shift timestamptz := NULL;
    v_up_days date[] := '{}'::date[];
    v_up_count integer := 0;
    v_down_days date[] := '{}'::date[];
    v_down_count integer := 0;
    v_mood text := NULL;
    v_strength integer := 0;
    v_ack boolean := false;
    v_since timestamptz := NULL;
    v_decayed_at timestamptz := NULL;
    v_eased_keys text[] := '{}'::text[];
    v_ease_key text;
    v_mood_entry uuid := NULL;
    v_mood_msg bigint := NULL;
    v_mood_rev text := NULL;
    v_last_spoke timestamptz := NULL;
    v_last_kind_at jsonb := '{}'::jsonb;
    v_prev_kind_at timestamptz;
    v_elapsed_sec double precision;
    v_step_sec double precision;
    v_decay_steps integer;
    v_start_rank integer;
    v_cap_rank integer;
    v_cur_is_cross boolean;
    v_new_is_warm boolean;
    v_about text := NULL;
    v_expected text := NULL;
    v_up_distinct_days integer;
    v_down_distinct_days integer;
    v_now timestamptz := coalesce(p_now, now());
    v_prev_ends_at timestamptz;
BEGIN
    SELECT mood_pace INTO v_pace
    FROM world.agents
    WHERE agent_id = p_agent_id;

    v_step_interval := world.bond_pace_interval(v_pace);
    v_step_sec := extract(epoch FROM v_step_interval);

    SELECT * INTO v_prev
    FROM world.bonds
    WHERE agent_id = p_agent_id AND person_id = p_person_id
    FOR UPDATE;
    v_has_prev := FOUND;

    FOR v_ev IN
        SELECT e.entry_id, e.kind, e.observed_on, e.occurred_at, e.message_id,
               e.source_revision, e.turn_id, e.strength_cap, e.source_origin,
               k.direction, k.initial_mood, k.initial_strength,
               k.habituation_window_days, k.is_easing, k.counts_for_affection,
               k.sets_acknowledged
        FROM world.bond_events AS e
        JOIN world.bond_kinds AS k ON k.kind = e.kind
        WHERE e.agent_id = p_agent_id
          AND e.person_id = p_person_id
          AND e.state = 'active'
        ORDER BY e.occurred_at ASC, e.entry_id ASC
    LOOP
        -- 1. Continuous time decay (never pauses at night or during quiet hours).
        IF v_mood IS NOT NULL AND v_decayed_at IS NOT NULL AND v_ev.occurred_at > v_decayed_at THEN
            v_elapsed_sec := extract(epoch FROM (v_ev.occurred_at - v_decayed_at));
            v_decay_steps := floor(v_elapsed_sec / v_step_sec)::integer;
            IF v_decay_steps > 0 THEN
                v_strength := v_strength - v_decay_steps;
                v_decayed_at := v_decayed_at + (v_step_interval * v_decay_steps);
                IF v_strength <= 0 THEN
                    v_mood := NULL;
                    v_strength := 0;
                    v_ack := false;
                    v_since := NULL;
                    v_decayed_at := NULL;
                    v_eased_keys := '{}'::text[];
                    v_mood_entry := NULL;
                    v_mood_msg := NULL;
                    v_mood_rev := NULL;
                END IF;
            END IF;
        END IF;

        IF v_ev.kind NOT IN ('long_absence', 'no_answer') THEN
            IF v_last_spoke IS NULL OR v_ev.occurred_at > v_last_spoke THEN
                v_last_spoke := v_ev.occurred_at;
            END IF;
        END IF;

        -- 2. Easing (at most one word per turn or message; strong mood never ended by one message).
        IF v_ev.is_easing THEN
            IF v_mood IS NOT NULL AND v_strength > 0 THEN
                IF v_ev.sets_acknowledged THEN
                    v_ack := true;
                END IF;
                v_ease_key := coalesce('turn:' || v_ev.turn_id::text, 'msg:' || v_ev.message_id::text);
                IF v_ease_key IS NOT NULL AND NOT (v_ease_key = ANY(v_eased_keys)) THEN
                    v_strength := v_strength - 1;
                    v_eased_keys := array_append(v_eased_keys, v_ease_key);
                    IF v_strength <= 0 THEN
                        v_mood := NULL;
                        v_strength := 0;
                        v_ack := false;
                        v_since := NULL;
                        v_decayed_at := NULL;
                        v_eased_keys := '{}'::text[];
                        v_mood_entry := NULL;
                        v_mood_msg := NULL;
                        v_mood_rev := NULL;
                    END IF;
                END IF;
            END IF;
        -- 3. Mood-starting event with per-kind habituation and fixed-rule strength cap.
        ELSIF v_ev.initial_mood IS NOT NULL THEN
            v_start_rank := world.bond_strength_rank(v_ev.initial_strength);
            IF v_last_kind_at ? v_ev.kind THEN
                v_prev_kind_at := (v_last_kind_at ->> v_ev.kind)::timestamptz;
                IF v_ev.occurred_at - v_prev_kind_at < make_interval(days => v_ev.habituation_window_days) THEN
                    v_start_rank := greatest(1, v_start_rank - 1);
                END IF;
            END IF;
            IF v_ev.strength_cap IS NOT NULL THEN
                v_cap_rank := world.bond_strength_rank(v_ev.strength_cap);
                IF v_cap_rank > 0 THEN
                    v_start_rank := least(v_start_rank, v_cap_rank);
                END IF;
            END IF;

            v_cur_is_cross := v_mood IN ('annoyed', 'hurt', 'lonely') AND v_strength > 0;
            v_new_is_warm := v_ev.initial_mood IN ('glad', 'flustered');

            IF v_cur_is_cross AND v_new_is_warm THEN
                -- Warm mood never covers a held cross mood.
                NULL;
            ELSIF v_mood = v_ev.initial_mood AND v_strength > 0 THEN
                -- Same mood from a new cause takes the new cause; strengthens only if weakened start exceeds held.
                IF v_start_rank > v_strength THEN
                    v_strength := v_start_rank;
                END IF;
                v_ack := false;
                v_decayed_at := v_ev.occurred_at;
                v_eased_keys := '{}'::text[];
                v_mood_entry := v_ev.entry_id;
                v_mood_msg := v_ev.message_id;
                v_mood_rev := v_ev.source_revision;
            ELSIF v_cur_is_cross AND v_start_rank < v_strength THEN
                -- A weaker cross mood waits: the stronger one stays until it eases.
                NULL;
            ELSE
                v_mood := v_ev.initial_mood;
                v_strength := v_start_rank;
                v_ack := false;
                v_since := v_ev.occurred_at;
                v_decayed_at := v_ev.occurred_at;
                v_eased_keys := '{}'::text[];
                v_mood_entry := v_ev.entry_id;
                v_mood_msg := v_ev.message_id;
                v_mood_rev := v_ev.source_revision;
            END IF;
        END IF;

        -- When the mood held until now would end with no easing.
        IF v_mood_entry = v_ev.entry_id AND v_mood_entry = v_prev.mood_entry_id THEN
            v_prev_ends_at := v_ev.occurred_at + v_step_interval * v_strength;
        END IF;

        -- Record last occurrence of every kind for habituation tracking (including non-mood kinds).
        v_last_kind_at := jsonb_set(v_last_kind_at, ARRAY[v_ev.kind], to_jsonb(v_ev.occurred_at));

        -- 4. Slow affection accumulation: >= 3 episodes in one direction across >= 2 distinct days,
        --    at most 1 step in 7 days.
        IF v_ev.counts_for_affection THEN
            IF v_ev.direction = 'up' THEN
                v_up_count := v_up_count + 1;
                IF NOT (v_ev.observed_on = ANY(v_up_days)) THEN
                    v_up_days := array_append(v_up_days, v_ev.observed_on);
                END IF;
                v_up_distinct_days := coalesce(cardinality(v_up_days), 0);
                IF v_up_count >= 3 AND v_up_distinct_days >= 2
                   AND (v_last_aff_shift IS NULL OR v_ev.occurred_at - v_last_aff_shift >= interval '7 days')
                THEN
                    v_affection := world.bond_affection_shift(v_affection, 1);
                    v_last_aff_shift := v_ev.occurred_at;
                    v_up_count := 0;
                    v_up_days := '{}'::date[];
                    v_down_count := 0;
                    v_down_days := '{}'::date[];
                END IF;
            ELSIF v_ev.direction = 'down' THEN
                v_down_count := v_down_count + 1;
                IF NOT (v_ev.observed_on = ANY(v_down_days)) THEN
                    v_down_days := array_append(v_down_days, v_ev.observed_on);
                END IF;
                v_down_distinct_days := coalesce(cardinality(v_down_days), 0);
                IF v_down_count >= 3 AND v_down_distinct_days >= 2
                   AND (v_last_aff_shift IS NULL OR v_ev.occurred_at - v_last_aff_shift >= interval '7 days')
                THEN
                    v_affection := world.bond_affection_shift(v_affection, -1);
                    v_last_aff_shift := v_ev.occurred_at;
                    v_up_count := 0;
                    v_up_days := '{}'::date[];
                    v_down_count := 0;
                    v_down_days := '{}'::date[];
                END IF;
            END IF;
        END IF;
    END LOOP;

    -- Final continuous decay up to p_now (so quiet-hours decay is persisted cleanly).
    IF v_mood IS NOT NULL AND v_decayed_at IS NOT NULL AND v_now > v_decayed_at THEN
        v_elapsed_sec := extract(epoch FROM (v_now - v_decayed_at));
        v_decay_steps := floor(v_elapsed_sec / v_step_sec)::integer;
        IF v_decay_steps > 0 THEN
            v_strength := v_strength - v_decay_steps;
            v_decayed_at := v_decayed_at + (v_step_interval * v_decay_steps);
            IF v_strength <= 0 THEN
                v_mood := NULL;
                v_strength := 0;
                v_ack := false;
                v_since := NULL;
                v_decayed_at := NULL;
                v_eased_keys := '{}'::text[];
                v_mood_entry := NULL;
                v_mood_msg := NULL;
                v_mood_rev := NULL;
            END IF;
        END IF;
    END IF;

    -- The held mood has at most two short phrases. A mood that another one replaced or that easing ended keeps its own
    -- aside until it would have ended by itself; a withdrawn mood, or one past that time, keeps none.
    IF v_mood IS NOT NULL AND v_mood_entry IS NOT NULL THEN
        IF p_preserve_entry_id IS NOT NULL AND v_mood_entry = p_preserve_entry_id THEN
            v_about := NULLIF(btrim(p_preserve_about), '');
            v_expected := NULLIF(btrim(p_preserve_expected), '');
        ELSIF v_has_prev AND v_prev.mood_entry_id = v_mood_entry THEN
            v_about := v_prev.mood_about;
            v_expected := v_prev.mood_expected;
        ELSE
            DELETE FROM world.bond_displaced_phrases AS d
            WHERE d.entry_id = v_mood_entry
            RETURNING d.about, d.expected INTO v_about, v_expected;
        END IF;
    END IF;

    IF v_has_prev AND v_prev.mood_entry_id IS DISTINCT FROM v_mood_entry
       AND (v_prev.mood_about IS NOT NULL OR v_prev.mood_expected IS NOT NULL)
    THEN
        -- The replay never sets the time when an event before it now keeps this mood from starting.
        v_prev_ends_at := coalesce(v_prev_ends_at, v_prev.mood_decayed_at
            + v_step_interval * world.bond_strength_rank(v_prev.mood_strength));
        INSERT INTO world.bond_displaced_phrases (entry_id, agent_id, person_id, about, expected, ends_at)
        SELECT e.entry_id, p_agent_id, p_person_id, v_prev.mood_about, v_prev.mood_expected, v_prev_ends_at
        FROM world.bond_events AS e
        WHERE e.entry_id = v_prev.mood_entry_id AND e.state = 'active';
    END IF;

    DELETE FROM world.bond_displaced_phrases AS d
    USING world.bond_events AS e
    WHERE e.entry_id = d.entry_id
      AND d.agent_id = p_agent_id
      AND d.person_id = p_person_id
      AND (e.state = 'withdrawn' OR d.ends_at <= v_now);

    IF v_has_prev THEN
        UPDATE world.bonds
        SET affection_step = v_affection,
            last_affection_shift_at = v_last_aff_shift,
            mood_name = v_mood,
            mood_strength = world.bond_strength_word(v_strength),
            mood_about = v_about,
            mood_expected = v_expected,
            mood_acknowledged = v_ack,
            mood_since = v_since,
            mood_decayed_at = v_decayed_at,
            mood_eased_keys = v_eased_keys,
            mood_entry_id = v_mood_entry,
            mood_message_id = v_mood_msg,
            mood_source_revision = v_mood_rev,
            last_spoke_at = v_last_spoke,
            revision = v_prev.revision + 1,
            updated_at = v_now
        WHERE agent_id = p_agent_id AND person_id = p_person_id;
    ELSE
        INSERT INTO world.bonds (
            agent_id, person_id, affection_step, last_affection_shift_at,
            mood_name, mood_strength, mood_about, mood_expected, mood_acknowledged,
            mood_since, mood_decayed_at, mood_eased_keys, mood_entry_id,
            mood_message_id, mood_source_revision, last_spoke_at, revision, updated_at
        ) VALUES (
            p_agent_id, p_person_id, v_affection, v_last_aff_shift,
            v_mood, world.bond_strength_word(v_strength), v_about, v_expected, v_ack,
            v_since, v_decayed_at, v_eased_keys, v_mood_entry,
            v_mood_msg, v_mood_rev, v_last_spoke, 1, v_now
        );
    END IF;
END $$;
