-- Migration 0204 dropped the tables no code reads and kept the ones tests still named. These 13 tables and 4 views are
-- those: nothing of the core, the app, the engine, the library or the helper reads or writes one, and no view,
-- function, trigger or default that stays does. Every object is named and nothing cascades, so an object this file
-- does not know stops the migration instead of going with it.

DROP VIEW brain.dream_metrics, brain.proposal_acceptance, memory.message_source_speakers, work.goal_retro;

-- The rule offers: five functions over one table.
DROP FUNCTION
    memory.answer_rule_offer(uuid, text, text, text), memory.make_rule_offer(uuid, text, text, text),
    memory.rule_offer_fingerprint(uuid, text, text, jsonb), memory.rule_offer_input(uuid, text),
    memory.rule_offer_members();

-- A page's root was only its key to brain.roots, and brain.index never set it. Its unique constraint with the path
-- goes with the column.
ALTER TABLE brain.pages DROP COLUMN root_id;

DROP TABLE
    -- brain: the roots and the timeline that migration 0077 moved into lines, the dream cycles and their proposals
    brain.cycle_lock, brain.dream_cycles, brain.proposals, brain.roots, brain.timeline,
    -- memory: identities, the labeled Korean set, the rule offers, the word list
    memory.identities, memory.identity_keys, memory.korean_eval_baselines, memory.korean_eval_texts,
    memory.rule_offers, memory.word_list, memory.word_pairs,
    -- work: corrections, which only the view above read
    work.corrections;

-- The role lina_refiner wrote the two word tables and held nothing else. As 0204 did for honcho: a role belongs to the
-- cluster, so it is dropped once no other database of the cluster holds a grant to it. A store restored into a
-- cluster without the role holds no grant to take away.
DO $$
DECLARE
    this oid := (SELECT oid FROM pg_database WHERE datname = current_database());
    here bigint;
    elsewhere bigint;
BEGIN
    IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'lina_refiner') THEN
        RETURN;
    END IF;
    REVOKE ALL ON SCHEMA memory FROM lina_refiner;
    SELECT count(*) FILTER (WHERE dbid = this), count(*) FILTER (WHERE dbid <> this)
    INTO here, elsewhere
    FROM pg_shdepend WHERE refclassid = 'pg_authid'::regclass AND refobjid = 'lina_refiner'::regrole;
    IF here > 0 THEN
        RAISE EXCEPTION 'role lina_refiner still owns or may use % object(s) of this database', here;
    END IF;
    IF elsewhere = 0 THEN
        DROP ROLE lina_refiner;
    END IF;
END $$;
