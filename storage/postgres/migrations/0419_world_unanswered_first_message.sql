-- No answer to a message the agent sent first (lina#179). Whether that bothers the agent is read from its persona with
-- the display rule, and only for such an agent does the silence count for affection.
-- world.bond_set_reading takes two more answers. Three things are new in world.bond_recompute: the raised start named
-- below; the kind added to the NOT IN list, because a silence is not a time they spoke; and that silence, this one or a
-- long absence, does not count while affection is at the lowest step or one above it. The rest is the function of 0418.
-- A person's rule may also make moods of one agent start one word stronger. World keeps that beside the strength cap, and
-- each event keeps what held when it was written, as it keeps its cap, so a later replay gives the same mood.
-- world.bond_kinds.recovery_pace_days goes: nothing read it. The window alone says when a kind counts in full again.
-- Rollback, once no world.bond_events row has the kind: run the CREATE OR REPLACE statement of 0418;
--     DROP FUNCTION world.bond_set_reading(text, text, text, text[], text, text, text, boolean, boolean), then run the
--     CREATE FUNCTION, REVOKE and GRANT statements of 0416 for the old one;
--     DELETE FROM world.bond_kinds WHERE kind = 'first_message_unanswered';
--     ALTER TABLE world.bond_events DROP COLUMN strength_raised; DROP FUNCTION world.bond_moods_start_stronger();
--     ALTER TABLE world.agents DROP COLUMN minds_unanswered_first, DROP COLUMN moods_start_stronger;
--     ALTER TABLE world.bond_kinds ADD COLUMN recovery_pace_days integer NOT NULL DEFAULT 7 CHECK (recovery_pace_days > 0),
--     set the values 0358 lists, then ALTER COLUMN recovery_pace_days DROP DEFAULT.

ALTER TABLE world.agents
    ADD COLUMN minds_unanswered_first boolean NOT NULL DEFAULT false,
    ADD COLUMN moods_start_stronger boolean NOT NULL DEFAULT false;

CREATE FUNCTION world.bond_moods_start_stronger() RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce((SELECT a.moods_start_stronger FROM world.agents AS a
                     WHERE a.agent_id = public.lina_current_agent()), false);
$$;
REVOKE ALL ON FUNCTION world.bond_moods_start_stronger() FROM PUBLIC, lina_app;

-- Events of before keep the strength they had; only a new one asks the agent's rule.
ALTER TABLE world.bond_events ADD COLUMN strength_raised boolean NOT NULL DEFAULT false;
ALTER TABLE world.bond_events ALTER COLUMN strength_raised SET DEFAULT world.bond_moods_start_stronger();

ALTER TABLE world.bond_kinds DROP COLUMN recovery_pace_days;

INSERT INTO world.bond_kinds (
    kind, definition, source_origin, direction, initial_mood, initial_strength,
    habituation_window_days, is_easing, counts_for_affection, sets_acknowledged
) VALUES
    ('first_message_unanswered',
     'A message the agent sent first, not about work, passed its waiting window with no reply; recorded as an observed fact only.',
     'record_fact', 'down', NULL, NULL, 4, false, true, false);

DROP FUNCTION world.bond_set_reading(text, text, text, text[], text, text, text);
CREATE FUNCTION world.bond_set_reading(
    p_digest text,
    p_pace text,
    p_reveal text,
    p_covers text[],
    p_slip_sentence text,
    p_source text,
    p_strength_cap text,
    p_minds_unanswered_first boolean,
    p_moods_start_stronger boolean
) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
BEGIN
    UPDATE world.agents
    SET mood_pace = NULL,
        display_rule_source = NULL,
        mood_strength_cap = p_strength_cap,
        minds_unanswered_first = p_minds_unanswered_first,
        moods_start_stronger = p_moods_start_stronger,
        display_rule_digest = p_digest
    WHERE agent_id = v_agent AND deleted_at IS NULL;
    PERFORM world.bond_set_display_rule(p_pace, p_reveal, p_covers, p_slip_sentence, p_source);
END $$;
REVOKE ALL ON FUNCTION world.bond_set_reading(text, text, text, text[], text, text, text, boolean, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.bond_set_reading(text, text, text, text[], text, text, text, boolean, boolean) TO lina_app;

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
               e.source_revision, e.turn_id, e.strength_cap, e.strength_raised, e.source_origin,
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

        IF v_ev.kind NOT IN ('long_absence', 'no_answer', 'first_message_unanswered') THEN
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
            -- Raised before a repeat weakens it, so a repeat still starts below the first time.
            IF v_ev.strength_raised THEN
                v_start_rank := least(3, v_start_rank + 1);
            END IF;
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
            -- Silence does not count at the lowest step, where an agent does not write first, or one step above it.
            ELSIF v_ev.direction = 'down'
                  AND NOT (v_affection IN ('guarded', 'distant')
                           AND v_ev.kind IN ('long_absence', 'first_message_unanswered')) THEN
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

    -- Keep at most two short phrases only for the winning active mood entry; withdrawn/ended moods
    -- leave zero phrases behind.
    IF v_mood IS NOT NULL AND v_mood_entry IS NOT NULL THEN
        IF p_preserve_entry_id IS NOT NULL AND v_mood_entry = p_preserve_entry_id THEN
            v_about := NULLIF(btrim(p_preserve_about), '');
            v_expected := NULLIF(btrim(p_preserve_expected), '');
        ELSIF v_has_prev AND v_prev.mood_entry_id = v_mood_entry THEN
            v_about := v_prev.mood_about;
            v_expected := v_prev.mood_expected;
        END IF;
    END IF;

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
