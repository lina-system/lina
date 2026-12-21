-- Per-agent relationship bonds with the person, closed-list bond events, and persona display rules
-- (lina#179). Zero numeric scores exist on either table; writes go solely through SECURITY DEFINER
-- gate functions in the world schema, and source forgetting/correction withdraws dependent events
-- and recomputes bond state in the same transaction.
-- Rollback: DROP TRIGGER bonds_withdraw_on_message_correction ON talk.messages;
--     DROP TRIGGER bonds_withdraw_on_message_forget ON talk.messages;
--     DROP FUNCTION talk.bonds_on_message_correction(),
--         talk.bonds_on_message_forget(),
--         talk.lock_bond_message_source(text, bigint, text, boolean),
--         world.bond_withdraw_stale_message_revision(bigint, text, timestamptz),
--         world.bond_withdraw_message_sources(bigint[], timestamptz),
--         world.bond_set_display_rule(text, text, text[], text, text),
--         world.bond_apply_event(text, text, text, text, date, timestamptz, bigint, text, uuid, bigint, uuid, text, text, boolean, boolean, text),
--         world.bond_recompute(text, text, timestamptz, uuid, text, text),
--         world.bond_pace_interval(text),
--         world.bond_affection_shift(text, integer),
--         world.bond_strength_word(integer),
--         world.bond_strength_rank(text),
--         world.bond_valid_phrase(text),
--         world.bond_valid_covers(text[]);
--     DROP TABLE world.bond_events, world.bonds, world.bond_kinds;
--     ALTER TABLE world.agents
--         DROP COLUMN display_rule_source,
--         DROP COLUMN display_slip_sentence,
--         DROP COLUMN display_covers,
--         DROP COLUMN display_reveal,
--         DROP COLUMN mood_pace;

CREATE FUNCTION world.bond_valid_covers(p_covers text[]) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT p_covers IS NOT NULL
       AND NOT EXISTS (
           SELECT 1
           FROM unnest(p_covers) AS c
           WHERE c IS NULL
              OR c NOT IN ('suppress', 'deny', 'turn_back_to_work', 'play_it_down', 'show_it')
       );
$$;
REVOKE ALL ON FUNCTION world.bond_valid_covers(text[]) FROM PUBLIC, lina_app;

CREATE FUNCTION world.bond_valid_phrase(p_phrase text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT p_phrase IS NULL
        OR (
            char_length(btrim(p_phrase)) BETWEEN 1 AND 160
            AND p_phrase !~ '[[:cntrl:]]'
        );
$$;
REVOKE ALL ON FUNCTION world.bond_valid_phrase(text) FROM PUBLIC, lina_app;

-- Per-agent pace and display rule read once from the persona by the self refiner or overridden by
-- a fixed rule of that agent (#89). Columns stay NULL until explicitly set so no shared default
-- persona display rule is invented.
ALTER TABLE world.agents
    ADD COLUMN mood_pace text
        CHECK (mood_pace IS NULL OR mood_pace IN ('quick', 'steady', 'slow')),
    ADD COLUMN display_reveal text
        CHECK (display_reveal IS NULL OR display_reveal IN ('low', 'some', 'high')),
    ADD COLUMN display_covers text[]
        CHECK (display_covers IS NULL OR world.bond_valid_covers(display_covers)),
    ADD COLUMN display_slip_sentence text
        CHECK (display_slip_sentence IS NULL OR (char_length(btrim(display_slip_sentence)) BETWEEN 1 AND 400 AND display_slip_sentence !~ '[[:cntrl:]]')),
    ADD COLUMN display_rule_source text
        CHECK (display_rule_source IS NULL OR display_rule_source IN ('persona', 'fixed_rule'));

-- Closed-list table of admissible bond evidence kinds, owned by code. Every model reader receives
-- the one-line definitions from this single table; inadmissible sources (other_agent_post,
-- outside_life) are absent by design and rejected by FK.
CREATE TABLE world.bond_kinds (
    kind text PRIMARY KEY,
    definition text NOT NULL CHECK (btrim(definition) <> ''),
    source_origin text NOT NULL CHECK (source_origin IN ('record_fact', 'deriver_reading')),
    direction text NOT NULL CHECK (direction IN ('up', 'down', 'ease', 'none')),
    initial_mood text CHECK (initial_mood IS NULL OR initial_mood IN ('annoyed', 'hurt', 'lonely', 'glad', 'flustered')),
    initial_strength text CHECK (initial_strength IS NULL OR initial_strength IN ('mild', 'moderate', 'strong')),
    habituation_window_days integer NOT NULL CHECK (habituation_window_days > 0),
    recovery_pace_days integer NOT NULL CHECK (recovery_pace_days > 0),
    is_easing boolean NOT NULL,
    counts_for_affection boolean NOT NULL,
    sets_acknowledged boolean NOT NULL,
    CHECK ((initial_mood IS NULL) = (initial_strength IS NULL)),
    CHECK (NOT is_easing OR direction = 'ease'),
    CHECK (NOT sets_acknowledged OR is_easing),
    CHECK (NOT counts_for_affection OR direction IN ('up', 'down'))
);
ALTER TABLE world.bond_kinds ENABLE ROW LEVEL SECURITY;
CREATE POLICY bond_kinds_read ON world.bond_kinds FOR SELECT TO lina_app USING (true);
REVOKE ALL ON world.bond_kinds FROM PUBLIC, lina_app;
GRANT SELECT ON world.bond_kinds TO lina_app;

INSERT INTO world.bond_kinds (
    kind, definition, source_origin, direction, initial_mood, initial_strength,
    habituation_window_days, recovery_pace_days, is_easing, counts_for_affection, sets_acknowledged
) VALUES
    -- Five record facts (code-only; deriver readings naming these are refused).
    ('advice_passed_over',
     'A warning or recommendation the agent gave earlier was passed over and the warned-of problem later occurred.',
     'record_fact', 'down', 'annoyed', 'moderate', 4, 7, false, true, false),
    ('promise_put_off',
     'A commitment or scheduled promise the person made to the agent passed its agreed time without being kept.',
     'record_fact', 'down', 'annoyed', 'mild', 4, 7, false, true, false),
    ('no_answer',
     'A question the agent asked the person passed its waiting window with no reply; recorded as an observed fact only.',
     'record_fact', 'none', NULL, NULL, 4, 7, false, false, false),
    ('long_absence',
     'The elapsed time since the last conversation between the person and the agent crossed the long-absence threshold.',
     'record_fact', 'down', 'lonely', 'mild', 7, 14, false, true, false),
    ('work_done_together',
     'A shared goal worked on by the person and the agent reached the done state.',
     'record_fact', 'up', 'glad', 'mild', 3, 5, false, true, false),
    -- Message readings proposed by the inner deriver (#568).
    ('thanks',
     'The person thanked the agent for something specific it did.',
     'deriver_reading', 'up', 'glad', 'mild', 3, 5, false, true, false),
    ('praise',
     'The person praised the agent''s work, care, or judgement.',
     'deriver_reading', 'up', 'glad', 'mild', 3, 5, false, true, false),
    ('attending_to_liking',
     'The person noticed, remembered, or made space for something the agent likes.',
     'deriver_reading', 'up', 'glad', 'mild', 4, 7, false, true, false),
    ('repeated_dislike',
     'The person asked again for something the agent had already stated it dislikes.',
     'deriver_reading', 'down', 'annoyed', 'mild', 4, 7, false, true, false),
    ('teasing',
     'The person playfully teased the agent or put it on the spot in a light way, distinct from praise or rough words.',
     'deriver_reading', 'none', 'flustered', 'mild', 4, 7, false, false, false),
    ('rough_words',
     'The person spoke harshly, dismissively, or cruelly to the agent.',
     'deriver_reading', 'down', 'hurt', 'strong', 5, 10, false, true, false),
    ('acknowledgement',
     'The person specifically acknowledged what bothered the agent, naming the thing itself rather than offering a bare apology.',
     'deriver_reading', 'ease', NULL, NULL, 2, 3, true, false, true),
    ('making_up',
     'The person took a concrete step to make amends for what bothered the agent.',
     'deriver_reading', 'ease', NULL, NULL, 2, 3, true, false, true),
    ('fair_point',
     'Either side explicitly granted a valid part of the other''s point during a disagreement.',
     'deriver_reading', 'ease', NULL, NULL, 2, 3, true, false, false),
    ('bare_apology',
     'A short apology that names nothing specific; recorded as no mood-easing or affection event.',
     'deriver_reading', 'none', NULL, NULL, 2, 3, false, false, false),
    ('topic_stop',
     'The person asked to stop the current topic right now; not evidence of disliking the subject and no bond shift.',
     'deriver_reading', 'none', NULL, NULL, 2, 3, false, false, false);

-- One row per (agent_id, person_id). Holds qualitative steps and words only, never a score, and
-- at most two short plain phrases (mood_about, mood_expected) for the currently held mood.
CREATE TABLE world.bonds (
    agent_id text NOT NULL CHECK (btrim(agent_id) <> ''),
    person_id text NOT NULL DEFAULT 'owner' CHECK (btrim(person_id) <> ''),
    affection_step text NOT NULL DEFAULT 'steady'
        CHECK (affection_step IN ('distant', 'guarded', 'steady', 'warm', 'close')),
    last_affection_shift_at timestamptz,
    mood_name text
        CHECK (mood_name IS NULL OR mood_name IN ('annoyed', 'hurt', 'lonely', 'glad', 'flustered')),
    mood_strength text
        CHECK (mood_strength IS NULL OR mood_strength IN ('mild', 'moderate', 'strong')),
    mood_about text CHECK (world.bond_valid_phrase(mood_about)),
    mood_expected text CHECK (world.bond_valid_phrase(mood_expected)),
    mood_acknowledged boolean NOT NULL DEFAULT false,
    mood_since timestamptz,
    mood_decayed_at timestamptz,
    mood_eased_keys text[] NOT NULL DEFAULT '{}'::text[],
    mood_entry_id uuid,
    mood_message_id bigint,
    mood_source_revision text,
    last_spoke_at timestamptz,
    revision integer NOT NULL DEFAULT 1 CHECK (revision >= 1),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (agent_id, person_id),
    CHECK ((mood_name IS NULL) = (mood_strength IS NULL)),
    CHECK (mood_name IS NOT NULL OR (mood_about IS NULL AND mood_expected IS NULL AND NOT mood_acknowledged AND mood_since IS NULL AND mood_decayed_at IS NULL AND mood_entry_id IS NULL))
);
REVOKE ALL ON world.bonds FROM PUBLIC, lina_app;
GRANT SELECT ON world.bonds TO lina_app;
-- The DDL event trigger (0206) enables and forces RLS with lina_agent_rows on tables with agent_id.
ALTER POLICY lina_agent_rows ON world.bonds TO lina_app
    USING (agent_id = public.lina_current_agent())
    WITH CHECK (agent_id = public.lina_current_agent());

-- Provenance rows for each observed event. Stores no conversation text and no numeric score;
-- episode_key deduplicates repeats across sessions, relays, and restatements.
CREATE TABLE world.bond_events (
    entry_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL CHECK (btrim(agent_id) <> ''),
    person_id text NOT NULL DEFAULT 'owner' CHECK (btrim(person_id) <> ''),
    kind text NOT NULL REFERENCES world.bond_kinds (kind) ON DELETE RESTRICT,
    direction text NOT NULL CHECK (direction IN ('up', 'down', 'ease', 'none')),
    source_origin text NOT NULL CHECK (source_origin IN ('record_fact', 'deriver_reading')),
    episode_key text NOT NULL CHECK (btrim(episode_key) <> ''),
    observed_on date NOT NULL,
    occurred_at timestamptz NOT NULL,
    message_id bigint,
    source_revision text,
    goal_id uuid,
    taste_id bigint,
    turn_id uuid,
    strength_cap text CHECK (strength_cap IS NULL OR strength_cap IN ('mild', 'moderate', 'strong')),
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'withdrawn')),
    withdrawn_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((state = 'withdrawn') = (withdrawn_at IS NOT NULL))
);
CREATE UNIQUE INDEX bond_events_active_episode
    ON world.bond_events (agent_id, person_id, episode_key)
    WHERE state = 'active';
CREATE INDEX bond_events_pair_active_time
    ON world.bond_events (agent_id, person_id, occurred_at, entry_id)
    WHERE state = 'active';
CREATE INDEX bond_events_message_active
    ON world.bond_events (message_id)
    WHERE state = 'active' AND message_id IS NOT NULL;
REVOKE ALL ON world.bond_events FROM PUBLIC, lina_app;
GRANT SELECT ON world.bond_events TO lina_app;
ALTER POLICY lina_agent_rows ON world.bond_events TO lina_app
    USING (agent_id = public.lina_current_agent())
    WITH CHECK (agent_id = public.lina_current_agent());

CREATE FUNCTION world.bond_strength_rank(p_strength text) RETURNS integer
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE p_strength
        WHEN 'mild' THEN 1
        WHEN 'moderate' THEN 2
        WHEN 'strong' THEN 3
        ELSE 0
    END;
$$;
REVOKE ALL ON FUNCTION world.bond_strength_rank(text) FROM PUBLIC, lina_app;

CREATE FUNCTION world.bond_strength_word(p_rank integer) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE p_rank
        WHEN 1 THEN 'mild'
        WHEN 2 THEN 'moderate'
        WHEN 3 THEN 'strong'
        ELSE NULL
    END;
$$;
REVOKE ALL ON FUNCTION world.bond_strength_word(integer) FROM PUBLIC, lina_app;

CREATE FUNCTION world.bond_affection_shift(p_step text, p_delta integer) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE greatest(0, least(4,
        CASE p_step
            WHEN 'distant' THEN 0
            WHEN 'guarded' THEN 1
            WHEN 'steady' THEN 2
            WHEN 'warm' THEN 3
            WHEN 'close' THEN 4
            ELSE 2
        END + p_delta
    ))
        WHEN 0 THEN 'distant'
        WHEN 1 THEN 'guarded'
        WHEN 2 THEN 'steady'
        WHEN 3 THEN 'warm'
        ELSE 'close'
    END;
$$;
REVOKE ALL ON FUNCTION world.bond_affection_shift(text, integer) FROM PUBLIC, lina_app;

CREATE FUNCTION world.bond_pace_interval(p_pace text) RETURNS interval
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE coalesce(p_pace, 'steady')
        WHEN 'quick' THEN interval '6 hours'
        WHEN 'slow' THEN interval '24 hours'
        ELSE interval '12 hours'
    END;
$$;
REVOKE ALL ON FUNCTION world.bond_pace_interval(text) FROM PUBLIC, lina_app;

-- Deterministic replay over surviving active bond_events so forward application and source
-- withdrawal always produce the exact same state.
CREATE FUNCTION world.bond_recompute(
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
REVOKE ALL ON FUNCTION world.bond_recompute(text, text, timestamptz, uuid, text, text) FROM PUBLIC, lina_app;

-- Locks and verifies a cited talk.messages row matches the calling agent, is live (not forgotten),
-- and still carries the expected message_id:xmin revision before a bond event is admitted.
-- Same pattern as talk.lock_taste_message_source (0346_world_tastes.sql).
CREATE FUNCTION talk.lock_bond_message_source(
    p_agent_id text,
    p_message_id bigint,
    p_expected_revision text,
    p_require_owner boolean
) RETURNS boolean
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_ok boolean := false;
BEGIN
    IF p_message_id IS NULL THEN
        RETURN true;
    END IF;
    PERFORM 1
    FROM talk.messages AS m
    WHERE m.message_id = p_message_id
      AND m.agent_id = p_agent_id
    FOR SHARE;
    IF NOT FOUND THEN
        RETURN false;
    END IF;
    SELECT m.forgotten_at IS NULL
           AND (m.message_id::text || ':' || m.xmin::text) = btrim(coalesce(p_expected_revision, ''))
           AND (NOT p_require_owner OR m.speaker = 'owner')
      INTO v_ok
    FROM talk.messages AS m
    WHERE m.message_id = p_message_id
      AND m.agent_id = p_agent_id;
    RETURN coalesce(v_ok, false);
END $$;
REVOKE ALL ON FUNCTION talk.lock_bond_message_source(text, bigint, text, boolean) FROM PUBLIC, lina_app;

-- Sole write entry point for world.bonds and world.bond_events. Enforces closed vocabulary,
-- record-fact-vs-deriver-reading separation, no agent-caused or indirect events, and episode
-- deduplication.
CREATE FUNCTION world.bond_apply_event(
    p_person_id text,
    p_kind text,
    p_source_origin text,
    p_episode_key text,
    p_observed_on date,
    p_occurred_at timestamptz,
    p_message_id bigint,
    p_source_revision text,
    p_goal_id uuid,
    p_taste_id bigint,
    p_turn_id uuid,
    p_about_phrase text,
    p_expected_phrase text,
    p_agent_caused boolean,
    p_indirect boolean,
    p_strength_cap text
) RETURNS TABLE (
    outcome text,
    entry_id uuid,
    affection_step text,
    mood_name text,
    mood_strength text,
    mood_acknowledged boolean,
    revision integer
)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_person text := coalesce(NULLIF(btrim(p_person_id), ''), 'owner');
    v_ep text := btrim(coalesce(p_episode_key, ''));
    v_at timestamptz := coalesce(p_occurred_at, now());
    v_kind world.bond_kinds%ROWTYPE;
    v_existing_entry uuid;
    v_new_entry uuid;
    v_bond world.bonds%ROWTYPE;
    v_about text := NULLIF(btrim(p_about_phrase), '');
    v_expected text := NULLIF(btrim(p_expected_phrase), '');
    v_preserve_id uuid := NULL;
    v_preserve_about text := NULL;
    v_preserve_expected text := NULL;
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent scope is required'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_agent_caused THEN
        RAISE EXCEPTION 'agent-caused events are not admissible bond evidence'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_indirect THEN
        RAISE EXCEPTION 'indirect peer-relayed accounts cannot move bonds or moods'
            USING ERRCODE = 'check_violation';
    END IF;
    IF v_ep = '' THEN
        RAISE EXCEPTION 'episode_key must not be empty'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NOT world.bond_valid_phrase(v_about) OR NOT world.bond_valid_phrase(v_expected) THEN
        RAISE EXCEPTION 'bond phrases must be plain single-line phrases of at most 160 characters'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_strength_cap IS NOT NULL AND p_strength_cap NOT IN ('mild', 'moderate', 'strong') THEN
        RAISE EXCEPTION 'invalid strength_cap %', p_strength_cap
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT * INTO v_kind
    FROM world.bond_kinds AS k
    WHERE k.kind = p_kind;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'inadmissible bond event kind %', p_kind
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_source_origin IS DISTINCT FROM v_kind.source_origin THEN
        RAISE EXCEPTION 'bond event kind % requires source_origin %, got %',
            p_kind, v_kind.source_origin, p_source_origin
            USING ERRCODE = 'check_violation';
    END IF;
    IF v_kind.is_easing AND p_turn_id IS NULL AND p_message_id IS NULL THEN
        RAISE EXCEPTION 'easing bond events require turn_id or message_id'
            USING ERRCODE = 'check_violation';
    END IF;

    -- Lock any cited talk.messages row BEFORE taking the bond advisory lock so concurrent
    -- message forget/correction triggers acquire locks in the exact same order (zero deadlock).
    IF p_message_id IS NOT NULL THEN
        IF btrim(coalesce(p_source_revision, '')) = '' THEN
            RAISE EXCEPTION 'bond event citing message_id requires source_revision'
                USING ERRCODE = 'check_violation';
        END IF;
        IF NOT talk.lock_bond_message_source(
            v_agent,
            p_message_id,
            p_source_revision,
            v_kind.source_origin = 'deriver_reading'
        ) THEN
            RAISE EXCEPTION 'stale, forgotten, or unauthorized source message %', p_message_id
                USING ERRCODE = 'check_violation';
        END IF;
    END IF;

    -- Serialize mutations for this (agent, person) pair so episode dedupe and replay stay exact.
    PERFORM pg_advisory_xact_lock(hashtextextended(v_agent || E'\x1f' || v_person, 179));

    SELECT e.entry_id INTO v_existing_entry
    FROM world.bond_events AS e
    WHERE e.agent_id = v_agent
      AND e.person_id = v_person
      AND e.episode_key = v_ep
      AND e.state = 'active';
    IF FOUND THEN
        SELECT * INTO v_bond
        FROM world.bonds AS b
        WHERE b.agent_id = v_agent AND b.person_id = v_person;
        IF NOT FOUND THEN
            RETURN QUERY SELECT 'duplicate'::text, v_existing_entry, 'steady'::text,
                NULL::text, NULL::text, false, 0;
        ELSE
            RETURN QUERY SELECT 'duplicate'::text, v_existing_entry, v_bond.affection_step,
                v_bond.mood_name, v_bond.mood_strength, v_bond.mood_acknowledged, v_bond.revision;
        END IF;
        RETURN;
    END IF;

    INSERT INTO world.bond_events (
        agent_id, person_id, kind, direction, source_origin, episode_key,
        observed_on, occurred_at, message_id, source_revision, goal_id,
        taste_id, turn_id, strength_cap
    ) VALUES (
        v_agent, v_person, v_kind.kind, v_kind.direction, p_source_origin, v_ep,
        p_observed_on, v_at, p_message_id, p_source_revision, p_goal_id,
        p_taste_id, p_turn_id, p_strength_cap
    ) RETURNING world.bond_events.entry_id INTO v_new_entry;

    IF v_kind.initial_mood IS NOT NULL THEN
        v_preserve_id := v_new_entry;
        v_preserve_about := v_about;
        v_preserve_expected := v_expected;
    END IF;

    PERFORM world.bond_recompute(
        v_agent, v_person, v_at, v_preserve_id, v_preserve_about, v_preserve_expected
    );

    SELECT * INTO v_bond
    FROM world.bonds AS b
    WHERE b.agent_id = v_agent AND b.person_id = v_person;

    RETURN QUERY SELECT 'applied'::text, v_new_entry, v_bond.affection_step,
        v_bond.mood_name, v_bond.mood_strength, v_bond.mood_acknowledged, v_bond.revision;
END $$;
REVOKE ALL ON FUNCTION world.bond_apply_event(text, text, text, text, date, timestamptz, bigint, text, uuid, bigint, uuid, text, text, boolean, boolean, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.bond_apply_event(text, text, text, text, date, timestamptz, bigint, text, uuid, bigint, uuid, text, text, boolean, boolean, text) TO lina_app;

-- Updates the calling agent's own pace and display rule on world.agents.
-- A fixed_rule (#89) wins over a persona reading and cannot be overwritten by a later persona read.
CREATE FUNCTION world.bond_set_display_rule(
    p_pace text,
    p_reveal text,
    p_covers text[],
    p_slip_sentence text,
    p_source text
) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_persona text;
    v_cur_source text;
    v_slip text := NULLIF(btrim(p_slip_sentence), '');
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent scope is required'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_source IS NULL OR p_source NOT IN ('persona', 'fixed_rule') THEN
        RAISE EXCEPTION 'display_rule source must be persona or fixed_rule'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_pace IS NOT NULL AND p_pace NOT IN ('quick', 'steady', 'slow') THEN
        RAISE EXCEPTION 'invalid mood_pace %', p_pace
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_reveal IS NULL OR p_reveal NOT IN ('low', 'some', 'high') THEN
        RAISE EXCEPTION 'invalid display_reveal %', p_reveal
            USING ERRCODE = 'check_violation';
    END IF;
    IF NOT world.bond_valid_covers(p_covers) THEN
        RAISE EXCEPTION 'invalid display_covers'
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT persona, display_rule_source INTO v_persona, v_cur_source
    FROM world.agents
    WHERE agent_id = v_agent AND deleted_at IS NULL
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'unknown agent %', v_agent
            USING ERRCODE = 'check_violation';
    END IF;

    IF v_cur_source = 'fixed_rule' AND p_source = 'persona' THEN
        RETURN false;
    END IF;

    IF v_slip IS NOT NULL AND strpos(coalesce(v_persona, ''), v_slip) = 0 THEN
        RAISE EXCEPTION 'slip sentence must appear verbatim in the agent persona'
            USING ERRCODE = 'check_violation';
    END IF;

    UPDATE world.agents
    SET mood_pace = coalesce(p_pace, mood_pace),
        display_reveal = p_reveal,
        display_covers = p_covers,
        display_slip_sentence = v_slip,
        display_rule_source = p_source
    WHERE agent_id = v_agent;

    RETURN true;
END $$;
REVOKE ALL ON FUNCTION world.bond_set_display_rule(text, text, text[], text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.bond_set_display_rule(text, text, text[], text, text) TO lina_app;

CREATE FUNCTION world.bond_withdraw_message_sources(
    p_message_ids bigint[],
    p_at timestamptz
) RETURNS integer
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_pair record;
    v_count integer := 0;
BEGIN
    IF p_message_ids IS NULL OR cardinality(p_message_ids) = 0 THEN
        RETURN 0;
    END IF;

    CREATE TEMP TABLE IF NOT EXISTS _bond_affected_pairs (
        agent_id text NOT NULL,
        person_id text NOT NULL
    ) ON COMMIT DROP;
    TRUNCATE _bond_affected_pairs;

    WITH withdrawn AS (
        UPDATE world.bond_events
        SET state = 'withdrawn',
            withdrawn_at = v_at
        WHERE state = 'active'
          AND message_id = ANY(p_message_ids)
        RETURNING agent_id, person_id
    )
    INSERT INTO _bond_affected_pairs (agent_id, person_id)
    SELECT DISTINCT agent_id, person_id FROM withdrawn;

    GET DIAGNOSTICS v_count = ROW_COUNT;

    FOR v_pair IN SELECT agent_id, person_id FROM _bond_affected_pairs LOOP
        PERFORM pg_advisory_xact_lock(hashtextextended(v_pair.agent_id || E'\x1f' || v_pair.person_id, 179));
        PERFORM world.bond_recompute(v_pair.agent_id, v_pair.person_id, v_at, NULL, NULL, NULL);
    END LOOP;
    RETURN v_count;
END $$;
REVOKE ALL ON FUNCTION world.bond_withdraw_message_sources(bigint[], timestamptz) FROM PUBLIC, lina_app;

CREATE FUNCTION world.bond_withdraw_stale_message_revision(
    p_message_id bigint,
    p_new_revision text,
    p_at timestamptz
) RETURNS integer
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_pair record;
    v_count integer := 0;
BEGIN
    CREATE TEMP TABLE IF NOT EXISTS _bond_affected_pairs (
        agent_id text NOT NULL,
        person_id text NOT NULL
    ) ON COMMIT DROP;
    TRUNCATE _bond_affected_pairs;

    WITH withdrawn AS (
        UPDATE world.bond_events
        SET state = 'withdrawn',
            withdrawn_at = v_at
        WHERE state = 'active'
          AND message_id = p_message_id
          AND source_revision IS DISTINCT FROM p_new_revision
        RETURNING agent_id, person_id
    )
    INSERT INTO _bond_affected_pairs (agent_id, person_id)
    SELECT DISTINCT agent_id, person_id FROM withdrawn;

    GET DIAGNOSTICS v_count = ROW_COUNT;

    FOR v_pair IN SELECT agent_id, person_id FROM _bond_affected_pairs LOOP
        PERFORM pg_advisory_xact_lock(hashtextextended(v_pair.agent_id || E'\x1f' || v_pair.person_id, 179));
        PERFORM world.bond_recompute(v_pair.agent_id, v_pair.person_id, v_at, NULL, NULL, NULL);
    END LOOP;
    RETURN v_count;
END $$;
REVOKE ALL ON FUNCTION world.bond_withdraw_stale_message_revision(bigint, text, timestamptz) FROM PUBLIC, lina_app;

-- Triggers in schema talk call world.* functions (same pattern as 0346_world_tastes.sql).
CREATE FUNCTION talk.bonds_on_message_forget() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM world.bond_withdraw_message_sources(ARRAY[NEW.message_id], NEW.forgotten_at);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.bonds_on_message_forget() FROM PUBLIC, lina_app;
CREATE TRIGGER bonds_withdraw_on_message_forget
    AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION talk.bonds_on_message_forget();

CREATE FUNCTION talk.bonds_on_message_correction() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM world.bond_withdraw_stale_message_revision(
        NEW.message_id,
        NEW.message_id::text || ':' || NEW.xmin::text,
        now()
    );
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.bonds_on_message_correction() FROM PUBLIC, lina_app;
CREATE TRIGGER bonds_withdraw_on_message_correction
    AFTER UPDATE OF content ON talk.messages
    FOR EACH ROW WHEN (OLD.content IS DISTINCT FROM NEW.content AND NEW.forgotten_at IS NULL)
    EXECUTE FUNCTION talk.bonds_on_message_correction();
