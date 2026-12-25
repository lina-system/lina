-- Two kinds that only code writes (lina#568). A message the person says was misread eases the held mood by one step. A
-- long absence that began with a message the agent sent first leaves the agent lonely as any other, but the silence
-- itself is counted by first_message_unanswered (0419) or not at all, so it does not count for affection again.
-- In world.bond_recompute only the kind added to the NOT IN list is new. The rest is the function of 0419.
-- Rollback, once no world.bond_events row has either kind: run the CREATE OR REPLACE statement of 0419;
--     DELETE FROM world.bond_kinds WHERE kind IN ('misreading_cleared', 'absence_after_first_message').

INSERT INTO world.bond_kinds (
    kind, definition, source_origin, direction, initial_mood, initial_strength,
    habituation_window_days, is_easing, counts_for_affection, sets_acknowledged
) VALUES
    ('absence_after_first_message',
     'The long-absence threshold passed in a silence that holds a message the agent sent first; recorded as an observed fact only.',
     'record_fact', 'none', 'lonely', 'mild', 7, false, false, false),
    ('misreading_cleared',
     'The person said that one earlier message was read wrongly; recorded once for that message.',
     'record_fact', 'ease', NULL, NULL, 2, true, false, false);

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

        IF v_ev.kind NOT IN ('long_absence', 'absence_after_first_message', 'no_answer', 'first_message_unanswered') THEN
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
