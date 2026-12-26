-- Cognition owns what a record means to an agent: affection and mood toward the person, friendship as each agent feels
-- it, and tastes. World keeps what happened: events, observations, posts, whereabouts and the switch (lina#3069).
--
-- A table with one owner moves with SET SCHEMA: rows, keys, checks, indexes, triggers, policies and grants go with it. A
-- body kept as text does not, so each function that names a moved table is restated. The three taste tables held tastes
-- and whereabouts, so their rows are copied into one set of tables for each owner. Ids, times, revisions and sources stay
-- as stored, and the originals are dropped only after the counts and digests of both halves equal theirs.
--
-- Rollback: restore the backup taken before the upgrade. To rebuild the old layout by hand, move the tables and functions
-- back to world, recreate the three taste tables from 0206, 0346, 0423 and 0425, copy both halves into them, and restate the
-- functions below from 0339, 0340, 0346, 0355, 0423, 0425, 0427, 0439, 0448 and 0453.

-- Every table here forces row security. A role it applies to would copy and count only the rows it may see; with this
-- setting the statement fails instead.
SET LOCAL row_security = off;

LOCK TABLE world.tastes, world.taste_evidence, world.taste_events IN ACCESS EXCLUSIVE MODE;

-- Affection, mood and friendship.

ALTER TABLE world.bonds SET SCHEMA memory;
ALTER TABLE world.bond_events SET SCHEMA memory;
ALTER TABLE world.bond_kinds SET SCHEMA memory;
ALTER TABLE world.friendships SET SCHEMA memory;
ALTER TABLE world.friendship_events SET SCHEMA memory;
ALTER TABLE world.taste_voice_measurements SET SCHEMA memory;

ALTER FUNCTION world.bond_apply_event(text, text, text, text, date, timestamptz, bigint, text, uuid, bigint, uuid, text, text, boolean, boolean, text) SET SCHEMA memory;
ALTER FUNCTION world.bond_recompute(text, text, timestamptz, uuid, text, text) SET SCHEMA memory;
ALTER FUNCTION world.bond_lock_pair(text) SET SCHEMA memory;
ALTER FUNCTION world.bond_persons(text) SET SCHEMA memory;
ALTER FUNCTION world.bond_remove_quotes(text, text) SET SCHEMA memory;
ALTER FUNCTION world.bond_without_quotes(text, text) SET SCHEMA memory;
ALTER FUNCTION world.bond_valid_phrase(text) SET SCHEMA memory;
ALTER FUNCTION world.bond_strength_rank(text) SET SCHEMA memory;
ALTER FUNCTION world.bond_strength_word(integer) SET SCHEMA memory;
ALTER FUNCTION world.bond_affection_shift(text, integer) SET SCHEMA memory;
ALTER FUNCTION world.bond_pace_interval(text) SET SCHEMA memory;
ALTER FUNCTION world.erase_withheld_mood(text, bigint[], timestamptz, text[], text[], text[]) SET SCHEMA memory;
-- It checks the sources of tastes from before 0346, and no whereabouts are that old.
ALTER FUNCTION world.taste_check_evidence() SET SCHEMA memory;
ALTER FUNCTION world.recompute_friendship(text, text, timestamptz) SET SCHEMA memory;

-- The pace is a setting of the agent's identity, which stays in world.agents.
CREATE FUNCTION world.mood_pace_of(p_agent_id text)
 RETURNS text
 LANGUAGE sql
 STABLE SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
    SELECT a.mood_pace FROM world.agents AS a WHERE a.agent_id = p_agent_id;
$function$;

CREATE OR REPLACE FUNCTION memory.bond_recompute(p_agent_id text, p_person_id text, p_now timestamp with time zone, p_preserve_entry_id uuid, p_preserve_about text, p_preserve_expected text)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_step_interval interval;
    v_prev memory.bonds%ROWTYPE;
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
    v_step_interval := memory.bond_pace_interval(world.mood_pace_of(p_agent_id));
    v_step_sec := extract(epoch FROM v_step_interval);

    SELECT * INTO v_prev
    FROM memory.bonds
    WHERE agent_id = p_agent_id AND person_id = p_person_id
    FOR UPDATE;
    v_has_prev := FOUND;

    FOR v_ev IN
        SELECT e.entry_id, e.kind, e.observed_on, e.occurred_at, e.message_id,
               e.source_revision, e.turn_id, e.strength_cap, e.strength_raised, e.source_origin,
               k.direction, k.initial_mood, k.initial_strength,
               k.habituation_window_days, k.is_easing, k.counts_for_affection,
               k.sets_acknowledged
        FROM memory.bond_events AS e
        JOIN memory.bond_kinds AS k ON k.kind = e.kind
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
            v_start_rank := memory.bond_strength_rank(v_ev.initial_strength);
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
                v_cap_rank := memory.bond_strength_rank(v_ev.strength_cap);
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
                    v_affection := memory.bond_affection_shift(v_affection, 1);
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
                    v_affection := memory.bond_affection_shift(v_affection, -1);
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
        UPDATE memory.bonds
        SET affection_step = v_affection,
            last_affection_shift_at = v_last_aff_shift,
            mood_name = v_mood,
            mood_strength = memory.bond_strength_word(v_strength),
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
        INSERT INTO memory.bonds (
            agent_id, person_id, affection_step, last_affection_shift_at,
            mood_name, mood_strength, mood_about, mood_expected, mood_acknowledged,
            mood_since, mood_decayed_at, mood_eased_keys, mood_entry_id,
            mood_message_id, mood_source_revision, last_spoke_at, revision, updated_at
        ) VALUES (
            p_agent_id, p_person_id, v_affection, v_last_aff_shift,
            v_mood, memory.bond_strength_word(v_strength), v_about, v_expected, v_ack,
            v_since, v_decayed_at, v_eased_keys, v_mood_entry,
            v_mood_msg, v_mood_rev, v_last_spoke, 1, v_now
        );
    END IF;
END $function$;

CREATE OR REPLACE FUNCTION memory.bond_apply_event(p_person_id text, p_kind text, p_source_origin text, p_episode_key text, p_observed_on date, p_occurred_at timestamp with time zone, p_message_id bigint, p_source_revision text, p_goal_id uuid, p_taste_id bigint, p_turn_id uuid, p_about_phrase text, p_expected_phrase text, p_agent_caused boolean, p_indirect boolean, p_strength_cap text)
 RETURNS TABLE(outcome text, entry_id uuid, affection_step text, mood_name text, mood_strength text, mood_acknowledged boolean, revision integer)
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_agent text := public.lina_current_agent();
    v_person text := coalesce(NULLIF(btrim(p_person_id), ''), 'owner');
    v_ep text := btrim(coalesce(p_episode_key, ''));
    v_at timestamptz := coalesce(p_occurred_at, now());
    v_kind memory.bond_kinds%ROWTYPE;
    v_existing_entry uuid;
    v_new_entry uuid;
    v_bond memory.bonds%ROWTYPE;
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
    IF NOT memory.bond_valid_phrase(v_about) OR NOT memory.bond_valid_phrase(v_expected) THEN
        RAISE EXCEPTION 'bond phrases must be plain single-line phrases of at most 160 characters'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_strength_cap IS NOT NULL AND p_strength_cap NOT IN ('mild', 'moderate', 'strong') THEN
        RAISE EXCEPTION 'invalid strength_cap %', p_strength_cap
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT * INTO v_kind
    FROM memory.bond_kinds AS k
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
    FROM memory.bond_events AS e
    WHERE e.agent_id = v_agent
      AND e.person_id = v_person
      AND e.episode_key = v_ep
      AND e.state = 'active';
    IF FOUND THEN
        SELECT * INTO v_bond
        FROM memory.bonds AS b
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

    INSERT INTO memory.bond_events (
        agent_id, person_id, kind, direction, source_origin, episode_key,
        observed_on, occurred_at, message_id, source_revision, goal_id,
        taste_id, turn_id, strength_cap
    ) VALUES (
        v_agent, v_person, v_kind.kind, v_kind.direction, p_source_origin, v_ep,
        p_observed_on, v_at, p_message_id, p_source_revision, p_goal_id,
        p_taste_id, p_turn_id, p_strength_cap
    ) RETURNING memory.bond_events.entry_id INTO v_new_entry;

    IF v_kind.initial_mood IS NOT NULL THEN
        v_preserve_id := v_new_entry;
        v_preserve_about := v_about;
        v_preserve_expected := v_expected;
    END IF;

    PERFORM memory.bond_recompute(
        v_agent, v_person, v_at, v_preserve_id, v_preserve_about, v_preserve_expected
    );

    SELECT * INTO v_bond
    FROM memory.bonds AS b
    WHERE b.agent_id = v_agent AND b.person_id = v_person;

    RETURN QUERY SELECT 'applied'::text, v_new_entry, v_bond.affection_step,
        v_bond.mood_name, v_bond.mood_strength, v_bond.mood_acknowledged, v_bond.revision;
END $function$;

CREATE OR REPLACE FUNCTION memory.bond_persons(p_agent_id text)
 RETURNS SETOF text
 LANGUAGE sql
 STABLE SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
    SELECT person_id FROM memory.bonds WHERE agent_id = p_agent_id;
$function$;

CREATE OR REPLACE FUNCTION memory.bond_remove_quotes(p_agent_id text, p_source text)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    -- The new revision makes an appraisal that has read the old phrase start again.
    UPDATE memory.bonds
    SET mood_about = memory.bond_without_quotes(mood_about, p_source),
        mood_expected = memory.bond_without_quotes(mood_expected, p_source),
        revision = revision + 1,
        updated_at = now()
    WHERE agent_id = p_agent_id
      AND num_nonnulls(mood_about, mood_expected) > 0
      AND (
          memory.bond_without_quotes(mood_about, p_source) IS DISTINCT FROM mood_about
          OR memory.bond_without_quotes(mood_expected, p_source) IS DISTINCT FROM mood_expected
      );
END $function$;

CREATE OR REPLACE FUNCTION memory.erase_withheld_mood(agent text, messages bigint[], since timestamp with time zone, gone text[], marks text[], wide text[])
 RETURNS void
 LANGUAGE sql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
    UPDATE memory.bonds AS b
    SET mood_about = q.about, mood_expected = q.expected, revision = b.revision + 1, updated_at = now()
    FROM (SELECT o.person_id,
              CASE WHEN talk.erase_in_text(o.mood_about, w.texts, w.names) = o.mood_about THEN o.mood_about END AS about,
              CASE WHEN talk.erase_in_text(o.mood_expected, w.texts, w.names) = o.mood_expected THEN o.mood_expected END AS expected
          FROM memory.bonds AS o LEFT JOIN memory.bond_events AS e ON e.entry_id = o.mood_entry_id,
              LATERAL (SELECT gone, marks WHERE o.mood_message_id = ANY (messages)
                  UNION ALL SELECT wide, '{}' WHERE o.mood_message_id = ANY (messages) IS NOT TRUE AND e.created_at >= since) AS w(texts, names)
          WHERE o.agent_id = agent) AS q
    WHERE b.agent_id = agent AND b.person_id = q.person_id AND (b.mood_about, b.mood_expected) IS DISTINCT FROM (q.about, q.expected);
$function$;

CREATE OR REPLACE FUNCTION memory.remove_inner_note_quotes(p_agent_id text, p_holder text, p_source text)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_said constant jsonb := (
        SELECT jsonb_object_agg(k.key, NULL) FROM unnest(memory.inner_quote_keys(p_source, true)) AS k (key)
    );
BEGIN
    -- The new revision makes an appraisal that has read the old words start again.
    UPDATE memory.inner_notes AS n
    SET felt = q.felt,
        plain_unsaid = q.plain_unsaid,
        held = q.held,
        revision = n.revision + 1
    FROM (
        SELECT o.note_id,
               coalesce(memory.bond_without_quotes(o.felt, p_source), '') AS felt,
               coalesce(memory.bond_without_quotes(o.plain_unsaid, p_source), '') AS plain_unsaid,
               coalesce(memory.bond_without_quotes(o.held, p_source), '') AS held
        FROM memory.inner_notes AS o
        WHERE o.agent_id = p_agent_id AND o.holder = p_holder AND o.state <> 'withdrawn'
          AND v_said ?| memory.inner_quote_keys(concat_ws(E'\n', o.felt, o.plain_unsaid, o.held), false)
    ) AS q
    WHERE n.note_id = q.note_id
      AND (n.felt, n.plain_unsaid, n.held) IS DISTINCT FROM (q.felt, q.plain_unsaid, q.held);

    -- A receipt holds one line for each text of the note. One with no words left goes.
    WITH kept AS (
        SELECT r.turn_id, r.inner_id, r.words AS before, (
            SELECT string_agg(l.line, E'\n' ORDER BY l.n)
            FROM (
                SELECT memory.bond_without_quotes(s.line, p_source) AS line, s.n
                FROM string_to_table(r.words, E'\n') WITH ORDINALITY AS s (line, n)
            ) AS l
            WHERE l.line <> ''
        ) AS words
        FROM memory.reads AS r
        WHERE r.agent_id = p_agent_id AND r.holder = p_holder AND r.via = 'inner'
          AND v_said ?| memory.inner_quote_keys(r.words, false)
    ), emptied AS (
        DELETE FROM memory.reads AS r USING kept AS k
        WHERE r.via = 'inner' AND r.turn_id = k.turn_id AND r.inner_id = k.inner_id AND k.words IS NULL
    )
    UPDATE memory.reads AS r
    SET words = k.words
    FROM kept AS k
    WHERE r.via = 'inner' AND r.turn_id = k.turn_id AND r.inner_id = k.inner_id AND k.words <> k.before;
END $function$;

CREATE OR REPLACE FUNCTION talk.bonds_on_message_gone()
 RETURNS trigger
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_person text;
BEGIN
    FOR v_person IN
        SELECT p.person_id FROM memory.bond_persons(OLD.agent_id) AS p (person_id)
        UNION
        SELECT p.person_id FROM memory.inner_note_persons(OLD.agent_id) AS p (person_id)
        ORDER BY person_id
    LOOP
        PERFORM pg_advisory_xact_lock(hashtextextended(OLD.agent_id || E'\x1f' || v_person, 179));
    END LOOP;
    PERFORM memory.bond_remove_quotes(OLD.agent_id, OLD.content);
    RETURN NULL;
END $function$;

CREATE OR REPLACE FUNCTION talk.erase_withheld(turn uuid, keep_lines boolean DEFAULT false)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    scopes text[];
    gone text[];
    marks text[];
    wide text[];
    ended talk.turns;
    own bigint[];
    copied record;
    -- When the transaction that brought the person's first message of the turn began.
    heard timestamptz;
    -- The prompt writes a rule on one line: one_line in core/src/platform/text.rs.
    spaces CONSTANT text := '[\s\u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+';
    -- What the core reads back of its own rows: enum words, addresses and keys. Every other string is text.
    native_fixed CONSTANT text := '^[.](?:(?:input[.])?parts[.](?:type|kind|media_type|sha256|data|image_url)|input[.]client|kind[.](?:how|what)|desk_source'
        || '|source|dispatch|request_ref)$';
    question_fixed CONSTANT text := '^[.](?:kind|version|code|secret|act[.]key)$';
    push_fixed CONSTANT text := '^[.](?:type|tag|kind|target|navigate|interruptionLevel)$';
    -- The section of a prompt that core/src/memory/habits.rs writes, one line for each habit.
    habits CONSTANT text := '\n\n## Habits from repeated corrections(?:\n[^\n]+)*';
    notice_fixed CONSTANT text := '^[.](?:conversation|message|channel|machine|code|action|tools[.](?:tool|kind))$';
BEGIN
    -- Statements first and the longest first, so one that holds another goes whole.
    SELECT array_agg(w.value ORDER BY w.mark IS NULL, char_length(w.value) DESC, w.value),
        array_agg(w.mark ORDER BY w.mark IS NULL, char_length(w.value) DESC, w.value)
    INTO gone, marks
    FROM (SELECT o.value, min('[not kept: ' || o.scope || ']') FILTER (WHERE o.reach = 'statement') AS mark
          FROM talk.withheld AS o WHERE o.turn_id = erase_withheld.turn GROUP BY o.value, o.reach = 'statement') AS w;
    IF gone IS NULL THEN
        RETURN;
    END IF;
    scopes := ARRAY(SELECT DISTINCT w.scope FROM talk.withheld AS w WHERE w.turn_id = erase_withheld.turn AND w.reach = 'statement');
    wide := ARRAY(SELECT w.value FROM talk.withheld AS w WHERE w.turn_id = erase_withheld.turn AND w.reach = 'wide'
                  GROUP BY w.value ORDER BY char_length(w.value) DESC, w.value);
    SELECT t.* INTO ended FROM talk.turns AS t WHERE t.turn_id = erase_withheld.turn;

    own := ARRAY(SELECT m.message_id FROM talk.messages AS m WHERE m.turn_id = ended.turn_id);

    PERFORM memory.erase_withheld_sources(own, wide);
    -- These two find their rows by the messages as they stand. A turn that began meanwhile was told a rule and keeps it in its
    -- prompt; a card's answer is also kept by the call that asked.
    FOR copied IN
        SELECT * FROM memory.erase_withheld_rules(ended.agent_id, ended.created_at,
            ARRAY(SELECT m.uid FROM talk.messages AS m WHERE m.turn_id = ended.turn_id AND m.role = 'user'), scopes, gone, marks)
    LOOP
        UPDATE talk.conversations AS c
        SET system_prompt = replace(replace(c.system_prompt, copied.statement, copied.rest),
                btrim(regexp_replace(copied.statement, spaces, ' ', 'g')), btrim(regexp_replace(copied.rest, spaces, ' ', 'g'))), stale = true,
            prompt_rules = replace(c.prompt_rules::text, to_jsonb(copied.statement)::text, to_jsonb(copied.rest)::text)::jsonb
        WHERE c.prompt_rules @> jsonb_build_array(jsonb_build_object('rule_id', copied.rule_id, 'version', copied.version));
    END LOOP;
    -- A habit quotes the turn's correction in the prompt of any conversation of the agent. The quote may be cut inside a value,
    -- so the section goes whole. No live habit has the line left in its place, so a chat and a goal both render the prompt again
    -- before they use it (section_is_fresh in core/src/memory/habits.rs); a goal does not read `stale`.
    IF memory.corrects_work(ended.agent_id, ARRAY(SELECT m.uid FROM talk.messages AS m WHERE m.turn_id = ended.turn_id)) THEN
        UPDATE talk.conversations AS c
        SET system_prompt = regexp_replace(c.system_prompt, habits, E'\n\n## Habits from repeated corrections\n- [not kept]'), stale = true
        WHERE c.agent_id = ended.agent_id AND c.system_prompt ~ habits;
    END IF;
    SELECT min(m.ts) INTO heard FROM talk.messages AS m WHERE m.turn_id = ended.turn_id AND m.role = 'user' AND m.speaker = 'owner';
    FOR copied IN
        SELECT * FROM goals.erase_withheld_answers(ended.agent_id, ended.conversation_id, heard,
            (SELECT coalesce(jsonb_agg(jsonb_build_object('content', m.content, 'native', m.native)), '[]') FROM talk.messages AS m
             WHERE m.turn_id = ended.turn_id AND m.role = 'user'), scopes, gone, marks)
    LOOP
        UPDATE talk.tool_calls AS c SET answer = talk.without_withheld(c.answer, scopes, gone, marks)
        WHERE starts_with(copied.once_key, 'question:' || c.conversation_id || ':') AND c.question ->> 'version' = split_part(copied.once_key, ':', 4) AND c.answered_at >= heard
            AND c.answer <> ALL (copied.offered);
    END LOOP;
    UPDATE talk.message_parts AS p SET content = talk.erase_in_text(p.content, gone, marks)
    FROM talk.messages AS m WHERE m.message_id = p.message_id AND m.turn_id = ended.turn_id;
    -- All in ascending order, as an appraisal and a forget lock them, and before the first change: its trigger locks a habit
    -- (0448), and a call that joins one locks the message before the habit.
    PERFORM FROM talk.messages AS m WHERE m.message_id = ANY (own) ORDER BY m.message_id FOR NO KEY UPDATE;
    FOR copied IN
        SELECT o.message_id, CASE WHEN o.native ? 'quoted' THEN talk.erase_in_digest(o.content, o.native -> 'quoted', gone, marks)
                ELSE talk.erase_in_text(coalesce(o.content, ''), gone, marks) END AS content,
            talk.erase_in_json(o.tool_calls, gone, marks, '^[.]type$') AS tool_calls, talk.erase_in_json(o.native, gone, marks, native_fixed) AS native
        FROM talk.messages AS o WHERE o.turn_id = ended.turn_id AND o.forgotten_at IS NULL ORDER BY o.message_id
    LOOP
        UPDATE talk.messages AS m
        SET content = copied.content,
            content_sha256 = encode(sha256(convert_to(copied.content, 'UTF8')), 'hex'),
            tool_calls = copied.tool_calls,
            native = CASE WHEN copied.native ? 'quoted' AND m.content IS DISTINCT FROM copied.content THEN jsonb_set(copied.native, '{quoted}', '[]')
                ELSE copied.native END
        WHERE m.message_id = copied.message_id
            AND (m.content, m.tool_calls, m.native) IS DISTINCT FROM (copied.content, copied.tool_calls, copied.native);
    END LOOP;
    -- An appraisal locks the messages it read and then the pair of agent and person. Taken here in that order, as a forget does
    -- (0420), the lock shows every note and mood phrase it stored, and one that comes later finds the new revisions.
    PERFORM pg_advisory_xact_lock(hashtextextended(ended.agent_id || E'\x1f' || p.person_id, 179))
    FROM (SELECT * FROM memory.bond_persons(ended.agent_id) UNION SELECT * FROM memory.inner_note_persons(ended.agent_id) ORDER BY 1) AS p(person_id);
    PERFORM memory.erase_withheld_notes(ended.agent_id, c.holder, own, ended.created_at, gone, marks, wide)
    FROM talk.conversations AS c WHERE c.conversation_id = ended.conversation_id;
    PERFORM memory.erase_withheld_mood(ended.agent_id, own, ended.created_at, gone, marks, wide);
    DELETE FROM talk.session_lines AS l WHERE l.conversation_id = ended.conversation_id AND NOT erase_withheld.keep_lines;
    UPDATE talk.conversations AS c SET stale = true WHERE c.conversation_id = ended.conversation_id;

    UPDATE talk.turns AS t SET error = talk.erase_in_text(t.error, gone, marks)
    WHERE t.turn_id = ended.turn_id AND t.error IS NOT NULL;
    UPDATE talk.tool_calls AS c
    SET question = talk.erase_in_json(c.question, gone, marks, question_fixed
            || CASE WHEN c.question ->> 'kind' = 'approval' THEN '|^[.]options$' ELSE '' END), answer = talk.erase_in_text(c.answer, gone, marks)
    WHERE c.turn_id = ended.turn_id AND (c.question IS NOT NULL OR c.answer IS NOT NULL);
    UPDATE talk.calculations AS c
    SET inputs = talk.erase_in_json(c.inputs, gone, marks, '^[.](?:link|sources)$'), value = talk.erase_in_text(c.value, gone, marks)
    WHERE c.turn_id = ended.turn_id;
    UPDATE talk.figure_checks AS f
    SET figure = talk.erase_in_text(f.figure, gone, marks), link = talk.erase_in_text(f.link, gone, marks),
        resolved_link = talk.erase_in_text(f.resolved_link, gone, marks),
        answer_value = talk.erase_in_text(f.answer_value, gone, marks),
        source_value = talk.erase_in_text(f.source_value, gone, marks), reason = talk.erase_in_text(f.reason, gone, marks)
    WHERE f.turn_id = ended.turn_id;
    UPDATE talk.notices AS n
    SET data = talk.erase_in_json(n.data, wide, '{}', notice_fixed), sentence = talk.erase_in_text(n.sentence, wide, '{}')
    WHERE n.agent = ended.agent_id AND n.at >= ended.created_at AND cardinality(wide) > 0;
    -- The message that brings a notice to the person's devices.
    UPDATE public.outgoing AS o SET title = talk.erase_in_text(o.title, wide, '{}'), body = talk.erase_in_text(o.body, wide, '{}')
    FROM talk.notices AS n
    WHERE o.item_kind = 'notice' AND o.item_id = n.notice_id::text AND n.agent = ended.agent_id AND n.at >= ended.created_at
        AND cardinality(wide) > 0;
    UPDATE public.pushes AS p SET message = talk.erase_in_json(p.message::jsonb, wide, '{}', push_fixed)::text
    FROM talk.notices AS n
    WHERE p.tag = 'notice:' || n.notice_id AND n.agent = ended.agent_id AND n.at >= ended.created_at AND cardinality(wide) > 0;
    -- The request of a message that joined the running turn is filed under that message's own id.
    PERFORM goals.erase_withheld_requests(ended.turn_id || ARRAY(
        SELECT substring(m.uid FROM ':([0-9a-f]{32})$')::uuid FROM talk.messages AS m
        WHERE m.turn_id = ended.turn_id AND m.role = 'user' AND m.uid ~ ':[0-9a-f]{32}$'), scopes, gone, marks);
    -- A detached job started with the value may still answer with it, and nothing is left to know the value by. A stop
    -- cancels the job before its turn ends, while a call of its engine can still be under way.
    UPDATE talk.background_jobs AS j
    SET state = CASE WHEN j.state IN ('running', 'observed', 'queued', 'cancelled') THEN 'stale' ELSE j.state END,
        label = talk.erase_in_text(j.label, gone, marks), result_text = NULL, error_text = NULL
    WHERE j.origin_turn_id = ended.turn_id;
    DELETE FROM talk.withheld AS w WHERE w.turn_id = ended.turn_id;
END $function$;

CREATE OR REPLACE FUNCTION memory.recompute_friendship(p_agent_id text, p_peer_agent_id text, p_at timestamp with time zone)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_shared_keys text[];
    v_direct_count integer;
    v_work_count integer;
    v_indirect_count integer;
    v_closer integer;
    v_cooler integer;
    v_net integer;
    v_stance text;
    v_last_event_id uuid;
    v_last_obs_id uuid;
    v_last_note text;
    v_last_at timestamptz;
    v_existing_rev integer;
    v_has_row boolean;
BEGIN
    -- Serialize recomputations per directional pair before reading provenance rows so a concurrent
    -- withdrawal cannot commit between aggregation and write-back (restoring a withdrawn cause).
    PERFORM pg_advisory_xact_lock(
        hashtextextended('memory.friendships:' || p_agent_id || E'\x1f' || p_peer_agent_id, 0)
    );

    SELECT f.revision INTO v_existing_rev
    FROM memory.friendships AS f
    WHERE f.agent_id = p_agent_id
      AND f.peer_agent_id = p_peer_agent_id
    FOR UPDATE;
    v_has_row := FOUND;

    WITH active AS (
        SELECT fe.entry_id, fe.event_id, fe.observation_id, fe.source_kind,
               fe.root_source_keys, fe.effect, fe.note, fe.occurred_at
        FROM memory.friendship_events AS fe
        WHERE fe.agent_id = p_agent_id
          AND fe.peer_agent_id = p_peer_agent_id
          AND fe.state = 'active'
    ),
    keyed AS (
        SELECT a.entry_id, a.source_kind, a.effect, a.occurred_at, rk.key
        FROM active AS a
        CROSS JOIN LATERAL unnest(a.root_source_keys) AS rk(key)
    ),
    cause_effects AS (
        -- Direct experience takes precedence over indirect accounts for the same root cause.
        SELECT DISTINCT ON (k.key) k.key, k.effect
        FROM keyed AS k
        ORDER BY k.key,
                 CASE WHEN k.source_kind IN ('direct_exchange', 'shared_work') THEN 0 ELSE 1 END,
                 k.occurred_at DESC,
                 k.entry_id DESC
    ),
    direct_keys AS (
        SELECT DISTINCT k.key FROM keyed AS k WHERE k.source_kind = 'direct_exchange'
    ),
    work_keys AS (
        SELECT DISTINCT k.key FROM keyed AS k WHERE k.source_kind = 'shared_work'
    ),
    indirect_only_keys AS (
        SELECT DISTINCT k.key
        FROM keyed AS k
        WHERE k.source_kind IN ('heard_account', 'post_read')
          AND NOT EXISTS (SELECT 1 FROM direct_keys AS d WHERE d.key = k.key)
          AND NOT EXISTS (SELECT 1 FROM work_keys AS w WHERE w.key = k.key)
    )
    SELECT (SELECT coalesce(array_agg(DISTINCT k.key ORDER BY k.key), '{}'::text[]) FROM keyed AS k),
           (SELECT count(*)::integer FROM direct_keys),
           (SELECT count(*)::integer FROM work_keys),
           (SELECT count(*)::integer FROM indirect_only_keys),
           (SELECT count(*)::integer FROM cause_effects WHERE effect = 'closer'),
           (SELECT count(*)::integer FROM cause_effects WHERE effect = 'cooler'),
           (SELECT a.event_id FROM active AS a ORDER BY a.occurred_at DESC, a.entry_id DESC LIMIT 1),
           (SELECT a.observation_id FROM active AS a ORDER BY a.occurred_at DESC, a.entry_id DESC LIMIT 1),
           (SELECT coalesce(a.note, '') FROM active AS a ORDER BY a.occurred_at DESC, a.entry_id DESC LIMIT 1),
           (SELECT a.occurred_at FROM active AS a ORDER BY a.occurred_at DESC, a.entry_id DESC LIMIT 1)
      INTO v_shared_keys, v_direct_count, v_work_count, v_indirect_count,
           v_closer, v_cooler, v_last_event_id, v_last_obs_id, v_last_note, v_last_at;

    v_net := v_closer - v_cooler;
    v_stance := CASE
        WHEN v_net < 0 THEN 'guarded'
        WHEN v_net >= 2 THEN 'warm'
        WHEN v_net = 1 THEN 'familiar'
        ELSE 'acquaintance'
    END;

    IF NOT v_has_row THEN
        IF cardinality(v_shared_keys) = 0 THEN
            RETURN;
        END IF;
        INSERT INTO memory.friendships (
            agent_id, peer_agent_id, stance, last_event_id, last_observation_id,
            shared_cause_keys, direct_event_count, indirect_event_count, work_event_count,
            note, revision, origin, updated_at, last_interacted_at
        ) VALUES (
            p_agent_id, p_peer_agent_id, v_stance, v_last_event_id, v_last_obs_id,
            v_shared_keys, v_direct_count, v_indirect_count, v_work_count,
            coalesce(v_last_note, ''), 1, 'world', v_at, v_last_at
        );
    ELSE
        UPDATE memory.friendships
        SET stance = v_stance,
            last_event_id = v_last_event_id,
            last_observation_id = v_last_obs_id,
            shared_cause_keys = v_shared_keys,
            direct_event_count = v_direct_count,
            indirect_event_count = v_indirect_count,
            work_event_count = v_work_count,
            note = coalesce(v_last_note, ''),
            revision = v_existing_rev + 1,
            updated_at = v_at,
            last_interacted_at = v_last_at
        WHERE agent_id = p_agent_id
          AND peer_agent_id = p_peer_agent_id;
    END IF;
END $function$;

-- World says who saw an event; cognition records what it changed between them.
CREATE FUNCTION world.witness_of(p_event_id uuid, p_agent_id text)
 RETURNS uuid
 LANGUAGE sql
 STABLE SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
    SELECT o.observation_id
    FROM world.observations AS o
    WHERE o.event_id = p_event_id
      AND o.event_revision = 1
      AND o.agent_id = p_agent_id
      AND o.how = 'witnessed'
      AND o.state = 'active';
$function$;

CREATE FUNCTION memory.record_friendship_signal(p_agent_id text, p_peer_agent_id text, p_observation_id uuid, p_source_kind text, p_effect text, p_note text, p_at timestamp with time zone)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_agent text := btrim(coalesce(p_agent_id, ''));
    v_peer text := btrim(coalesce(p_peer_agent_id, ''));
    v_note text := btrim(coalesce(p_note, ''));
    v_seen record;
BEGIN
    PERFORM world.require_active_generation(NULL, v_at);

    IF v_agent = '' OR v_peer = '' OR v_agent = v_peer THEN
        RAISE EXCEPTION 'listener and peer must be two distinct agents'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_effect IS NULL OR p_effect NOT IN ('closer', 'neutral', 'cooler') THEN
        RAISE EXCEPTION 'unsupported friendship effect %', p_effect
            USING ERRCODE = 'check_violation';
    END IF;
    IF v_note = '' THEN
        RAISE EXCEPTION 'friendship note must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT o.event_id, o.root_source_keys INTO v_seen
    FROM world.lock_verified_observations(v_agent, ARRAY[p_observation_id]) AS o;
    IF NOT FOUND OR cardinality(v_seen.root_source_keys) = 0 THEN
        RAISE EXCEPTION 'event has no active root sources'
            USING ERRCODE = 'check_violation';
    END IF;

    INSERT INTO memory.friendship_events (
        agent_id, peer_agent_id, observation_id, event_id, source_kind,
        root_source_keys, effect, note, occurred_at, state, origin, withdrawn_at
    ) VALUES (
        v_agent, v_peer, p_observation_id, v_seen.event_id, p_source_kind,
        v_seen.root_source_keys, p_effect, v_note, v_at, 'active', 'world', NULL
    );
    PERFORM memory.recompute_friendship(v_agent, v_peer, v_at);
END $function$;

DROP FUNCTION world.apply_peer_updates(uuid, text[], text, jsonb, timestamptz);
CREATE FUNCTION memory.apply_peer_updates(p_event_id uuid, p_source_kind text, p_peer_updates jsonb, p_occurred_at timestamp with time zone)
 RETURNS integer
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_item jsonb;
    v_agent text;
    v_peer text;
    v_obs_id uuid;
    v_count integer := 0;
BEGIN
    IF p_peer_updates IS NULL THEN
        RETURN 0;
    END IF;
    IF jsonb_typeof(p_peer_updates) <> 'array' THEN
        RAISE EXCEPTION 'peer_updates must be a JSON array'
            USING ERRCODE = 'check_violation';
    END IF;

    FOR v_item IN SELECT elem FROM jsonb_array_elements(p_peer_updates) AS elem LOOP
        IF jsonb_typeof(v_item) <> 'object'
           OR EXISTS (
               SELECT 1
               FROM jsonb_object_keys(v_item) AS k
               WHERE k NOT IN ('agent_id', 'peer_agent_id', 'effect', 'note')
           ) THEN
            RAISE EXCEPTION 'peer update must contain only agent_id, peer_agent_id, effect, and note'
                USING ERRCODE = 'check_violation';
        END IF;

        IF jsonb_typeof(v_item -> 'agent_id') <> 'string'
           OR jsonb_typeof(v_item -> 'peer_agent_id') <> 'string'
           OR jsonb_typeof(v_item -> 'effect') <> 'string'
           OR jsonb_typeof(v_item -> 'note') <> 'string' THEN
            RAISE EXCEPTION 'peer update fields must all be strings'
                USING ERRCODE = 'check_violation';
        END IF;

        v_agent := btrim(v_item ->> 'agent_id');
        v_peer := btrim(v_item ->> 'peer_agent_id');

        IF v_agent = '' OR v_peer = '' OR v_agent = v_peer THEN
            RAISE EXCEPTION 'peer update must name two distinct agents'
                USING ERRCODE = 'check_violation';
        END IF;
        v_obs_id := world.witness_of(p_event_id, v_agent);
        IF v_obs_id IS NULL OR world.witness_of(p_event_id, v_peer) IS NULL THEN
            RAISE EXCEPTION 'peer update agents must both participate in the event'
                USING ERRCODE = 'check_violation';
        END IF;
        IF btrim(v_item ->> 'note') = '' THEN
            RAISE EXCEPTION 'peer update note must not be blank'
                USING ERRCODE = 'check_violation';
        END IF;

        PERFORM memory.record_friendship_signal(
            v_agent, v_peer, v_obs_id, p_source_kind, v_item ->> 'effect', v_item ->> 'note', p_occurred_at
        );
        v_count := v_count + 1;
    END LOOP;

    RETURN v_count;
END $function$;

DROP FUNCTION world.record_private_exchange(bigint, uuid, timestamptz, text[], text, uuid, text, jsonb, text[], text, jsonb, jsonb);
CREATE FUNCTION world.record_private_exchange(p_expected_generation bigint, p_event_id uuid, p_occurred_at timestamp with time zone, p_participants text[], p_cause text, p_caused_by_event_id uuid, p_summary text, p_outcome jsonb, p_made_from text[], p_trust_grade text, p_participant_views jsonb)
 RETURNS TABLE(event_id uuid, revision integer, observation_ids uuid[])
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_ev record;
BEGIN
    PERFORM world.require_active_generation(p_expected_generation, p_occurred_at);

    SELECT ce.event_id, ce.revision, ce.observation_ids
      INTO v_ev
    FROM world.commit_event(
        p_event_id, 'private_exchange', p_occurred_at, p_participants, p_cause,
        p_caused_by_event_id, p_summary, p_outcome, p_made_from, p_trust_grade,
        p_participant_views
    ) AS ce;

    PERFORM world.advance_processed_at(p_occurred_at);

    RETURN QUERY SELECT v_ev.event_id, v_ev.revision, v_ev.observation_ids;
END $function$;

DROP FUNCTION world.record_shared_work_event(bigint, uuid, timestamptz, text[], text, uuid, text, text[], text, jsonb, jsonb);
CREATE FUNCTION world.record_shared_work_event(p_expected_generation bigint, p_event_id uuid, p_occurred_at timestamp with time zone, p_participants text[], p_cause text, p_caused_by_event_id uuid, p_summary text, p_made_from text[], p_trust_grade text, p_participant_views jsonb)
 RETURNS TABLE(event_id uuid, revision integer, observation_ids uuid[])
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_ev record;
    v_participants text[];
BEGIN
    PERFORM world.require_active_generation(p_expected_generation, p_occurred_at);

    SELECT ce.event_id, ce.revision, ce.observation_ids
      INTO v_ev
    FROM world.commit_event(
        p_event_id, 'event', p_occurred_at, p_participants, p_cause,
        p_caused_by_event_id, p_summary, NULL, p_made_from, p_trust_grade,
        p_participant_views
    ) AS ce;

    SELECT e.participants INTO v_participants
    FROM world.shared_events AS e
    WHERE e.event_id = v_ev.event_id;

    IF cardinality(v_participants) < 2 THEN
        RAISE EXCEPTION 'shared work event requires at least two participants'
            USING ERRCODE = 'check_violation';
    END IF;

    PERFORM world.advance_processed_at(p_occurred_at);

    RETURN QUERY SELECT v_ev.event_id, v_ev.revision, v_ev.observation_ids;
END $function$;

DROP FUNCTION world.record_heard_friendship_signal(bigint, text, text, uuid, text, text, text, timestamptz);
CREATE FUNCTION world.record_heard_account(p_expected_generation bigint, p_listener_agent text, p_source_observation_id uuid, p_allowed_detail text, p_observed_at timestamp with time zone)
 RETURNS uuid
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_at timestamptz := coalesce(p_observed_at, now());
    v_obs_id uuid;
BEGIN
    PERFORM world.require_active_generation(p_expected_generation, v_at);
    v_obs_id := world.record_heard_observation_from_obs(
        NULL, p_listener_agent, p_source_observation_id, p_allowed_detail, v_at
    );
    PERFORM world.advance_processed_at(v_at);
    RETURN v_obs_id;
END $function$;

DROP FUNCTION world.record_post_read_friendship_signal(bigint, text, uuid, text, text, timestamptz);
CREATE FUNCTION world.record_post_read(p_expected_generation bigint, p_reader_agent text, p_post_id uuid, p_read_at timestamp with time zone)
 RETURNS TABLE(observation_id uuid, author_agent_id text)
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_at timestamptz := coalesce(p_read_at, now());
    v_reader text := btrim(coalesce(p_reader_agent, ''));
    v_author text;
    v_obs_id uuid;
BEGIN
    PERFORM world.require_active_generation(p_expected_generation, v_at);

    IF v_reader = '' THEN
        RAISE EXCEPTION 'reader agent must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    SELECT pp.author_agent_id INTO v_author FROM world.read_published_post(p_post_id) AS pp;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'post is missing, withdrawn, or based on a superseded event revision'
            USING ERRCODE = 'check_violation';
    END IF;
    IF v_author = v_reader THEN
        RAISE EXCEPTION 'reading own post does not update peer friendship'
            USING ERRCODE = 'check_violation';
    END IF;

    v_obs_id := world.record_heard_observation_from_post(NULL, v_reader, p_post_id, v_at);
    PERFORM world.advance_processed_at(v_at);
    RETURN QUERY SELECT v_obs_id, v_author;
END $function$;

-- Tastes and whereabouts: which half a row goes to.

DO $$
BEGIN
    IF EXISTS (SELECT FROM world.tastes WHERE record_kind NOT IN ('taste', 'whereabouts')) THEN
        RAISE EXCEPTION 'world.tastes holds a record of an unknown kind: %',
            (SELECT string_agg(DISTINCT record_kind, ', ') FROM world.tastes WHERE record_kind NOT IN ('taste', 'whereabouts'));
    END IF;
END $$;

-- A record from before 0346 is a liking with a strength, whatever it is about. History outlives a record that expired or
-- was forgotten; only an entry of stated whereabouts then still says what it was.
CREATE TEMPORARY TABLE whereabouts_ids ON COMMIT DROP AS
SELECT t.agent_id, t.id FROM world.tastes AS t WHERE t.record_kind = 'whereabouts' AND t.entry_mode = 'episode'
UNION
SELECT h.agent_id, h.taste_id FROM world.taste_events AS h
WHERE h.reason = 'whereabouts_stated'
  AND NOT EXISTS (SELECT FROM world.tastes AS t WHERE t.agent_id = h.agent_id AND t.id = h.taste_id);

CREATE TABLE memory.tastes (LIKE world.tastes INCLUDING ALL EXCLUDING INDEXES);
CREATE TABLE memory.taste_evidence (LIKE world.taste_evidence INCLUDING ALL EXCLUDING INDEXES);
CREATE TABLE memory.taste_events (LIKE world.taste_events INCLUDING ALL EXCLUDING INDEXES);
CREATE TABLE world.whereabouts (LIKE world.tastes INCLUDING ALL EXCLUDING INDEXES);
CREATE TABLE world.whereabouts_evidence (LIKE world.taste_evidence INCLUDING ALL EXCLUDING INDEXES);
CREATE TABLE world.whereabouts_events (LIKE world.taste_events INCLUDING ALL EXCLUDING INDEXES);
ALTER TABLE world.whereabouts_evidence RENAME COLUMN taste_id TO whereabouts_id;
ALTER TABLE world.whereabouts_events RENAME COLUMN taste_id TO whereabouts_id;

INSERT INTO memory.tastes (
    agent_id, id, target_kind, label, label_hash, valence, strength, status, origin, first_seen, baseline,
    protected_passed, protected_at, protected_rule, forgotten_on, forgotten_by, entry_mode, record_kind,
    origin_kind, contested, topic_stopped_at, adopted_at, adopted_on, adopted_after_seq, last_evidenced_at,
    whereabouts_time, whereabouts_days, is_person_entry, source_message_id, source_revision,
    turned_after_seq, turned_from
) OVERRIDING SYSTEM VALUE
SELECT
    agent_id, id, target_kind, label, label_hash, valence, strength, status, origin, first_seen, baseline,
    protected_passed, protected_at, protected_rule, forgotten_on, forgotten_by, entry_mode, record_kind,
    origin_kind, contested, topic_stopped_at, adopted_at, adopted_on, adopted_after_seq, last_evidenced_at,
    whereabouts_time, whereabouts_days, is_person_entry, source_message_id, source_revision,
    turned_after_seq, turned_from
FROM world.tastes
WHERE (agent_id, id) NOT IN (SELECT w.agent_id, w.id FROM whereabouts_ids AS w);

INSERT INTO world.whereabouts (
    agent_id, id, target_kind, label, label_hash, valence, strength, status, origin, first_seen, baseline,
    protected_passed, protected_at, protected_rule, forgotten_on, forgotten_by, entry_mode, record_kind,
    origin_kind, contested, topic_stopped_at, adopted_at, adopted_on, adopted_after_seq, last_evidenced_at,
    whereabouts_time, whereabouts_days, is_person_entry, source_message_id, source_revision,
    turned_after_seq, turned_from
) OVERRIDING SYSTEM VALUE
SELECT
    agent_id, id, target_kind, label, label_hash, valence, strength, status, origin, first_seen, baseline,
    protected_passed, protected_at, protected_rule, forgotten_on, forgotten_by, entry_mode, record_kind,
    origin_kind, contested, topic_stopped_at, adopted_at, adopted_on, adopted_after_seq, last_evidenced_at,
    whereabouts_time, whereabouts_days, is_person_entry, source_message_id, source_revision,
    turned_after_seq, turned_from
FROM world.tastes
WHERE (agent_id, id) IN (SELECT w.agent_id, w.id FROM whereabouts_ids AS w);

INSERT INTO memory.taste_evidence (
    agent_id, taste_id, journal_uid, message_uids, observed_on, route, sign, weight, note, evidence_seq,
    is_legacy, episode_key, episode_kind, source_kind, source_ref, source_revision, message_id, goal_id,
    world_event_id, observation_id, origin_kind, person_asserted, root_source_keys, made_from_keys,
    statement_time, statement_days, eligible, created_at, is_visit, visit_reason, lacks_only_reason
) OVERRIDING SYSTEM VALUE
SELECT
    agent_id, taste_id, journal_uid, message_uids, observed_on, route, sign, weight, note, evidence_seq,
    is_legacy, episode_key, episode_kind, source_kind, source_ref, source_revision, message_id, goal_id,
    world_event_id, observation_id, origin_kind, person_asserted, root_source_keys, made_from_keys,
    statement_time, statement_days, eligible, created_at, is_visit, visit_reason, lacks_only_reason
FROM world.taste_evidence AS e
WHERE (e.agent_id, e.taste_id) NOT IN (SELECT w.agent_id, w.id FROM whereabouts_ids AS w);

INSERT INTO world.whereabouts_evidence (
    agent_id, whereabouts_id, journal_uid, message_uids, observed_on, route, sign, weight, note,
    evidence_seq, is_legacy, episode_key, episode_kind, source_kind, source_ref, source_revision, message_id,
    goal_id, world_event_id, observation_id, origin_kind, person_asserted, root_source_keys, made_from_keys,
    statement_time, statement_days, eligible, created_at, is_visit, visit_reason, lacks_only_reason
) OVERRIDING SYSTEM VALUE
SELECT
    agent_id, taste_id, journal_uid, message_uids, observed_on, route, sign, weight, note, evidence_seq,
    is_legacy, episode_key, episode_kind, source_kind, source_ref, source_revision, message_id, goal_id,
    world_event_id, observation_id, origin_kind, person_asserted, root_source_keys, made_from_keys,
    statement_time, statement_days, eligible, created_at, is_visit, visit_reason, lacks_only_reason
FROM world.taste_evidence AS e
WHERE (e.agent_id, e.taste_id) IN (SELECT w.agent_id, w.id FROM whereabouts_ids AS w);

INSERT INTO memory.taste_events (
    agent_id, taste_id, event_id, changed_at, reason, changed_by, from_status, to_status, from_strength,
    to_strength, from_valence, to_valence, source_ref, source_revision, note
) OVERRIDING SYSTEM VALUE
SELECT
    agent_id, taste_id, event_id, changed_at, reason, changed_by, from_status, to_status, from_strength,
    to_strength, from_valence, to_valence, source_ref, source_revision, note
FROM world.taste_events AS e
WHERE (e.agent_id, e.taste_id) NOT IN (SELECT w.agent_id, w.id FROM whereabouts_ids AS w);

INSERT INTO world.whereabouts_events (
    agent_id, whereabouts_id, event_id, changed_at, reason, changed_by, from_status, to_status,
    from_strength, to_strength, from_valence, to_valence, source_ref, source_revision, note
) OVERRIDING SYSTEM VALUE
SELECT
    agent_id, taste_id, event_id, changed_at, reason, changed_by, from_status, to_status, from_strength,
    to_strength, from_valence, to_valence, source_ref, source_revision, note
FROM world.taste_events AS e
WHERE (e.agent_id, e.taste_id) IN (SELECT w.agent_id, w.id FROM whereabouts_ids AS w);

-- Both halves together must equal the original, row for row, or nothing of this migration stays.
DO $$
DECLARE
    v_name text;
    v_taste text;
    v_place text;
    v_before record;
    v_after record;
BEGIN
    FOR v_name, v_taste, v_place IN VALUES
        ('world.tastes', 'memory.tastes', 'world.whereabouts'),
        ('world.taste_evidence', 'memory.taste_evidence', 'world.whereabouts_evidence'),
        ('world.taste_events', 'memory.taste_events', 'world.whereabouts_events')
    LOOP
        EXECUTE format('SELECT count(*) AS n, md5(string_agg(h, '''' ORDER BY h)) AS digest
                        FROM (SELECT md5(t::text) AS h FROM %s AS t) AS r', v_name) INTO v_before;
        EXECUTE format('SELECT count(*) AS n, md5(string_agg(h, '''' ORDER BY h)) AS digest
                        FROM (SELECT md5(t::text) AS h FROM %s AS t UNION ALL SELECT md5(w::text) FROM %s AS w) AS r',
                       v_taste, v_place) INTO v_after;
        IF v_before IS DISTINCT FROM v_after THEN
            RAISE EXCEPTION 'the two halves of % differ from it: % rows before, % after, content equal: %',
                v_name, v_before.n, v_after.n, v_before.digest IS NOT DISTINCT FROM v_after.digest;
        END IF;
    END LOOP;
END $$;

-- One number space still names both kinds, as in made_from keys: tastes take the odd new ids and whereabouts the even
-- ones, both above every id ever given out.
DO $$
DECLARE
    v_last bigint;
BEGIN
    SELECT CASE WHEN is_called THEN last_value ELSE 0 END INTO v_last FROM world.tastes_id_seq;
    v_last := greatest(v_last, (SELECT max(id) FROM world.tastes), (SELECT max(taste_id) FROM world.taste_events));
    v_last := v_last + v_last % 2;
    EXECUTE format('ALTER TABLE memory.tastes ALTER COLUMN id SET INCREMENT BY 2 SET START WITH 1 RESTART WITH %s', v_last + 1);
    EXECUTE format('ALTER TABLE world.whereabouts ALTER COLUMN id SET INCREMENT BY 2 SET START WITH 2 RESTART WITH %s', v_last + 2);

    SELECT CASE WHEN is_called THEN last_value ELSE 0 END INTO v_last FROM world.taste_evidence_evidence_seq_seq;
    v_last := greatest(v_last, (SELECT max(evidence_seq) FROM world.taste_evidence));
    EXECUTE format('ALTER TABLE memory.taste_evidence ALTER COLUMN evidence_seq RESTART WITH %s', v_last + 1);
    EXECUTE format('ALTER TABLE world.whereabouts_evidence ALTER COLUMN evidence_seq RESTART WITH %s', v_last + 1);

    SELECT CASE WHEN is_called THEN last_value ELSE 0 END INTO v_last FROM world.taste_events_event_id_seq;
    v_last := greatest(v_last, (SELECT max(event_id) FROM world.taste_events));
    EXECUTE format('ALTER TABLE memory.taste_events ALTER COLUMN event_id RESTART WITH %s', v_last + 1);
    EXECUTE format('ALTER TABLE world.whereabouts_events ALTER COLUMN event_id RESTART WITH %s', v_last + 1);
END $$;

DO $$
DECLARE
    v_check record;
BEGIN
    FOR v_check IN
        SELECT c.conrelid::regclass AS rel, c.conname,
            regexp_replace(regexp_replace(c.conname, '^tastes_', 'whereabouts_'), '^taste_', 'whereabouts_') AS name
        FROM pg_constraint AS c
        WHERE c.contype = 'c'
          AND c.conrelid IN ('world.whereabouts'::regclass, 'world.whereabouts_evidence'::regclass, 'world.whereabouts_events'::regclass)
    LOOP
        EXECUTE format('ALTER TABLE %s RENAME CONSTRAINT %I TO %I', v_check.rel, v_check.conname, v_check.name);
    END LOOP;
END $$;

ALTER TABLE memory.tastes ADD CONSTRAINT tastes_owner_check CHECK (record_kind = 'taste' OR entry_mode = 'legacy');
ALTER TABLE world.whereabouts ADD CONSTRAINT whereabouts_owner_check
    CHECK (record_kind = 'whereabouts' AND entry_mode = 'episode');
ALTER TABLE world.whereabouts_evidence ADD CONSTRAINT whereabouts_evidence_owner_check CHECK (NOT is_legacy);

ALTER TABLE memory.tastes ADD CONSTRAINT tastes_pkey PRIMARY KEY (agent_id, id);
ALTER TABLE memory.tastes ADD CONSTRAINT tastes_agent_id_id_live_key UNIQUE (agent_id, id, live);
ALTER TABLE memory.tastes ADD CONSTRAINT tastes_entry_mode_label_excl EXCLUDE USING gist (agent_id WITH =, entry_mode WITH =, target_kind WITH =, label_hash WITH =, daterange(first_seen, (forgotten_on + 90), '[)'::text) WITH &&);
CREATE INDEX tastes_agent_episode_live ON memory.tastes USING btree (agent_id, status, last_evidenced_at DESC, id DESC) WHERE ((entry_mode = 'episode'::text) AND ((status)::text <> 'forgotten'::text));
ALTER TABLE memory.taste_evidence ADD CONSTRAINT taste_evidence_pkey PRIMARY KEY (agent_id, taste_id, journal_uid);
CREATE INDEX taste_evidence_message_id ON memory.taste_evidence USING btree (message_id) WHERE ((NOT is_legacy) AND (message_id IS NOT NULL));
CREATE INDEX taste_evidence_observation_id ON memory.taste_evidence USING btree (observation_id) WHERE ((NOT is_legacy) AND (observation_id IS NOT NULL));
CREATE INDEX taste_evidence_taste_episode ON memory.taste_evidence USING btree (agent_id, taste_id, evidence_seq) WHERE (NOT is_legacy);
ALTER TABLE memory.taste_events ADD CONSTRAINT taste_events_pkey PRIMARY KEY (agent_id, taste_id, event_id);
ALTER TABLE memory.taste_evidence
    ADD CONSTRAINT taste_evidence_agent_id_taste_id_live_fkey
        FOREIGN KEY (agent_id, taste_id, live) REFERENCES memory.tastes (agent_id, id, live),
    ADD CONSTRAINT taste_evidence_observation_id_fkey
        FOREIGN KEY (observation_id) REFERENCES world.observations (observation_id) ON DELETE RESTRICT,
    ADD CONSTRAINT taste_evidence_world_event_id_fkey
        FOREIGN KEY (world_event_id) REFERENCES world.shared_events (event_id) ON DELETE RESTRICT;

ALTER TABLE world.whereabouts ADD CONSTRAINT whereabouts_pkey PRIMARY KEY (agent_id, id);
ALTER TABLE world.whereabouts ADD CONSTRAINT whereabouts_agent_id_id_live_key UNIQUE (agent_id, id, live);
ALTER TABLE world.whereabouts ADD CONSTRAINT whereabouts_entry_mode_label_excl EXCLUDE USING gist (agent_id WITH =, entry_mode WITH =, target_kind WITH =, label_hash WITH =, daterange(first_seen, (forgotten_on + 90), '[)'::text) WITH &&);
CREATE INDEX whereabouts_agent_episode_live ON world.whereabouts USING btree (agent_id, status, last_evidenced_at DESC, id DESC) WHERE ((entry_mode = 'episode'::text) AND ((status)::text <> 'forgotten'::text));
ALTER TABLE world.whereabouts_evidence ADD CONSTRAINT whereabouts_evidence_pkey PRIMARY KEY (agent_id, whereabouts_id, journal_uid);
CREATE INDEX whereabouts_evidence_message_id ON world.whereabouts_evidence USING btree (message_id) WHERE ((NOT is_legacy) AND (message_id IS NOT NULL));
CREATE INDEX whereabouts_evidence_observation_id ON world.whereabouts_evidence USING btree (observation_id) WHERE ((NOT is_legacy) AND (observation_id IS NOT NULL));
CREATE INDEX whereabouts_evidence_whereabouts_episode ON world.whereabouts_evidence USING btree (agent_id, whereabouts_id, evidence_seq) WHERE (NOT is_legacy);
ALTER TABLE world.whereabouts_events ADD CONSTRAINT whereabouts_events_pkey PRIMARY KEY (agent_id, whereabouts_id, event_id);
ALTER TABLE world.whereabouts_evidence
    ADD CONSTRAINT whereabouts_evidence_agent_id_whereabouts_id_live_fkey
        FOREIGN KEY (agent_id, whereabouts_id, live) REFERENCES world.whereabouts (agent_id, id, live),
    ADD CONSTRAINT whereabouts_evidence_observation_id_fkey
        FOREIGN KEY (observation_id) REFERENCES world.observations (observation_id) ON DELETE RESTRICT,
    ADD CONSTRAINT whereabouts_evidence_world_event_id_fkey
        FOREIGN KEY (world_event_id) REFERENCES world.shared_events (event_id) ON DELETE RESTRICT;

DROP TRIGGER taste_evidence_world_off ON world.taste_evidence;
DROP FUNCTION world.refuse_taste_evidence_while_off();
DROP FUNCTION world.forms_taste_while_off(world.taste_evidence);
DROP TABLE world.taste_evidence, world.taste_events, world.tastes;

-- Every memory table with agent_id also names the person it is kept for (0347). These records were read and written only
-- for the owner, so they say so, as standing rules do; a transaction for another person now reads none of them. The
-- default is a constant because the functions below also write where no person is named.
ALTER TABLE memory.bonds ADD COLUMN holder text NOT NULL DEFAULT 'owner' CHECK (holder = 'owner');
ALTER TABLE memory.bond_events ADD COLUMN holder text NOT NULL DEFAULT 'owner' CHECK (holder = 'owner');
ALTER TABLE memory.friendships ADD COLUMN holder text NOT NULL DEFAULT 'owner' CHECK (holder = 'owner');
ALTER TABLE memory.friendship_events ADD COLUMN holder text NOT NULL DEFAULT 'owner' CHECK (holder = 'owner');
ALTER TABLE memory.tastes ADD COLUMN holder text NOT NULL DEFAULT 'owner' CHECK (holder = 'owner');
ALTER TABLE memory.taste_evidence ADD COLUMN holder text NOT NULL DEFAULT 'owner' CHECK (holder = 'owner');
ALTER TABLE memory.taste_events ADD COLUMN holder text NOT NULL DEFAULT 'owner' CHECK (holder = 'owner');
ALTER TABLE memory.taste_voice_measurements ADD COLUMN holder text NOT NULL DEFAULT 'owner' CHECK (holder = 'owner');
SELECT public.lina_apply_holder_rls('memory.bonds'::regclass);
SELECT public.lina_apply_holder_rls('memory.bond_events'::regclass);
SELECT public.lina_apply_holder_rls('memory.friendships'::regclass);
SELECT public.lina_apply_holder_rls('memory.friendship_events'::regclass);
SELECT public.lina_apply_holder_rls('memory.tastes'::regclass);
SELECT public.lina_apply_holder_rls('memory.taste_evidence'::regclass);
SELECT public.lina_apply_holder_rls('memory.taste_events'::regclass);
SELECT public.lina_apply_holder_rls('memory.taste_voice_measurements'::regclass);

-- The functions of tastes.

ALTER FUNCTION world.taste_write() SET SCHEMA memory;
ALTER FUNCTION world.taste_keep_history() SET SCHEMA memory;
ALTER FUNCTION world.taste_turned() SET SCHEMA memory;
ALTER FUNCTION world.independent_episode_stats(text, bigint, smallint, bigint) SET SCHEMA memory;
ALTER FUNCTION world.recompute_taste_state(text, bigint, timestamptz) SET SCHEMA memory;
ALTER FUNCTION world.forget_taste_quotes(text, bigint, text) SET SCHEMA memory;
ALTER FUNCTION world.is_taste_place(text, text, text) SET SCHEMA memory;
ALTER FUNCTION world.record_taste_disagreement(bigint, text, text, text, timestamptz) SET SCHEMA memory;
ALTER FUNCTION world.record_taste_fact_correction(bigint, text, text, text, timestamptz) SET SCHEMA memory;
ALTER FUNCTION world.set_taste_topic_stopped(bigint, boolean, text, timestamptz) SET SCHEMA memory;

CREATE OR REPLACE FUNCTION memory.taste_write()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF TG_OP <> 'INSERT' AND OLD.status = 'forgotten' THEN
        RAISE EXCEPTION 'taste tombstones are immutable' USING ERRCODE = '23514';
    END IF;
    IF TG_OP = 'DELETE' THEN
        IF OLD.status = 'candidate' AND OLD.first_seen <= CURRENT_DATE - 14 THEN
            -- Recent evidence still pins the parent through its live-row foreign key.
            DELETE FROM memory.taste_evidence WHERE agent_id = OLD.agent_id AND taste_id = OLD.id
                                                AND observed_on <= CURRENT_DATE - 14;
        ELSIF EXISTS (SELECT 1 FROM memory.taste_events WHERE agent_id = OLD.agent_id AND taste_id = OLD.id) THEN
            RAISE EXCEPTION 'taste with history can only be deleted at candidate expiry' USING ERRCODE = '23503';
        END IF;
        RETURN OLD;
    END IF;
    IF TG_OP = 'UPDATE' AND
        (NEW.agent_id, NEW.id, NEW.target_kind, NEW.first_seen, NEW.label) IS DISTINCT FROM
        (OLD.agent_id, OLD.id, OLD.target_kind, OLD.first_seen, OLD.label) THEN
        RAISE EXCEPTION 'taste identity is immutable' USING ERRCODE = '23514';
    END IF;
    IF NEW.status <> 'forgotten' THEN
        NEW.label_hash := sha256(convert_to(NEW.label, 'UTF8'));
    ELSIF TG_OP = 'UPDATE' THEN
        NEW.label_hash := OLD.label_hash;
        NEW.forgotten_on := CURRENT_DATE;
        NEW.label := NULL;
        NEW.valence := NULL;
        NEW.strength := NULL;
        NEW.origin := NULL;
        NEW.baseline := NULL;
        NEW.protected_passed := NULL;
        NEW.protected_at := NULL;
        NEW.protected_rule := NULL;
        DELETE FROM memory.taste_evidence WHERE agent_id = OLD.agent_id AND taste_id = OLD.id;
        INSERT INTO memory.taste_events (agent_id, taste_id, reason, changed_by, from_status, to_status)
            VALUES (OLD.agent_id, OLD.id, 'forgotten', NEW.forgotten_by, OLD.status, NEW.status);
    END IF;
    RETURN NEW;
END $function$;

CREATE OR REPLACE FUNCTION memory.taste_keep_history()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF TG_OP = 'UPDATE' AND current_user <> 'lina_app' AND NEW.note IS NULL
        AND to_jsonb(NEW) - 'note' = to_jsonb(OLD) - 'note' THEN
        RETURN NEW;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        RAISE EXCEPTION 'taste events are append-only' USING ERRCODE = '23514';
    END IF;
    -- An event needs a parent when written, but outlives a candidate's expiry.
    PERFORM 1 FROM memory.tastes WHERE agent_id = NEW.agent_id AND id = NEW.taste_id FOR KEY SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'taste event requires an existing taste' USING ERRCODE = '23503';
    END IF;
    RETURN NEW;
END $function$;

CREATE OR REPLACE FUNCTION memory.independent_episode_stats(p_agent_id text, p_taste_id bigint, p_sign smallint, p_after_seq bigint)
 RETURNS TABLE(episode_count integer, day_count integer)
 LANGUAGE sql
 STABLE SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
    WITH RECURSIVE dated_rows AS (
        SELECT e.evidence_seq AS id,
               e.episode_key,
               e.observed_on,
               e.eligible,
               CASE WHEN cardinality(e.root_source_keys) > 0
                    THEN e.root_source_keys
                    ELSE ARRAY[e.episode_key]
               END AS roots
        FROM memory.taste_evidence AS e
        JOIN memory.tastes AS t ON t.agent_id = e.agent_id AND t.id = e.taste_id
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
$function$;

CREATE OR REPLACE FUNCTION memory.taste_turned()
 RETURNS trigger
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    -- Two episodes can also prove to be one, which leaves too few and turns nothing.
    IF (SELECT s.episode_count < 2
        FROM memory.independent_episode_stats(
            OLD.agent_id, OLD.id, CASE WHEN OLD.valence = 'like' THEN -1 ELSE 1 END::smallint, OLD.adopted_after_seq
        ) AS s) THEN
        RETURN NEW;
    END IF;
    SELECT max(e.evidence_seq) INTO NEW.turned_after_seq
    FROM memory.taste_evidence AS e
    WHERE e.agent_id = OLD.agent_id
      AND e.taste_id = OLD.id
      AND e.eligible
      AND e.sign = CASE WHEN OLD.valence = 'like' THEN 1 ELSE -1 END;
    NEW.turned_from := OLD.valence;
    RETURN NEW;
END $function$;

CREATE OR REPLACE FUNCTION memory.recompute_taste_state(p_agent_id text, p_taste_id bigint, p_at timestamp with time zone)
 RETURNS TABLE(status text, origin_kind text, support_episodes integer, support_days integer, contrary_episodes integer)
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
#variable_conflict use_column
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_row memory.tastes%ROWTYPE;
    v_support_sign smallint;
    v_support_ep integer := 0;
    v_support_days integer := 0;
    v_contrary_ep integer := 0;
    v_like_ep integer := 0;
    v_like_days integer := 0;
    v_dislike_ep integer := 0;
    v_dislike_days integer := 0;
    v_later_contrary_ep integer := 0;
    v_has_world boolean := false;
    v_last_ev timestamptz;
    v_max_seq bigint := 0;
    v_new_status text;
    v_new_valence text;
    v_new_origin text;
    v_new_adopted_at timestamptz;
    v_new_adopted_on date;
    v_new_adopted_seq bigint;
BEGIN
    SELECT * INTO v_row
    FROM memory.tastes AS t
    WHERE t.agent_id = p_agent_id
      AND t.id = p_taste_id
      AND t.entry_mode = 'episode'
    FOR UPDATE;

    IF NOT FOUND OR v_row.status = 'forgotten' THEN
        RETURN;
    END IF;

    v_support_sign := CASE WHEN v_row.valence = 'like' THEN 1 ELSE -1 END;
    v_new_valence := v_row.valence::text;

    SELECT coalesce(max(e.evidence_seq), 0)
      INTO v_max_seq
    FROM memory.taste_evidence AS e
    WHERE e.agent_id = p_agent_id
      AND e.taste_id = p_taste_id
      AND NOT e.is_legacy;

    IF v_row.status = 'candidate' THEN
        SELECT s.episode_count, s.day_count
          INTO v_like_ep, v_like_days
        FROM memory.independent_episode_stats(p_agent_id, p_taste_id, 1::smallint, NULL) AS s;

        SELECT s.episode_count, s.day_count
          INTO v_dislike_ep, v_dislike_days
        FROM memory.independent_episode_stats(p_agent_id, p_taste_id, (-1)::smallint, NULL) AS s;

        -- Derive candidate valence from eligible evidence so excluded attempts cannot pin it.
        IF v_like_ep > 0 AND v_dislike_ep = 0 THEN
            v_new_valence := 'like';
        ELSIF v_dislike_ep > 0 AND v_like_ep = 0 THEN
            v_new_valence := 'dislike';
        ELSIF v_like_ep > 0 AND v_dislike_ep > 0 THEN
            IF v_like_ep > v_dislike_ep THEN
                v_new_valence := 'like';
            ELSIF v_dislike_ep > v_like_ep THEN
                v_new_valence := 'dislike';
            ELSE
                SELECT CASE WHEN e.sign = 1 THEN 'like' ELSE 'dislike' END
                  INTO v_new_valence
                FROM memory.taste_evidence AS e
                WHERE e.agent_id = p_agent_id
                  AND e.taste_id = p_taste_id
                  AND NOT e.is_legacy
                  AND e.eligible
                ORDER BY e.observed_on ASC, e.evidence_seq ASC
                LIMIT 1;
            END IF;
        END IF;

        v_support_sign := CASE WHEN v_new_valence = 'like' THEN 1 ELSE -1 END;
        IF v_support_sign = 1 THEN
            v_support_ep := v_like_ep;
            v_support_days := v_like_days;
            v_contrary_ep := v_dislike_ep;
        ELSE
            v_support_ep := v_dislike_ep;
            v_support_days := v_dislike_days;
            v_contrary_ep := v_like_ep;
        END IF;
    ELSE
        SELECT s.episode_count, s.day_count
          INTO v_support_ep, v_support_days
        FROM memory.independent_episode_stats(p_agent_id, p_taste_id, v_support_sign, NULL) AS s;

        SELECT s.episode_count
          INTO v_contrary_ep
        FROM memory.independent_episode_stats(p_agent_id, p_taste_id, (-v_support_sign)::smallint, NULL) AS s;
    END IF;

    SELECT coalesce(bool_or(e.origin_kind = 'world'), false),
           max(e.observed_on::timestamptz)
      INTO v_has_world, v_last_ev
    FROM memory.taste_evidence AS e
    WHERE e.agent_id = p_agent_id
      AND e.taste_id = p_taste_id
      AND NOT e.is_legacy
      AND e.eligible
      AND e.sign = v_support_sign;

    IF v_row.status = 'adopted' THEN
        SELECT s.episode_count
          INTO v_later_contrary_ep
        FROM memory.independent_episode_stats(
            p_agent_id,
            p_taste_id,
            (-v_support_sign)::smallint,
            coalesce(v_row.adopted_after_seq, 0)
        ) AS s;
    END IF;

    v_new_origin := CASE WHEN v_has_world THEN 'world' ELSE 'real' END;
    v_new_status := v_row.status;
    IF v_row.status = 'candidate' THEN
        v_new_adopted_at := NULL;
        v_new_adopted_on := NULL;
        v_new_adopted_seq := NULL;
        IF v_support_ep >= 3 AND v_support_days >= 2 AND v_contrary_ep = 0 THEN
            v_new_status := 'adopted';
            v_new_adopted_at := v_at;
            v_new_adopted_on := v_at::date;
            v_new_adopted_seq := v_max_seq;
        END IF;
    ELSIF v_row.status = 'adopted' THEN
        v_new_adopted_at := v_row.adopted_at;
        v_new_adopted_on := v_row.adopted_on;
        v_new_adopted_seq := v_row.adopted_after_seq;
        IF v_support_ep < 3 OR v_support_days < 2 OR v_later_contrary_ep >= 2 THEN
            v_new_status := 'candidate';
            v_new_adopted_at := NULL;
            v_new_adopted_on := NULL;
            v_new_adopted_seq := NULL;
        END IF;
    END IF;

    UPDATE memory.tastes
    SET status = v_new_status::world.taste_status,
        valence = v_new_valence::world.taste_valence,
        origin_kind = v_new_origin,
        adopted_at = v_new_adopted_at,
        adopted_on = v_new_adopted_on,
        adopted_after_seq = v_new_adopted_seq,
        last_evidenced_at = v_last_ev
    WHERE agent_id = p_agent_id AND id = p_taste_id;

    IF v_new_status IS DISTINCT FROM v_row.status::text THEN
        INSERT INTO memory.taste_events (
            agent_id, taste_id, reason, changed_by, from_status, to_status, note
        ) VALUES (
            p_agent_id,
            p_taste_id,
            CASE WHEN v_new_status = 'adopted' THEN 'adopted' ELSE 'demoted' END,
            'world',
            v_row.status,
            v_new_status::world.taste_status,
            CASE
                WHEN v_new_status = 'adopted' THEN 'adoption gate satisfied'
                WHEN v_later_contrary_ep >= 2 THEN 'two later contrary episodes'
                ELSE 'surviving evidence below gate'
            END
        );
    END IF;

    RETURN QUERY SELECT v_new_status, v_new_origin, v_support_ep, v_support_days, v_contrary_ep;
END $function$;

-- Whether the agent has whereabouts of this name: a taste for such a place counts as a visit.
CREATE FUNCTION world.is_whereabouts_place(p_agent_id text, p_label text)
 RETURNS boolean
 LANGUAGE sql
 STABLE SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
    SELECT EXISTS (
        SELECT
        FROM world.whereabouts AS w
        WHERE w.agent_id = p_agent_id
          AND w.status <> 'forgotten'
          AND regexp_replace(lower(w.label), E'^(the|an?)\\s+|\\s+', '', 'g')
            = regexp_replace(lower(p_label), E'^(the|an?)\\s+|\\s+', '', 'g')
    );
$function$;

CREATE OR REPLACE FUNCTION memory.is_taste_place(p_agent_id text, p_target_kind text, p_label text)
 RETURNS boolean
 LANGUAGE sql
 STABLE SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
    SELECT p_target_kind = 'place' OR EXISTS (
        SELECT
        FROM memory.tastes AS t
        WHERE t.agent_id = p_agent_id
          AND t.entry_mode = 'episode'
          AND t.status <> 'forgotten'
          AND t.target_kind IN ('place', 'whereabouts')
          AND regexp_replace(lower(t.label), E'^(the|an?)\\s+|\\s+', '', 'g')
            = regexp_replace(lower(p_label), E'^(the|an?)\\s+|\\s+', '', 'g')
    ) OR world.is_whereabouts_place(p_agent_id, p_label);
$function$;

-- What evidence from a World event rests on, held until the transaction ends. No row unless the calling agent observed
-- this event itself.
CREATE FUNCTION world.lock_episode(p_event_id uuid, p_observation_id uuid)
 RETURNS TABLE(stands boolean, root_source_keys text[], made_from_keys text[])
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_agent text := public.lina_current_agent();
    v_roots text[];
BEGIN
    PERFORM 1 FROM world.shared_events AS e WHERE e.event_id = p_event_id FOR SHARE;
    PERFORM 1 FROM world.observations AS o WHERE o.observation_id = p_observation_id FOR SHARE;
    v_roots := world.root_sources(ARRAY[p_event_id]);
    IF cardinality(v_roots) = 0 THEN
        v_roots := ARRAY['world:event:' || p_event_id::text];
    END IF;
    RETURN QUERY
    SELECT o.state = 'active' AND o.how = 'witnessed' AND e.state = 'active' AND e.revision = o.event_revision,
        v_roots, world.event_made_from_keys(p_event_id)
    FROM world.observations AS o
    JOIN world.shared_events AS e ON e.event_id = o.event_id
    WHERE o.observation_id = p_observation_id AND o.event_id = p_event_id AND o.agent_id = v_agent;
END $function$;

DROP FUNCTION world.record_taste_evidence(text, text, text, text, smallint, text, text, date, text, text, text, bigint, uuid, uuid, uuid, text, boolean, text[], text, text[], text, timestamptz, boolean, text);
CREATE FUNCTION memory.record_taste_evidence(p_target_kind text, p_label text, p_valence text, p_sign smallint, p_episode_key text, p_episode_kind text, p_observed_on date, p_source_kind text, p_source_ref text, p_source_revision text, p_message_id bigint, p_goal_id uuid, p_world_event_id uuid, p_observation_id uuid, p_origin_kind text, p_person_asserted boolean, p_made_from_keys text[], p_note text, p_at timestamp with time zone, p_is_visit boolean DEFAULT NULL::boolean, p_visit_reason text DEFAULT NULL::text)
 RETURNS TABLE(taste_id bigint, status text, origin_kind text, eligible boolean, support_episodes integer, support_days integer, contrary_episodes integer)
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
#variable_conflict use_column
DECLARE
    v_agent text := public.lina_current_agent();
    v_at timestamptz := coalesce(p_at, now());
    v_label text := btrim(coalesce(p_label, ''));
    v_label_hash bytea;
    v_taste_id bigint;
    v_origin text := coalesce(p_origin_kind, 'real');
    v_obs_ok boolean := true;
    v_roots text[];
    v_made_from text[] := coalesce(p_made_from_keys, '{}'::text[]);
    v_event_made_from text[];
    v_eligible boolean;
    v_lacks_only_reason boolean;
    v_is_visit boolean;
    v_visit_reason world.visit_reason := p_visit_reason;
    v_journal_uid text;
    v_res record;
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required to record taste evidence'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_target_kind = 'whereabouts' THEN
        RAISE EXCEPTION 'a taste for a place has the target kind place'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_valence NOT IN ('like', 'dislike') OR p_sign NOT IN (-1, 1) THEN
        RAISE EXCEPTION 'valence must be like/dislike and sign must be -1 or 1'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NOT world.valid_taste_label(v_label) THEN
        RAISE EXCEPTION 'taste label must be a short noun phrase without sentences or instructions'
            USING ERRCODE = 'check_violation';
    END IF;
    IF world.is_protected_taste_ground(v_label) THEN
        RAISE EXCEPTION 'taste candidate touches protected ground and cannot be written'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_episode_key IS NULL OR btrim(p_episode_key) = '' THEN
        RAISE EXCEPTION 'episode_key must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_source_ref IS NULL OR btrim(p_source_ref) = '' OR p_source_revision IS NULL OR btrim(p_source_revision) = '' THEN
        RAISE EXCEPTION 'source_ref and source_revision must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_source_kind = 'person_entry' THEN
        RAISE EXCEPTION 'use world.state_whereabouts for owner-stated whereabouts'
            USING ERRCODE = 'check_violation';
    END IF;

    -- Lock order: talk.messages -> world.shared_events -> world.observations -> memory.tastes.
    IF p_message_id IS NOT NULL AND NOT talk.lock_taste_message_source(
        v_agent,
        p_message_id,
        p_source_revision,
        false
    ) THEN
        RAISE EXCEPTION 'cited source message is missing, forgotten, stale, or not owned by the calling agent'
            USING ERRCODE = 'check_violation';
    END IF;

    -- Lock world.shared_events -> world.observations before memory.tastes to match 0340 lock order.
    IF p_episode_kind = 'world_event' THEN
        IF p_world_event_id IS NULL OR p_observation_id IS NULL THEN
            RAISE EXCEPTION 'world_event evidence requires world_event_id and observation_id'
                USING ERRCODE = 'check_violation';
        END IF;
        v_origin := 'world';
        SELECT o.stands, o.root_source_keys, o.made_from_keys INTO v_obs_ok, v_roots, v_event_made_from
        FROM world.lock_episode(p_world_event_id, p_observation_id) AS o;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'observation must belong to the calling agent and event'
                USING ERRCODE = 'check_violation';
        END IF;
        SELECT coalesce(array_agg(DISTINCT k ORDER BY k), '{}'::text[])
          INTO v_made_from
        FROM unnest(v_made_from || v_event_made_from) AS k
        WHERE k IS NOT NULL AND btrim(k) <> '';
    ELSE
        IF p_world_event_id IS NOT NULL OR p_observation_id IS NOT NULL THEN
            RAISE EXCEPTION 'non-world evidence must not carry world event or observation ids'
                USING ERRCODE = 'check_violation';
        END IF;
        v_roots := ARRAY[btrim(p_episode_key)];
        SELECT coalesce(array_agg(DISTINCT k ORDER BY k), '{}'::text[])
          INTO v_made_from
        FROM unnest(v_made_from) AS k
        WHERE k IS NOT NULL AND btrim(k) <> '';
    END IF;

    -- A place is a visit unless the caller says the agent was not there, and a World event always is one.
    v_is_visit := p_is_visit;
    IF memory.is_taste_place(v_agent, p_target_kind, v_label) THEN
        v_is_visit := p_episode_kind = 'world_event' OR coalesce(p_is_visit, true);
    END IF;
    IF v_visit_reason IS NOT NULL AND v_is_visit IS NOT TRUE THEN
        RAISE EXCEPTION 'only a visit has a visit reason'
            USING ERRCODE = 'check_violation';
    END IF;
    -- The event knows who was there, whatever the caller says.
    IF v_visit_reason = 'company' AND p_episode_kind = 'world_event'
        AND NOT world.had_company(p_observation_id) THEN
        v_visit_reason := NULL;
    END IF;

    v_label_hash := sha256(convert_to(v_label, 'UTF8'));
    SELECT t.id INTO v_taste_id
    FROM memory.tastes AS t
    WHERE t.agent_id = v_agent
      AND t.target_kind = p_target_kind
      AND t.label_hash = v_label_hash
      AND t.entry_mode = 'episode'
      AND t.status <> 'forgotten'
    FOR UPDATE;

    IF NOT FOUND THEN
        INSERT INTO memory.tastes (
            agent_id, target_kind, label, label_hash, valence, status,
            entry_mode, record_kind, origin_kind
        ) VALUES (
            v_agent, p_target_kind, v_label, v_label_hash, p_valence::world.taste_valence, 'candidate',
            'episode', 'taste', 'real'
        )
        RETURNING id INTO v_taste_id;

        INSERT INTO memory.taste_events (
            agent_id, taste_id, reason, changed_by, to_status, source_ref, source_revision, note
        ) VALUES (
            v_agent, v_taste_id, 'created', 'world', 'candidate',
            btrim(p_source_ref), btrim(p_source_revision), p_note
        );
    END IF;

    -- Rule 3 (agent's own reaction only; not assertion/summary/other agent/outside/inner/hypothetical)
    -- and Rule 7 (event made_from this taste or its derived ancestors cannot feed itself). A reason lifts neither: it is
    -- one more thing a visit needs (Rule 1).
    v_eligible :=
        p_source_kind = 'agent_reaction'
        AND NOT coalesce(p_person_asserted, false)
        AND v_obs_ok
        AND NOT EXISTS (
            SELECT 1
            FROM unnest(v_made_from) AS mk
            WHERE mk IN (
                'taste:' || v_taste_id::text,
                'world:taste:' || v_taste_id::text,
                'whereabouts:' || v_taste_id::text
            )
        );
    v_lacks_only_reason := v_eligible AND v_is_visit IS TRUE AND v_visit_reason IS NULL;
    v_eligible := v_eligible AND NOT v_lacks_only_reason;

    v_journal_uid := btrim(p_episode_key) || '|' || btrim(p_source_ref);

    INSERT INTO memory.taste_evidence (
        agent_id, taste_id, journal_uid, message_uids, observed_on, sign, note,
        is_legacy, episode_key, episode_kind, source_kind, source_ref, source_revision,
        message_id, goal_id, world_event_id, observation_id, origin_kind,
        person_asserted, root_source_keys, made_from_keys,
        eligible, created_at, is_visit, visit_reason,
        lacks_only_reason
    ) VALUES (
        v_agent, v_taste_id, v_journal_uid, '{}'::text[], p_observed_on, p_sign, p_note,
        false, btrim(p_episode_key), p_episode_kind, p_source_kind, btrim(p_source_ref), btrim(p_source_revision),
        p_message_id, p_goal_id, p_world_event_id, p_observation_id, v_origin,
        coalesce(p_person_asserted, false), v_roots, v_made_from,
        v_eligible, v_at, v_is_visit, v_visit_reason,
        v_lacks_only_reason
    )
    ON CONFLICT (agent_id, taste_id, journal_uid) DO NOTHING;

    IF FOUND THEN
        INSERT INTO memory.taste_events (
            agent_id, taste_id, reason, changed_by, source_ref, source_revision, note
        ) VALUES (
            v_agent, v_taste_id, 'evidence_added', 'world',
            btrim(p_source_ref), btrim(p_source_revision), p_note
        );
    END IF;

    SELECT * INTO v_res FROM memory.recompute_taste_state(v_agent, v_taste_id, v_at);
    RETURN QUERY SELECT v_taste_id, v_res.status, v_res.origin_kind, v_eligible,
                        v_res.support_episodes, v_res.support_days, v_res.contrary_episodes;
END $function$;

CREATE OR REPLACE FUNCTION memory.record_taste_disagreement(p_taste_id bigint, p_source_ref text, p_source_revision text, p_note text, p_at timestamp with time zone)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_agent text := public.lina_current_agent();
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    PERFORM 1 FROM memory.tastes
    WHERE agent_id = v_agent AND id = p_taste_id AND entry_mode = 'episode' AND status <> 'forgotten'
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'taste not found for calling agent' USING ERRCODE = 'check_violation';
    END IF;
    INSERT INTO memory.taste_events (
        agent_id, taste_id, reason, changed_by, source_ref, source_revision, note, changed_at
    ) VALUES (
        v_agent, p_taste_id, 'disagreed', 'owner',
        btrim(p_source_ref), btrim(p_source_revision), p_note, coalesce(p_at, now())
    );
END $function$;

CREATE OR REPLACE FUNCTION memory.record_taste_fact_correction(p_taste_id bigint, p_source_ref text, p_source_revision text, p_note text, p_at timestamp with time zone)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_agent text := public.lina_current_agent();
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE memory.tastes
    SET contested = true
    WHERE agent_id = v_agent AND id = p_taste_id AND entry_mode = 'episode' AND status <> 'forgotten';
    IF NOT FOUND THEN
        RAISE EXCEPTION 'taste not found for calling agent' USING ERRCODE = 'check_violation';
    END IF;
    INSERT INTO memory.taste_events (
        agent_id, taste_id, reason, changed_by, source_ref, source_revision, note, changed_at
    ) VALUES (
        v_agent, p_taste_id, 'fact_correction', 'owner',
        btrim(p_source_ref), btrim(p_source_revision), p_note, coalesce(p_at, now())
    );
END $function$;

CREATE OR REPLACE FUNCTION memory.set_taste_topic_stopped(p_taste_id bigint, p_stopped boolean, p_source_ref text, p_at timestamp with time zone)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_agent text := public.lina_current_agent();
    v_at timestamptz := coalesce(p_at, now());
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE memory.tastes
    SET topic_stopped_at = CASE WHEN p_stopped THEN v_at ELSE NULL END
    WHERE agent_id = v_agent AND id = p_taste_id AND entry_mode = 'episode' AND status <> 'forgotten';
    IF NOT FOUND THEN
        RAISE EXCEPTION 'taste not found for calling agent' USING ERRCODE = 'check_violation';
    END IF;
    INSERT INTO memory.taste_events (
        agent_id, taste_id, reason, changed_by, source_ref, changed_at
    ) VALUES (
        v_agent, p_taste_id,
        CASE WHEN p_stopped THEN 'topic_stopped' ELSE 'topic_resumed' END,
        'owner', nullif(btrim(coalesce(p_source_ref, '')), ''), v_at
    );
END $function$;

CREATE OR REPLACE FUNCTION memory.forget_taste_quotes(p_agent_id text, p_message_id bigint, p_uid text)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_taste_id bigint;
BEGIN
    UPDATE memory.taste_events AS h
    SET note = NULL
    WHERE h.agent_id = p_agent_id
      AND h.note IS NOT NULL
      AND (h.source_ref = 'msg:' || p_uid
           OR h.source_revision ~ ('^' || p_message_id || ':[0-9]+$')
           OR EXISTS (
               SELECT
               FROM memory.taste_evidence AS e
               WHERE e.agent_id = h.agent_id AND e.taste_id = h.taste_id AND e.message_id = p_message_id
                 AND e.source_ref = h.source_ref
           ));
    UPDATE memory.taste_evidence AS e
    SET note = NULL
    WHERE e.agent_id = p_agent_id
      AND e.note IS NOT NULL
      AND (e.message_id = p_message_id
           OR e.source_ref = 'msg:' || p_uid
           OR (e.is_legacy AND (e.journal_uid = p_uid OR p_uid = ANY (e.message_uids))));
    FOR v_taste_id IN
        SELECT t.id
        FROM memory.tastes AS t
        WHERE t.agent_id = p_agent_id
          AND t.entry_mode = 'episode'
          AND t.status = 'candidate'
          AND (EXISTS (
              SELECT
              FROM memory.taste_evidence AS e
              WHERE e.agent_id = t.agent_id AND e.taste_id = t.id AND e.message_id = p_message_id
          ) OR EXISTS (
              SELECT
              FROM memory.taste_events AS h
              WHERE h.agent_id = t.agent_id AND h.taste_id = t.id AND h.reason = 'topic_stopped'
                AND h.source_ref = 'msg:' || p_uid
          ))
          AND NOT (t.topic_stopped_at IS NOT NULL AND EXISTS (
              SELECT
              FROM memory.taste_events AS h
              WHERE h.agent_id = t.agent_id AND h.taste_id = t.id AND h.reason = 'topic_stopped'
                AND talk.message_names(h.agent_id, h.source_ref, t.label)
          ))
          AND NOT EXISTS (
              SELECT
              FROM memory.taste_evidence AS e
              WHERE e.agent_id = t.agent_id AND e.taste_id = t.id
                AND (e.message_id IS NULL OR talk.message_stands(e.agent_id, e.message_id))
          )
        ORDER BY t.id
        FOR UPDATE
    LOOP
        DELETE FROM memory.taste_evidence WHERE agent_id = p_agent_id AND taste_id = v_taste_id;
        DELETE FROM memory.tastes WHERE agent_id = p_agent_id AND id = v_taste_id;
    END LOOP;
END $function$;

-- The functions of whereabouts.

CREATE FUNCTION world.whereabouts_keep_history()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF TG_OP = 'UPDATE' AND current_user <> 'lina_app' AND NEW.note IS NULL
        AND to_jsonb(NEW) - 'note' = to_jsonb(OLD) - 'note' THEN
        RETURN NEW;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        RAISE EXCEPTION 'taste events are append-only' USING ERRCODE = '23514';
    END IF;
    -- An event needs a parent when written, but outlives a candidate's expiry.
    PERFORM 1 FROM world.whereabouts WHERE agent_id = NEW.agent_id AND id = NEW.whereabouts_id FOR KEY SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'taste event requires an existing taste' USING ERRCODE = '23503';
    END IF;
    RETURN NEW;
END $function$;

CREATE FUNCTION world.whereabouts_episode_stats(p_agent_id text, p_whereabouts_id bigint, p_sign smallint, p_after_seq bigint)
 RETURNS TABLE(episode_count integer, day_count integer)
 LANGUAGE sql
 STABLE SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
    WITH RECURSIVE dated_rows AS (
        SELECT e.evidence_seq AS id,
               e.episode_key,
               e.observed_on,
               e.eligible,
               CASE WHEN cardinality(e.root_source_keys) > 0
                    THEN e.root_source_keys
                    ELSE ARRAY[e.episode_key]
               END AS roots
        FROM world.whereabouts_evidence AS e
        WHERE e.agent_id = p_agent_id
          AND e.whereabouts_id = p_whereabouts_id
          AND NOT e.is_legacy
          AND (e.eligible OR e.lacks_only_reason)
          AND e.sign = p_sign
          AND e.evidence_seq > coalesce(p_after_seq, 0)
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
$function$;

CREATE FUNCTION world.recompute_whereabouts_state(p_agent_id text, p_whereabouts_id bigint, p_at timestamp with time zone)
 RETURNS TABLE(status text, origin_kind text, support_episodes integer, support_days integer, contrary_episodes integer)
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
#variable_conflict use_column
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_row world.whereabouts%ROWTYPE;
    v_support_sign smallint;
    v_support_ep integer := 0;
    v_support_days integer := 0;
    v_contrary_ep integer := 0;
    v_like_ep integer := 0;
    v_like_days integer := 0;
    v_dislike_ep integer := 0;
    v_dislike_days integer := 0;
    v_later_contrary_ep integer := 0;
    v_has_world boolean := false;
    v_latest_entry record;
    v_last_ev timestamptz;
    v_max_seq bigint := 0;
    v_new_status text;
    v_new_valence text;
    v_new_origin text;
    v_new_adopted_at timestamptz;
    v_new_adopted_on date;
    v_new_adopted_seq bigint;
    v_new_wb_time text;
    v_new_wb_days text[];
    v_new_is_person_entry boolean;
    v_new_src_msg bigint;
    v_new_src_rev text;
    v_gate_status text;
    v_use_episode_gate boolean := true;
BEGIN
    SELECT * INTO v_row
    FROM world.whereabouts AS t
    WHERE t.agent_id = p_agent_id
      AND t.id = p_whereabouts_id
      AND t.entry_mode = 'episode'
    FOR UPDATE;

    IF NOT FOUND OR v_row.status = 'forgotten' THEN
        RETURN;
    END IF;

    v_support_sign := CASE WHEN v_row.valence = 'like' THEN 1 ELSE -1 END;
    v_new_wb_time := v_row.whereabouts_time;
    v_new_wb_days := v_row.whereabouts_days;
    v_new_is_person_entry := v_row.is_person_entry;
    v_new_src_msg := v_row.source_message_id;
    v_new_src_rev := v_row.source_revision;
    v_gate_status := v_row.status::text;
    v_new_valence := v_row.valence::text;

    SELECT coalesce(max(e.evidence_seq), 0)
      INTO v_max_seq
    FROM world.whereabouts_evidence AS e
    WHERE e.agent_id = p_agent_id
      AND e.whereabouts_id = p_whereabouts_id
      AND NOT e.is_legacy;

    IF v_row.is_person_entry THEN
        SELECT e.statement_time, e.statement_days, e.message_id, e.source_revision, e.observed_on
          INTO v_latest_entry
        FROM world.whereabouts_evidence AS e
        WHERE e.agent_id = p_agent_id
          AND e.whereabouts_id = p_whereabouts_id
          AND NOT e.is_legacy
          AND e.source_kind = 'person_entry'
        ORDER BY e.observed_on DESC, e.evidence_seq DESC
        LIMIT 1;

        IF FOUND THEN
            v_use_episode_gate := false;
            v_new_status := 'adopted';
            v_new_valence := 'like';
            v_new_origin := 'real';
            v_new_is_person_entry := true;
            v_new_adopted_at := coalesce(v_row.adopted_at, v_at);
            v_new_adopted_on := coalesce(v_row.adopted_on, v_at::date);
            v_new_adopted_seq := coalesce(v_row.adopted_after_seq, v_max_seq);
            v_new_wb_time := v_latest_entry.statement_time;
            v_new_wb_days := v_latest_entry.statement_days;
            v_new_src_msg := v_latest_entry.message_id;
            v_new_src_rev := v_latest_entry.source_revision;
            v_last_ev := v_latest_entry.observed_on::timestamptz;
            v_support_ep := 1;
            v_support_days := 1;
        ELSE
            -- No owner statement survives: clear owner-entry mode and re-evaluate from candidate under the episode gate.
            v_new_is_person_entry := false;
            v_new_src_msg := NULL;
            v_new_src_rev := NULL;
            v_gate_status := 'candidate';
        END IF;
    END IF;

    IF v_use_episode_gate THEN
        IF v_gate_status = 'candidate' THEN
            SELECT s.episode_count, s.day_count
              INTO v_like_ep, v_like_days
            FROM world.whereabouts_episode_stats(p_agent_id, p_whereabouts_id, 1::smallint, NULL) AS s;

            SELECT s.episode_count, s.day_count
              INTO v_dislike_ep, v_dislike_days
            FROM world.whereabouts_episode_stats(p_agent_id, p_whereabouts_id, (-1)::smallint, NULL) AS s;

            -- Derive candidate valence from eligible evidence so excluded attempts cannot pin it.
            IF v_like_ep > 0 AND v_dislike_ep = 0 THEN
                v_new_valence := 'like';
            ELSIF v_dislike_ep > 0 AND v_like_ep = 0 THEN
                v_new_valence := 'dislike';
            ELSIF v_like_ep > 0 AND v_dislike_ep > 0 THEN
                IF v_like_ep > v_dislike_ep THEN
                    v_new_valence := 'like';
                ELSIF v_dislike_ep > v_like_ep THEN
                    v_new_valence := 'dislike';
                ELSE
                    SELECT CASE WHEN e.sign = 1 THEN 'like' ELSE 'dislike' END
                      INTO v_new_valence
                    FROM world.whereabouts_evidence AS e
                    WHERE e.agent_id = p_agent_id
                      AND e.whereabouts_id = p_whereabouts_id
                      AND NOT e.is_legacy
                      AND e.eligible
                    ORDER BY e.observed_on ASC, e.evidence_seq ASC
                    LIMIT 1;
                END IF;
            END IF;

            v_support_sign := CASE WHEN v_new_valence = 'like' THEN 1 ELSE -1 END;
            IF v_support_sign = 1 THEN
                v_support_ep := v_like_ep;
                v_support_days := v_like_days;
                v_contrary_ep := v_dislike_ep;
            ELSE
                v_support_ep := v_dislike_ep;
                v_support_days := v_dislike_days;
                v_contrary_ep := v_like_ep;
            END IF;
        ELSE
            SELECT s.episode_count, s.day_count
              INTO v_support_ep, v_support_days
            FROM world.whereabouts_episode_stats(p_agent_id, p_whereabouts_id, v_support_sign, NULL) AS s;

            SELECT s.episode_count
              INTO v_contrary_ep
            FROM world.whereabouts_episode_stats(p_agent_id, p_whereabouts_id, (-v_support_sign)::smallint, NULL) AS s;
        END IF;

        SELECT coalesce(bool_or(e.origin_kind = 'world'), false),
               max(e.observed_on::timestamptz)
          INTO v_has_world, v_last_ev
        FROM world.whereabouts_evidence AS e
        WHERE e.agent_id = p_agent_id
          AND e.whereabouts_id = p_whereabouts_id
          AND NOT e.is_legacy
          AND e.eligible
          AND e.sign = v_support_sign;

        SELECT e.statement_time, e.statement_days
          INTO v_latest_entry
        FROM world.whereabouts_evidence AS e
        WHERE e.agent_id = p_agent_id
          AND e.whereabouts_id = p_whereabouts_id
          AND NOT e.is_legacy
          AND e.eligible
          AND e.sign = v_support_sign
        ORDER BY e.observed_on DESC, e.evidence_seq DESC
        LIMIT 1;
        IF FOUND THEN
            v_new_wb_time := v_latest_entry.statement_time;
            v_new_wb_days := v_latest_entry.statement_days;
        ELSE
            v_new_wb_time := NULL;
            v_new_wb_days := '{}'::text[];
        END IF;

        IF v_gate_status = 'adopted' THEN
            SELECT s.episode_count
              INTO v_later_contrary_ep
            FROM world.whereabouts_episode_stats(
                p_agent_id,
                p_whereabouts_id,
                (-v_support_sign)::smallint,
                coalesce(v_row.adopted_after_seq, 0)
            ) AS s;
        END IF;

        v_new_origin := CASE WHEN v_has_world THEN 'world' ELSE 'real' END;
        v_new_status := v_gate_status;
        IF v_gate_status = 'candidate' THEN
            v_new_adopted_at := NULL;
            v_new_adopted_on := NULL;
            v_new_adopted_seq := NULL;
            IF v_support_ep >= 3 AND v_support_days >= 2 AND v_contrary_ep = 0 THEN
                v_new_status := 'adopted';
                v_new_adopted_at := v_at;
                v_new_adopted_on := v_at::date;
                v_new_adopted_seq := v_max_seq;
            END IF;
        ELSIF v_gate_status = 'adopted' THEN
            v_new_adopted_at := v_row.adopted_at;
            v_new_adopted_on := v_row.adopted_on;
            v_new_adopted_seq := v_row.adopted_after_seq;
            IF v_support_ep < 3 OR v_support_days < 2 OR v_later_contrary_ep >= 2 THEN
                v_new_status := 'candidate';
                v_new_adopted_at := NULL;
                v_new_adopted_on := NULL;
                v_new_adopted_seq := NULL;
            END IF;
        END IF;
    END IF;

    UPDATE world.whereabouts
    SET status = v_new_status::world.taste_status,
        valence = v_new_valence::world.taste_valence,
        origin_kind = v_new_origin,
        adopted_at = v_new_adopted_at,
        adopted_on = v_new_adopted_on,
        adopted_after_seq = v_new_adopted_seq,
        last_evidenced_at = v_last_ev,
        whereabouts_time = v_new_wb_time,
        whereabouts_days = v_new_wb_days,
        is_person_entry = v_new_is_person_entry,
        source_message_id = v_new_src_msg,
        source_revision = v_new_src_rev
    WHERE agent_id = p_agent_id AND id = p_whereabouts_id;

    IF v_new_status IS DISTINCT FROM v_row.status::text THEN
        INSERT INTO world.whereabouts_events (
            agent_id, whereabouts_id, reason, changed_by, from_status, to_status, note
        ) VALUES (
            p_agent_id,
            p_whereabouts_id,
            CASE WHEN v_new_status = 'adopted' THEN 'adopted' ELSE 'demoted' END,
            'world',
            v_row.status,
            v_new_status::world.taste_status,
            CASE
                WHEN v_new_status = 'adopted' THEN 'adoption gate satisfied'
                WHEN v_row.is_person_entry THEN 'owner statement source withdrawn'
                WHEN v_later_contrary_ep >= 2 THEN 'two later contrary episodes'
                ELSE 'surviving evidence below gate'
            END
        );
    END IF;

    RETURN QUERY SELECT v_new_status, v_new_origin, v_support_ep, v_support_days, v_contrary_ep;
END $function$;

CREATE FUNCTION world.record_whereabouts_evidence(p_label text, p_valence text, p_sign smallint, p_episode_key text, p_episode_kind text, p_observed_on date, p_source_kind text, p_source_ref text, p_source_revision text, p_message_id bigint, p_goal_id uuid, p_world_event_id uuid, p_observation_id uuid, p_origin_kind text, p_person_asserted boolean, p_made_from_keys text[], p_whereabouts_time text, p_whereabouts_days text[], p_note text, p_at timestamp with time zone)
 RETURNS TABLE(whereabouts_id bigint, status text, origin_kind text, eligible boolean, support_episodes integer, support_days integer, contrary_episodes integer)
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
#variable_conflict use_column
DECLARE
    v_agent text := public.lina_current_agent();
    v_at timestamptz := coalesce(p_at, now());
    v_label text := btrim(coalesce(p_label, ''));
    v_label_hash bytea;
    v_whereabouts_id bigint;
    v_origin text := coalesce(p_origin_kind, 'real');
    v_obs_ok boolean := true;
    v_roots text[];
    v_made_from text[] := coalesce(p_made_from_keys, '{}'::text[]);
    v_event_made_from text[];
    v_eligible boolean;
    v_journal_uid text;
    v_days text[] := coalesce(p_whereabouts_days, '{}'::text[]);
    v_time text := nullif(btrim(coalesce(p_whereabouts_time, '')), '');
    v_day text;
    v_res record;
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required to record taste evidence'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_valence NOT IN ('like', 'dislike') OR p_sign NOT IN (-1, 1) THEN
        RAISE EXCEPTION 'valence must be like/dislike and sign must be -1 or 1'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NOT world.valid_taste_label(v_label) THEN
        RAISE EXCEPTION 'taste label must be a short noun phrase without sentences or instructions'
            USING ERRCODE = 'check_violation';
    END IF;
    IF world.is_protected_taste_ground(v_label) THEN
        RAISE EXCEPTION 'taste candidate touches protected ground and cannot be written'
            USING ERRCODE = 'check_violation';
    END IF;
    IF v_time IS NOT NULL AND (NOT world.valid_taste_label(v_time) OR world.is_protected_taste_ground(v_time)) THEN
        RAISE EXCEPTION 'whereabouts time label is invalid or touches protected ground'
            USING ERRCODE = 'check_violation';
    END IF;
    FOREACH v_day IN ARRAY v_days LOOP
        IF NOT world.valid_taste_label(v_day) OR world.is_protected_taste_ground(v_day) THEN
            RAISE EXCEPTION 'whereabouts day label is invalid or touches protected ground'
                USING ERRCODE = 'check_violation';
        END IF;
    END LOOP;
    IF p_episode_key IS NULL OR btrim(p_episode_key) = '' THEN
        RAISE EXCEPTION 'episode_key must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_source_ref IS NULL OR btrim(p_source_ref) = '' OR p_source_revision IS NULL OR btrim(p_source_revision) = '' THEN
        RAISE EXCEPTION 'source_ref and source_revision must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_source_kind = 'person_entry' THEN
        RAISE EXCEPTION 'use world.state_whereabouts for owner-stated whereabouts'
            USING ERRCODE = 'check_violation';
    END IF;

    -- Lock order: talk.messages -> world.shared_events -> world.observations -> world.whereabouts.
    IF p_message_id IS NOT NULL AND NOT talk.lock_taste_message_source(
        v_agent,
        p_message_id,
        p_source_revision,
        false
    ) THEN
        RAISE EXCEPTION 'cited source message is missing, forgotten, stale, or not owned by the calling agent'
            USING ERRCODE = 'check_violation';
    END IF;

    -- Lock world.shared_events -> world.observations before world.whereabouts to match 0340 lock order.
    IF p_episode_kind = 'world_event' THEN
        IF p_world_event_id IS NULL OR p_observation_id IS NULL THEN
            RAISE EXCEPTION 'world_event evidence requires world_event_id and observation_id'
                USING ERRCODE = 'check_violation';
        END IF;
        v_origin := 'world';
        SELECT o.stands, o.root_source_keys, o.made_from_keys INTO v_obs_ok, v_roots, v_event_made_from
        FROM world.lock_episode(p_world_event_id, p_observation_id) AS o;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'observation must belong to the calling agent and event'
                USING ERRCODE = 'check_violation';
        END IF;
        SELECT coalesce(array_agg(DISTINCT k ORDER BY k), '{}'::text[])
          INTO v_made_from
        FROM unnest(v_made_from || v_event_made_from) AS k
        WHERE k IS NOT NULL AND btrim(k) <> '';
    ELSE
        IF p_world_event_id IS NOT NULL OR p_observation_id IS NOT NULL THEN
            RAISE EXCEPTION 'non-world evidence must not carry world event or observation ids'
                USING ERRCODE = 'check_violation';
        END IF;
        v_roots := ARRAY[btrim(p_episode_key)];
        SELECT coalesce(array_agg(DISTINCT k ORDER BY k), '{}'::text[])
          INTO v_made_from
        FROM unnest(v_made_from) AS k
        WHERE k IS NOT NULL AND btrim(k) <> '';
    END IF;

    v_label_hash := sha256(convert_to(v_label, 'UTF8'));
    SELECT t.id INTO v_whereabouts_id
    FROM world.whereabouts AS t
    WHERE t.agent_id = v_agent
      AND t.target_kind = 'whereabouts'
      AND t.label_hash = v_label_hash
      AND t.entry_mode = 'episode'
      AND t.status <> 'forgotten'
    FOR UPDATE;

    IF NOT FOUND THEN
        INSERT INTO world.whereabouts (
            agent_id, target_kind, label, label_hash, valence, status,
            entry_mode, record_kind, origin_kind
        ) VALUES (
            v_agent, 'whereabouts', v_label, v_label_hash, p_valence::world.taste_valence, 'candidate',
            'episode', 'whereabouts', 'real'
        )
        RETURNING id INTO v_whereabouts_id;

        INSERT INTO world.whereabouts_events (
            agent_id, whereabouts_id, reason, changed_by, to_status, source_ref, source_revision, note
        ) VALUES (
            v_agent, v_whereabouts_id, 'created', 'world', 'candidate',
            btrim(p_source_ref), btrim(p_source_revision), p_note
        );
    END IF;

    -- Rule 3 (agent's own reaction only; not assertion/summary/other agent/outside/inner/hypothetical)
    -- and Rule 7 (event made_from this taste or its derived ancestors cannot feed itself).
    v_eligible :=
        p_source_kind = 'agent_reaction'
        AND NOT coalesce(p_person_asserted, false)
        AND v_obs_ok
        AND NOT EXISTS (
            SELECT 1
            FROM unnest(v_made_from) AS mk
            WHERE mk IN (
                'taste:' || v_whereabouts_id::text,
                'world:taste:' || v_whereabouts_id::text,
                'whereabouts:' || v_whereabouts_id::text
            )
        );

    v_journal_uid := btrim(p_episode_key) || '|' || btrim(p_source_ref);

    INSERT INTO world.whereabouts_evidence (
        agent_id, whereabouts_id, journal_uid, message_uids, observed_on, sign, note,
        is_legacy, episode_key, episode_kind, source_kind, source_ref, source_revision,
        message_id, goal_id, world_event_id, observation_id, origin_kind,
        person_asserted, root_source_keys, made_from_keys,
        statement_time, statement_days, eligible, created_at
    ) VALUES (
        v_agent, v_whereabouts_id, v_journal_uid, '{}'::text[], p_observed_on, p_sign, p_note,
        false, btrim(p_episode_key), p_episode_kind, p_source_kind, btrim(p_source_ref), btrim(p_source_revision),
        p_message_id, p_goal_id, p_world_event_id, p_observation_id, v_origin,
        coalesce(p_person_asserted, false), v_roots, v_made_from,
        v_time, v_days, v_eligible, v_at
    )
    ON CONFLICT (agent_id, whereabouts_id, journal_uid) DO NOTHING;

    IF FOUND THEN
        INSERT INTO world.whereabouts_events (
            agent_id, whereabouts_id, reason, changed_by, source_ref, source_revision, note
        ) VALUES (
            v_agent, v_whereabouts_id, 'evidence_added', 'world',
            btrim(p_source_ref), btrim(p_source_revision), p_note
        );
    END IF;

    SELECT * INTO v_res FROM world.recompute_whereabouts_state(v_agent, v_whereabouts_id, v_at);
    RETURN QUERY SELECT v_whereabouts_id, v_res.status, v_res.origin_kind, v_eligible,
                        v_res.support_episodes, v_res.support_days, v_res.contrary_episodes;
END $function$;

CREATE OR REPLACE FUNCTION world.state_whereabouts(p_place text, p_time_of_day text, p_days text[], p_observed_on date, p_source_ref text, p_source_revision text, p_message_id bigint, p_note text, p_at timestamp with time zone)
 RETURNS bigint
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_agent text := public.lina_current_agent();
    v_at timestamptz := coalesce(p_at, now());
    v_place text := btrim(coalesce(p_place, ''));
    v_time text := nullif(btrim(coalesce(p_time_of_day, '')), '');
    v_days text[] := coalesce(p_days, '{}'::text[]);
    v_day text;
    v_label_hash bytea;
    v_whereabouts_id bigint;
    v_journal_uid text;
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required to state whereabouts'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_message_id IS NULL THEN
        RAISE EXCEPTION 'owner-stated whereabouts requires source message_id'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NOT world.valid_taste_label(v_place) OR world.is_protected_taste_ground(v_place) THEN
        RAISE EXCEPTION 'whereabouts place label is invalid or touches protected ground'
            USING ERRCODE = 'check_violation';
    END IF;
    IF v_time IS NOT NULL AND (NOT world.valid_taste_label(v_time) OR world.is_protected_taste_ground(v_time)) THEN
        RAISE EXCEPTION 'whereabouts time label is invalid or touches protected ground'
            USING ERRCODE = 'check_violation';
    END IF;
    FOREACH v_day IN ARRAY v_days LOOP
        IF NOT world.valid_taste_label(v_day) OR world.is_protected_taste_ground(v_day) THEN
            RAISE EXCEPTION 'whereabouts day label is invalid or touches protected ground'
                USING ERRCODE = 'check_violation';
        END IF;
    END LOOP;
    IF p_source_ref IS NULL OR btrim(p_source_ref) = '' OR p_source_revision IS NULL OR btrim(p_source_revision) = '' THEN
        RAISE EXCEPTION 'source_ref and source_revision must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NOT talk.lock_taste_message_source(
        v_agent,
        p_message_id,
        p_source_revision,
        true
    ) THEN
        RAISE EXCEPTION 'owner whereabouts source message is missing, forgotten, stale, or not from the owner'
            USING ERRCODE = 'check_violation';
    END IF;

    v_label_hash := sha256(convert_to(v_place, 'UTF8'));
    SELECT t.id INTO v_whereabouts_id
    FROM world.whereabouts AS t
    WHERE t.agent_id = v_agent
      AND t.target_kind = 'whereabouts'
      AND t.label_hash = v_label_hash
      AND t.entry_mode = 'episode'
      AND t.status <> 'forgotten'
    FOR UPDATE;

    IF NOT FOUND THEN
        INSERT INTO world.whereabouts (
            agent_id, target_kind, label, label_hash, valence, status,
            entry_mode, record_kind, origin_kind, whereabouts_time, whereabouts_days,
            is_person_entry, source_message_id, source_revision
        ) VALUES (
            v_agent, 'whereabouts', v_place, v_label_hash, 'like', 'candidate',
            'episode', 'whereabouts', 'real', v_time, v_days,
            true, p_message_id, btrim(p_source_revision)
        )
        RETURNING id INTO v_whereabouts_id;
    ELSE
        UPDATE world.whereabouts
        SET is_person_entry = true
        WHERE agent_id = v_agent AND id = v_whereabouts_id;
    END IF;

    v_journal_uid := 'person_entry|' || btrim(p_source_ref);
    INSERT INTO world.whereabouts_evidence (
        agent_id, whereabouts_id, journal_uid, message_uids, observed_on, sign, note,
        is_legacy, episode_key, episode_kind, source_kind, source_ref, source_revision,
        message_id, origin_kind, person_asserted, root_source_keys, made_from_keys,
        statement_time, statement_days, eligible, created_at
    ) VALUES (
        v_agent, v_whereabouts_id, v_journal_uid, '{}'::text[], p_observed_on, 1, p_note,
        false, 'person_entry:' || p_message_id::text, 'conversation', 'person_entry',
        btrim(p_source_ref), btrim(p_source_revision), p_message_id, 'real', false,
        ARRAY['person_entry:' || p_message_id::text], '{}'::text[],
        v_time, v_days, false, v_at
    )
    ON CONFLICT (agent_id, whereabouts_id, journal_uid) DO UPDATE SET
        observed_on = EXCLUDED.observed_on,
        source_revision = EXCLUDED.source_revision,
        message_id = EXCLUDED.message_id,
        statement_time = EXCLUDED.statement_time,
        statement_days = EXCLUDED.statement_days,
        note = EXCLUDED.note;

    INSERT INTO world.whereabouts_events (
        agent_id, whereabouts_id, reason, changed_by, source_ref, source_revision, note
    ) VALUES (
        v_agent, v_whereabouts_id, 'whereabouts_stated', 'owner',
        btrim(p_source_ref), btrim(p_source_revision), p_note
    );

    PERFORM world.recompute_whereabouts_state(v_agent, v_whereabouts_id, v_at);
    RETURN v_whereabouts_id;
END $function$;

CREATE FUNCTION world.record_whereabouts_disagreement(p_whereabouts_id bigint, p_source_ref text, p_source_revision text, p_note text, p_at timestamp with time zone)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_agent text := public.lina_current_agent();
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    PERFORM 1 FROM world.whereabouts
    WHERE agent_id = v_agent AND id = p_whereabouts_id AND entry_mode = 'episode' AND status <> 'forgotten'
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'taste not found for calling agent' USING ERRCODE = 'check_violation';
    END IF;
    INSERT INTO world.whereabouts_events (
        agent_id, whereabouts_id, reason, changed_by, source_ref, source_revision, note, changed_at
    ) VALUES (
        v_agent, p_whereabouts_id, 'disagreed', 'owner',
        btrim(p_source_ref), btrim(p_source_revision), p_note, coalesce(p_at, now())
    );
END $function$;

CREATE FUNCTION world.record_whereabouts_fact_correction(p_whereabouts_id bigint, p_source_ref text, p_source_revision text, p_note text, p_at timestamp with time zone)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_agent text := public.lina_current_agent();
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE world.whereabouts
    SET contested = true
    WHERE agent_id = v_agent AND id = p_whereabouts_id AND entry_mode = 'episode' AND status <> 'forgotten';
    IF NOT FOUND THEN
        RAISE EXCEPTION 'taste not found for calling agent' USING ERRCODE = 'check_violation';
    END IF;
    INSERT INTO world.whereabouts_events (
        agent_id, whereabouts_id, reason, changed_by, source_ref, source_revision, note, changed_at
    ) VALUES (
        v_agent, p_whereabouts_id, 'fact_correction', 'owner',
        btrim(p_source_ref), btrim(p_source_revision), p_note, coalesce(p_at, now())
    );
END $function$;

CREATE FUNCTION world.set_whereabouts_topic_stopped(p_whereabouts_id bigint, p_stopped boolean, p_source_ref text, p_at timestamp with time zone)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_agent text := public.lina_current_agent();
    v_at timestamptz := coalesce(p_at, now());
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE world.whereabouts
    SET topic_stopped_at = CASE WHEN p_stopped THEN v_at ELSE NULL END
    WHERE agent_id = v_agent AND id = p_whereabouts_id AND entry_mode = 'episode' AND status <> 'forgotten';
    IF NOT FOUND THEN
        RAISE EXCEPTION 'taste not found for calling agent' USING ERRCODE = 'check_violation';
    END IF;
    INSERT INTO world.whereabouts_events (
        agent_id, whereabouts_id, reason, changed_by, source_ref, changed_at
    ) VALUES (
        v_agent, p_whereabouts_id,
        CASE WHEN p_stopped THEN 'topic_stopped' ELSE 'topic_resumed' END,
        'owner', nullif(btrim(coalesce(p_source_ref, '')), ''), v_at
    );
END $function$;

CREATE FUNCTION world.forget_whereabouts_quotes(p_agent_id text, p_message_id bigint, p_uid text)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    v_whereabouts_id bigint;
BEGIN
    UPDATE world.whereabouts_events AS h
    SET note = NULL
    WHERE h.agent_id = p_agent_id
      AND h.note IS NOT NULL
      AND (h.source_ref = 'msg:' || p_uid
           OR h.source_revision ~ ('^' || p_message_id || ':[0-9]+$')
           OR EXISTS (
               SELECT
               FROM world.whereabouts_evidence AS e
               WHERE e.agent_id = h.agent_id AND e.whereabouts_id = h.whereabouts_id AND e.message_id = p_message_id
                 AND e.source_ref = h.source_ref
           ));
    UPDATE world.whereabouts_evidence AS e
    SET note = NULL
    WHERE e.agent_id = p_agent_id
      AND e.note IS NOT NULL
      AND (e.message_id = p_message_id
           OR e.source_ref = 'msg:' || p_uid
           OR (e.is_legacy AND (e.journal_uid = p_uid OR p_uid = ANY (e.message_uids))));
    FOR v_whereabouts_id IN
        SELECT t.id
        FROM world.whereabouts AS t
        WHERE t.agent_id = p_agent_id
          AND t.entry_mode = 'episode'
          AND t.status = 'candidate'
          AND NOT t.is_person_entry
          AND (EXISTS (
              SELECT
              FROM world.whereabouts_evidence AS e
              WHERE e.agent_id = t.agent_id AND e.whereabouts_id = t.id AND e.message_id = p_message_id
          ) OR EXISTS (
              SELECT
              FROM world.whereabouts_events AS h
              WHERE h.agent_id = t.agent_id AND h.whereabouts_id = t.id AND h.reason = 'topic_stopped'
                AND h.source_ref = 'msg:' || p_uid
          ))
          AND NOT (t.topic_stopped_at IS NOT NULL AND EXISTS (
              SELECT
              FROM world.whereabouts_events AS h
              WHERE h.agent_id = t.agent_id AND h.whereabouts_id = t.id AND h.reason = 'topic_stopped'
                AND talk.message_names(h.agent_id, h.source_ref, t.label)
          ))
          AND NOT EXISTS (
              SELECT
              FROM world.whereabouts_evidence AS e
              WHERE e.agent_id = t.agent_id AND e.whereabouts_id = t.id
                AND (e.message_id IS NULL OR talk.message_stands(e.agent_id, e.message_id))
          )
        ORDER BY t.id
        FOR UPDATE
    LOOP
        DELETE FROM world.whereabouts_evidence WHERE agent_id = p_agent_id AND whereabouts_id = v_whereabouts_id;
        DELETE FROM world.whereabouts WHERE agent_id = p_agent_id AND id = v_whereabouts_id;
    END LOOP;
    FOR v_whereabouts_id IN
        UPDATE world.whereabouts_evidence AS e
        SET statement_time = NULL, statement_days = '{}'
        FROM world.whereabouts AS t
        WHERE t.agent_id = e.agent_id AND t.id = e.whereabouts_id
          AND t.entry_mode = 'episode' AND t.status = 'candidate' AND NOT t.is_person_entry
          AND e.agent_id = p_agent_id AND e.message_id = p_message_id
          AND NOT talk.message_stands(e.agent_id, e.message_id)
          AND (e.statement_time IS NOT NULL OR e.statement_days <> '{}')
        RETURNING e.whereabouts_id
    LOOP
        PERFORM world.recompute_whereabouts_state(p_agent_id, v_whereabouts_id, now());
    END LOOP;
END $function$;

CREATE OR REPLACE FUNCTION talk.tastes_forget_quotes()
 RETURNS trigger
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    PERFORM memory.forget_taste_quotes(NEW.agent_id, NEW.message_id, NEW.uid);
    PERFORM world.forget_whereabouts_quotes(NEW.agent_id, NEW.message_id, NEW.uid);
    RETURN NULL;
END $function$;

-- What both owners ask.

CREATE FUNCTION memory.is_real_taste(p_id text)
 RETURNS boolean
 LANGUAGE sql
 STABLE SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
    SELECT EXISTS (SELECT FROM memory.tastes AS t WHERE t.origin_kind = 'real' AND t.id::text = p_id);
$function$;

CREATE FUNCTION world.are_real_whereabouts(p_id text)
 RETURNS boolean
 LANGUAGE sql
 STABLE SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
    SELECT EXISTS (SELECT FROM world.whereabouts AS w WHERE w.origin_kind = 'real' AND w.id::text = p_id);
$function$;

-- Whether evidence rests on a real conversation alone, so that it counts while World is off. A key may name a taste or
-- whereabouts, so the core asks both owners.
CREATE FUNCTION public.forms_while_off(p_episode_kind text, p_origin_kind text, p_source_kind text, p_keys text[])
 RETURNS boolean
 LANGUAGE sql
 STABLE
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
    SELECT p_episode_kind = 'conversation'
        AND p_origin_kind = 'real'
        AND p_source_kind <> 'inner_note'
        AND NOT EXISTS (
            SELECT FROM unnest(p_keys) AS k,
                -- \s alone leaves out the no-break and wide spaces.
                regexp_replace(lower(k), '[\s\u00a0\u2000-\u200b\u202f\u3000\ufeff]+', '', 'g') AS key,
                substring(key FROM '^[a-z]+:0*([1-9][0-9]*)$') AS id
            WHERE key ~ '^(world|obs|post|inner):'
                OR (key ~ '^(taste|whereabouts):'
                    AND (memory.is_real_taste(id) OR world.are_real_whereabouts(id)) IS NOT TRUE)
        );
$function$;

-- The one place where the store refuses evidence while World is off, for tastes and whereabouts alike.
CREATE FUNCTION world.refuse_evidence_while_off()
 RETURNS trigger
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    IF NOT public.forms_while_off(
        NEW.episode_kind, NEW.origin_kind, NEW.source_kind, NEW.made_from_keys || NEW.episode_key || NEW.source_ref
    ) THEN
        PERFORM world.require_active_generation(
            NULL,
            (SELECT e.occurred_at FROM world.shared_events AS e WHERE e.event_id = NEW.world_event_id)
        );
    END IF;
    RETURN NEW;
END $function$;

-- The guards the tables of memory need are its own, with the bodies and errors of the ones in world. Those stay as they
-- are and guard whereabouts and events.
CREATE FUNCTION memory.taste_episode_guard()
 RETURNS trigger
 LANGUAGE plpgsql
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    IF TG_OP = 'DELETE' THEN
        IF OLD.entry_mode = 'episode' AND current_user = 'lina_app' THEN
            RAISE EXCEPTION 'episode-managed taste records can only be written by the World domain'
                USING ERRCODE = 'insufficient_privilege';
        END IF;
        RETURN OLD;
    END IF;
    IF TG_OP = 'UPDATE' AND OLD.entry_mode IS DISTINCT FROM NEW.entry_mode THEN
        RAISE EXCEPTION 'taste entry_mode is immutable'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.entry_mode = 'episode' THEN
        IF current_user = 'lina_app' THEN
            RAISE EXCEPTION 'episode-managed taste records can only be written by the World domain'
                USING ERRCODE = 'insufficient_privilege';
        END IF;
        IF TG_OP = 'UPDATE' AND OLD.status = 'forgotten' THEN
            RAISE EXCEPTION 'taste tombstones are immutable'
                USING ERRCODE = 'check_violation';
        END IF;
        IF TG_OP = 'UPDATE' AND
            (NEW.agent_id, NEW.id, NEW.record_kind, NEW.target_kind, NEW.first_seen, NEW.label) IS DISTINCT FROM
            (OLD.agent_id, OLD.id, OLD.record_kind, OLD.target_kind, OLD.first_seen, OLD.label)
            AND NEW.status <> 'forgotten' THEN
            RAISE EXCEPTION 'taste identity is immutable'
                USING ERRCODE = 'check_violation';
        END IF;
        IF NEW.status <> 'forgotten' THEN
            NEW.label_hash := sha256(convert_to(NEW.label, 'UTF8'));
        END IF;
    END IF;
    RETURN NEW;
END $function$;

CREATE FUNCTION memory.taste_episode_evidence_guard()
 RETURNS trigger
 LANGUAGE plpgsql
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    IF TG_OP = 'DELETE' THEN
        IF NOT OLD.is_legacy AND current_user = 'lina_app' THEN
            RAISE EXCEPTION 'episode taste evidence can only be written by the World domain'
                USING ERRCODE = 'insufficient_privilege';
        END IF;
        RETURN OLD;
    END IF;
    IF TG_OP = 'UPDATE' AND OLD.is_legacy IS DISTINCT FROM NEW.is_legacy THEN
        RAISE EXCEPTION 'taste evidence is_legacy is immutable'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NOT NEW.is_legacy AND current_user = 'lina_app' THEN
        RAISE EXCEPTION 'episode taste evidence can only be written by the World domain'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN NEW;
END $function$;

CREATE FUNCTION memory.taste_episode_event_guard()
 RETURNS trigger
 LANGUAGE plpgsql
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    IF current_user = 'lina_app' AND NEW.reason IN (
        'adopted', 'demoted', 'disagreed', 'fact_correction', 'topic_stopped',
        'topic_resumed', 'source_withdrawn', 'evidence_added', 'contested', 'whereabouts_stated'
    ) THEN
        RAISE EXCEPTION 'episode taste events can only be written by the World domain'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN NEW;
END $function$;

CREATE FUNCTION memory.enforce_fiction_origin()
 RETURNS trigger
 LANGUAGE plpgsql
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    IF NEW.origin IS DISTINCT FROM 'world' THEN
        RAISE EXCEPTION 'world record origin must be world'
            USING ERRCODE = 'check_violation';
    END IF;
    IF TG_OP = 'UPDATE' AND OLD.origin IS DISTINCT FROM NEW.origin THEN
        RAISE EXCEPTION 'world record origin is immutable'
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $function$;

DROP TRIGGER friendships_lock_origin ON memory.friendships;
CREATE TRIGGER friendships_lock_origin BEFORE INSERT OR UPDATE ON memory.friendships FOR EACH ROW EXECUTE FUNCTION memory.enforce_fiction_origin();
DROP TRIGGER friendship_events_lock_origin ON memory.friendship_events;
CREATE TRIGGER friendship_events_lock_origin BEFORE INSERT OR UPDATE ON memory.friendship_events FOR EACH ROW EXECUTE FUNCTION memory.enforce_fiction_origin();

CREATE TRIGGER taste_episode_event_guard BEFORE INSERT ON memory.taste_events FOR EACH ROW EXECUTE FUNCTION memory.taste_episode_event_guard();
CREATE TRIGGER taste_events_append_only BEFORE INSERT OR DELETE OR UPDATE ON memory.taste_events FOR EACH ROW EXECUTE FUNCTION memory.taste_keep_history();
CREATE TRIGGER taste_check_evidence BEFORE INSERT ON memory.taste_evidence FOR EACH ROW WHEN (new.is_legacy) EXECUTE FUNCTION memory.taste_check_evidence();
CREATE TRIGGER taste_check_evidence_change BEFORE UPDATE ON memory.taste_evidence FOR EACH ROW WHEN ((new.is_legacy AND ((new.note IS NOT NULL) OR ((((((((new.agent_id IS DISTINCT FROM old.agent_id) OR (new.taste_id IS DISTINCT FROM old.taste_id)) OR (new.journal_uid IS DISTINCT FROM old.journal_uid)) OR (new.message_uids IS DISTINCT FROM old.message_uids)) OR (new.observed_on IS DISTINCT FROM old.observed_on)) OR ((new.route)::text IS DISTINCT FROM (old.route)::text)) OR (new.sign IS DISTINCT FROM old.sign)) OR ((new.weight)::numeric IS DISTINCT FROM (old.weight)::numeric))))) EXECUTE FUNCTION memory.taste_check_evidence();
CREATE TRIGGER taste_episode_evidence_guard BEFORE INSERT OR DELETE OR UPDATE ON memory.taste_evidence FOR EACH ROW EXECUTE FUNCTION memory.taste_episode_evidence_guard();
CREATE TRIGGER taste_evidence_world_off BEFORE INSERT ON memory.taste_evidence FOR EACH ROW WHEN ((NOT new.is_legacy)) EXECUTE FUNCTION world.refuse_evidence_while_off();
CREATE TRIGGER taste_episode_guard BEFORE INSERT OR DELETE OR UPDATE ON memory.tastes FOR EACH ROW EXECUTE FUNCTION memory.taste_episode_guard();
CREATE TRIGGER taste_turned BEFORE UPDATE ON memory.tastes FOR EACH ROW WHEN (((old.entry_mode = 'episode'::text) AND ((old.status)::text = 'adopted'::text) AND ((new.status)::text = 'candidate'::text))) EXECUTE FUNCTION memory.taste_turned();
CREATE TRIGGER taste_write_legacy_del BEFORE DELETE ON memory.tastes FOR EACH ROW WHEN ((old.entry_mode = 'legacy'::text)) EXECUTE FUNCTION memory.taste_write();
CREATE TRIGGER taste_write_legacy_ins_upd BEFORE INSERT OR UPDATE ON memory.tastes FOR EACH ROW WHEN ((new.entry_mode = 'legacy'::text)) EXECUTE FUNCTION memory.taste_write();

CREATE TRIGGER whereabouts_event_guard BEFORE INSERT ON world.whereabouts_events FOR EACH ROW EXECUTE FUNCTION world.taste_episode_event_guard();
CREATE TRIGGER whereabouts_events_append_only BEFORE INSERT OR DELETE OR UPDATE ON world.whereabouts_events FOR EACH ROW EXECUTE FUNCTION world.whereabouts_keep_history();
CREATE TRIGGER whereabouts_evidence_guard BEFORE INSERT OR DELETE OR UPDATE ON world.whereabouts_evidence FOR EACH ROW EXECUTE FUNCTION world.taste_episode_evidence_guard();
CREATE TRIGGER whereabouts_evidence_world_off BEFORE INSERT ON world.whereabouts_evidence FOR EACH ROW EXECUTE FUNCTION world.refuse_evidence_while_off();
CREATE TRIGGER whereabouts_guard BEFORE INSERT OR DELETE OR UPDATE ON world.whereabouts FOR EACH ROW EXECUTE FUNCTION world.taste_episode_guard();

-- Both schemas give lina_app rights on every new table and sequence, and Postgres lets everyone run a new function.
-- These are the rights the originals had.

REVOKE ALL ON memory.tastes, memory.taste_evidence, memory.taste_events,
    world.whereabouts, world.whereabouts_evidence, world.whereabouts_events FROM PUBLIC, lina_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON memory.tastes, memory.taste_evidence, memory.taste_events,
    world.whereabouts, world.whereabouts_evidence, world.whereabouts_events TO lina_app;

REVOKE ALL ON FUNCTION
    world.mood_pace_of(text),
    world.witness_of(uuid, text),
    world.lock_episode(uuid, uuid),
    world.is_whereabouts_place(text, text),
    world.are_real_whereabouts(text),
    world.whereabouts_episode_stats(text, bigint, smallint, bigint),
    world.recompute_whereabouts_state(text, bigint, timestamptz),
    world.forget_whereabouts_quotes(text, bigint, text),
    world.refuse_evidence_while_off(),
    world.record_private_exchange(bigint, uuid, timestamptz, text[], text, uuid, text, jsonb, text[], text, jsonb),
    world.record_shared_work_event(bigint, uuid, timestamptz, text[], text, uuid, text, text[], text, jsonb),
    world.record_heard_account(bigint, text, uuid, text, timestamptz),
    world.record_post_read(bigint, text, uuid, timestamptz),
    memory.record_friendship_signal(text, text, uuid, text, text, text, timestamptz),
    memory.apply_peer_updates(uuid, text, jsonb, timestamptz),
    memory.is_real_taste(text),
    memory.taste_episode_guard(),
    memory.taste_episode_evidence_guard(),
    memory.taste_episode_event_guard(),
    memory.enforce_fiction_origin(),
    public.forms_while_off(text, text, text, text[])
    FROM PUBLIC, lina_app;

REVOKE ALL ON FUNCTION
    memory.record_taste_evidence(text, text, text, smallint, text, text, date, text, text, text, bigint, uuid, uuid, uuid, text, boolean, text[], text, timestamptz, boolean, text),
    world.record_whereabouts_evidence(text, text, smallint, text, text, date, text, text, text, bigint, uuid, uuid, uuid, text, boolean, text[], text, text[], text, timestamptz),
    world.record_whereabouts_disagreement(bigint, text, text, text, timestamptz),
    world.record_whereabouts_fact_correction(bigint, text, text, text, timestamptz),
    world.set_whereabouts_topic_stopped(bigint, boolean, text, timestamptz)
    FROM PUBLIC;
GRANT EXECUTE ON FUNCTION
    memory.record_taste_evidence(text, text, text, smallint, text, text, date, text, text, text, bigint, uuid, uuid, uuid, text, boolean, text[], text, timestamptz, boolean, text),
    world.record_whereabouts_evidence(text, text, smallint, text, text, date, text, text, text, bigint, uuid, uuid, uuid, text, boolean, text[], text, text[], text, timestamptz),
    world.record_whereabouts_disagreement(bigint, text, text, text, timestamptz),
    world.record_whereabouts_fact_correction(bigint, text, text, text, timestamptz),
    world.set_whereabouts_topic_stopped(bigint, boolean, text, timestamptz)
    TO lina_app;
