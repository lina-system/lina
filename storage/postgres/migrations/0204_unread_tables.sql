-- The store kept 88 tables that no code reads: the earlier context engine's schema ctx, the first work model
-- of 0004, and tables of features that are gone. It also kept the role honcho, made with LOGIN and a published
-- default password, for a server that never shipped. This removes them. Every object is named and nothing cascades,
-- so a table, a privilege or an object this file does not know stops the migration instead of going with it.

-- brain.index deleted a gone page's atoms only because their key to the page would refuse the commit. With the
-- atoms table gone it is the function of 0136 without that delete.
CREATE OR REPLACE FUNCTION brain.index(head text, pages jsonb) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    -- A page whose file is gone goes with its lines.
    DELETE FROM brain.pages AS p
    WHERE p.path IS NOT NULL
        AND NOT EXISTS (SELECT 1 FROM jsonb_array_elements(index.pages) AS f
                        WHERE normalize(f->>'slug', NFC) = p.slug);

    WITH files AS (
        SELECT normalize(f.slug, NFC) AS slug, normalize(f.path, NFC) AS path, f.type,
            normalize(f.title, NFC) AS title, f.compiled, f.sha256,
            nullif(btrim(normalize(f.person, NFC)), '') AS person
        FROM jsonb_to_recordset(index.pages)
            AS f(slug text, path text, type text, title text, compiled text, sha256 text, person text)
    ), changed AS (
        UPDATE brain.pages AS p
        SET path = files.path, title = files.title, compiled_truth = files.compiled, content_sha256 = files.sha256,
            type = coalesce(files.type, p.type), marked_person = files.person,
            compiled_at = CASE WHEN p.content_sha256 IS DISTINCT FROM files.sha256 THEN now() ELSE p.compiled_at END
        FROM files
        WHERE p.slug = files.slug
            AND (p.content_sha256, p.path, p.title, p.marked_person)
                IS DISTINCT FROM (files.sha256, files.path, files.title, files.person)
    )
    INSERT INTO brain.pages (slug, path, type, title, compiled_truth, content_sha256, marked_person)
    SELECT files.slug, files.path, coalesce(files.type, 'concept'), files.title, files.compiled, files.sha256,
        files.person
    FROM files
    WHERE NOT EXISTS (SELECT 1 FROM brain.pages AS p WHERE p.slug = files.slug);

    -- The files' lines, one for each text of a page (the first one's date and grade), against the rows of the files'
    -- lines. A line with no date keeps the day it was first indexed.
    WITH wanted AS (
        SELECT DISTINCT ON (f.slug, l.line->>'text') f.slug, l.line->>'text' AS text,
            (l.line->>'at')::date AS at, l.line->>'grade' AS grade, f.n, l.n AS m
        FROM (SELECT normalize(e.page->>'slug', NFC) AS slug, e.page->'lines' AS lines, e.n
              FROM jsonb_array_elements(index.pages) WITH ORDINALITY AS e(page, n)) AS f,
            jsonb_array_elements(f.lines) WITH ORDINALITY AS l(line, n)
        ORDER BY f.slug, l.line->>'text', l.n
    ), left_file AS (
        DELETE FROM brain.lines AS b
        WHERE b.in_file
            AND NOT EXISTS (SELECT 1 FROM wanted WHERE wanted.slug = b.page_slug AND wanted.text = b.text)
    ), stayed AS (
        UPDATE brain.lines AS b SET at = coalesce(wanted.at, b.at), grade = wanted.grade
        FROM wanted
        WHERE b.page_slug = wanted.slug AND b.in_file AND b.text = wanted.text
            AND (b.at, b.grade) IS DISTINCT FROM (coalesce(wanted.at, b.at), wanted.grade)
    )
    INSERT INTO brain.lines (page_slug, at, grade, text, in_file)
    SELECT wanted.slug, coalesce(wanted.at, current_date), wanted.grade, wanted.text, true
    FROM wanted
    WHERE NOT EXISTS (SELECT 1 FROM brain.lines AS b
                      WHERE b.page_slug = wanted.slug AND b.in_file AND b.text = wanted.text)
    ORDER BY wanted.n, wanted.m;

    -- A source row for each line whose ref names a stored message, as for the timeline rows below. Its own statement,
    -- since the lines inserted above are not visible inside theirs.
    INSERT INTO brain.line_sources (line_id, message_id)
    SELECT DISTINCT b.line_id, m.message_id
    FROM jsonb_array_elements(index.pages) AS f
    CROSS JOIN jsonb_array_elements(f->'lines') AS l
    JOIN memory.messages AS m ON m.uid = substr(l->>'ref', 5)
    JOIN brain.lines AS b ON b.page_slug = normalize(f->>'slug', NFC) AND b.in_file AND b.text = l->>'text'
    WHERE l->>'ref' LIKE 'msg:%'
    ON CONFLICT DO NOTHING;

    INSERT INTO memory.refine_marks (refiner, subject, mark) VALUES ('index', '*', index.head)
    ON CONFLICT (refiner, subject) DO UPDATE SET mark = excluded.mark;
END $$;

-- Views over the tables below. Nothing reads them.
DROP VIEW ctx.lcm_chunk_vectors, ctx.lcm_embedding_vectors, ctx.lcm_trajectory_states_fts, ctx.messages,
    ctx.messages_fts, ctx.messages_fts_stem, ctx.nodes_fts, ctx.sqlite_master, ctx.summary_grades,
    ctx.summary_speakers, work.v_goal, work.v_todo, work.v_run;

-- The context engine's two text indexes on the messages table. Only its own queries matched their expressions, and
-- every stored message paid for them.
DROP INDEX memory.messages_content_lcm_porter, memory.messages_content_lcm_unicode61;

DROP TABLE
    -- brain: atoms and their edges, the dream inputs, the search copy
    brain.atoms, brain.dream_inputs, brain.dream_pages_seen, brain.edges, brain.merges, brain.search_docs,
    brain.search_terms,
    -- ctx: every table of the earlier context engine
    ctx.host_uid_bindings, ctx.lcm_assertion_relations, ctx.lcm_assertion_sources, ctx.lcm_assertions,
    ctx.lcm_chunk_binary, ctx.lcm_chunk_meta, ctx.lcm_chunk_vectors_pending, ctx.lcm_data_version,
    ctx.lcm_embedding_backfill_inflight, ctx.lcm_embedding_binary, ctx.lcm_embedding_meta, ctx.lcm_embedding_profile,
    ctx.lcm_entities, ctx.lcm_entity_aliases, ctx.lcm_entity_keys, ctx.lcm_id_sequences, ctx.lcm_imported_messages,
    ctx.lcm_imported_summaries, ctx.lcm_lifecycle_state, ctx.lcm_memory_events, ctx.lcm_memory_host_file_revisions,
    ctx.lcm_memory_notes, ctx.lcm_messages, ctx.lcm_migration_state, ctx.lcm_query_corpus_events,
    ctx.lcm_query_corpus_state, ctx.lcm_query_view_sources, ctx.lcm_query_view_versions, ctx.lcm_query_views,
    ctx.lcm_rollup_invalidations, ctx.lcm_rollup_sources, ctx.lcm_rollup_state, ctx.lcm_rollups,
    ctx.lcm_summary_vector_keys, ctx.lcm_teams_audit, ctx.lcm_teams_collections, ctx.lcm_teams_memberships,
    ctx.lcm_teams_principals, ctx.lcm_teams_requests, ctx.lcm_teams_revisions, ctx.lcm_teams_tenants,
    ctx.lcm_trajectory_assets, ctx.lcm_trajectory_corpora, ctx.lcm_trajectory_embedding_profiles,
    ctx.lcm_trajectory_embeddings, ctx.lcm_trajectory_ingest_receipts, ctx.lcm_trajectory_sources,
    ctx.lcm_trajectory_state_embedding_profiles, ctx.lcm_trajectory_state_embeddings, ctx.lcm_trajectory_states,
    ctx.lcm_trajectory_transitions, ctx.message_relations, ctx.metadata, ctx.summary_node_provenance,
    ctx.summary_nodes,
    -- memory: identity links, personal documents, two taste tables
    memory.identity_links, memory.personal_job_events, memory.personal_job_sessions, memory.personal_marks,
    memory.taste_consumed, memory.taste_voice_claims,
    -- reports: the desk registry
    reports.desk_alias, reports.desk_image,
    -- vec: the re-embedding progress
    vec.reembed_progress,
    -- work: the first work model of 0004, which the plural tables replaced
    work.actor, work.area, work.artifact, work.decision, work.event, work.goal, work.link, work.outbox, work.project,
    work.repo, work.run, work.run_todo, work.setting, work.status_label, work.todo, work.todo_repo, work.wait;

-- What is left of schema ctx holds no rows: the SQLite-shaped operators, aggregates and functions its queries used,
-- and its text search configuration.
DROP OPERATOR
    ctx.!~# (text, text), ctx.< (text, bigint), ctx.< (text, double precision), ctx.< (text, integer),
    ctx.<= (text, bigint), ctx.<= (text, double precision), ctx.<= (text, integer), ctx.<> (bigint, text),
    ctx.<> (double precision, text), ctx.<> (integer, text), ctx.<> (text, bigint), ctx.<> (text, double precision),
    ctx.<> (text, integer), ctx.= (bigint, text), ctx.= (double precision, text), ctx.= (integer, text),
    ctx.= (text, bigint), ctx.= (text, double precision), ctx.= (text, integer), ctx.> (text, bigint),
    ctx.> (text, double precision), ctx.> (text, integer), ctx.>= (text, bigint), ctx.>= (text, double precision),
    ctx.>= (text, integer), ctx.~# (text, text);
DROP AGGREGATE
    ctx.group_concat(anyelement), ctx.group_concat(anyelement,text), ctx.json_group_array(anyelement),
    ctx.sum(boolean);
DROP FUNCTION
    ctx."char"(integer[]), ctx."json"(text), ctx."json_array"(bigint[]), ctx."json_array"(text[]),
    ctx."json_object"(text[]), ctx.datetime(text,text[]), ctx.glob(text,text), ctx.glob_match(text,text),
    ctx.glob_no_match(text,text), ctx.group_concat_step(text,anyelement),
    ctx.group_concat_step(text,anyelement,text), ctx.hex(bytea), ctx.hex(text),
    ctx.ifnull(anycompatible,anycompatible), ctx.instr(text,text), ctx.json_array_length(text), ctx.json_each(text),
    ctx.json_extract(text,text), ctx.json_group_array_final(jsonb), ctx.json_group_array_step(jsonb,anyelement),
    ctx.json_quote(text), ctx.json_remove(text,text), ctx.json_set(text,text,bigint),
    ctx.json_set(text,text,double precision), ctx.json_set(text,text,numeric), ctx.json_set(text,text,text),
    ctx.json_type(text), ctx.json_type(text,text), ctx.json_valid(text), ctx.julianday(text),
    ctx.lcm_analyze(regclass), ctx.lcm_assertion_is_current(text),
    ctx.lcm_assertion_quotes_source(bigint,text,text,bigint,bigint,text), ctx.lcm_assertion_relation_guard(),
    ctx.lcm_assertion_row_guard(), ctx.lcm_assertion_source_deleted(), ctx.lcm_assertion_source_guard(),
    ctx.lcm_assign_id(), ctx.lcm_bm25(tsvector,regconfig,text[],boolean[],double precision[]),
    ctx.lcm_chunk_gapfill_change(), ctx.lcm_chunk_message(text), ctx.lcm_chunk_meta_span(),
    ctx.lcm_chunk_place(text), ctx.lcm_chunk_vectors_write(), ctx.lcm_embedding_vectors_write(),
    ctx.lcm_fts_match(text,tsquery), ctx.lcm_json_int(text), ctx.lcm_jsonb(bigint), ctx.lcm_jsonb(boolean),
    ctx.lcm_jsonb(double precision), ctx.lcm_jsonb(numeric), ctx.lcm_jsonb(text), ctx.lcm_like_match(text[]),
    ctx.lcm_memory_events_append_only(), ctx.lcm_message_text_change(), ctx.lcm_now(),
    ctx.lcm_phrase_hits(tsvector,text[],boolean), ctx.lcm_phrase_words(regconfig,text),
    ctx.lcm_query_corpus_change(), ctx.lcm_raise(text), ctx.lcm_retire_ids(), ctx.lcm_rollup_node_change(),
    ctx.lcm_snippet_source(text,regconfig,text[],boolean[],json), ctx.lcm_sum_bool_step(bigint,boolean),
    ctx.lcm_summary_has_text(text), ctx.lcm_tsv_tokens(tsvector), ctx.lcm_unicode61(text),
    ctx.lcm_vector_view_update(), ctx.max(anycompatible,anycompatible),
    ctx.max(anycompatible,anycompatible,anycompatible), ctx.min(anycompatible,anycompatible),
    ctx.min(anycompatible,anycompatible,anycompatible), ctx.num_eq_text(bigint,text),
    ctx.num_eq_text(double precision,text), ctx.num_eq_text(integer,text), ctx.num_ne_text(bigint,text),
    ctx.num_ne_text(double precision,text), ctx.num_ne_text(integer,text),
    ctx.number_matches_text(double precision,text), ctx.pragma_table_info(text), ctx.round(double precision,integer),
    ctx.strftime(text,text,text[]), ctx.substr(text,bigint), ctx.substr(text,bigint,bigint),
    ctx.text_eq_num(text,bigint), ctx.text_eq_num(text,double precision), ctx.text_eq_num(text,integer),
    ctx.text_ge_num(text,bigint), ctx.text_ge_num(text,double precision), ctx.text_ge_num(text,integer),
    ctx.text_gt_num(text,bigint), ctx.text_gt_num(text,double precision), ctx.text_gt_num(text,integer),
    ctx.text_le_num(text,bigint), ctx.text_le_num(text,double precision), ctx.text_le_num(text,integer),
    ctx.text_lt_num(text,bigint), ctx.text_lt_num(text,double precision), ctx.text_lt_num(text,integer),
    ctx.text_ne_num(text,bigint), ctx.text_ne_num(text,double precision), ctx.text_ne_num(text,integer),
    ctx.typeof(anyelement), ctx.unixepoch();
DROP TEXT SEARCH CONFIGURATION ctx.lcm_porter;
DROP TEXT SEARCH DICTIONARY ctx.lcm_english_stem;
DROP SCHEMA ctx;

-- The role honcho: its policies and its function, then its privileges, then its schema, which holds nothing here.
DROP POLICY honcho_messages_select ON memory.messages;
DROP POLICY honcho_messages_insert ON memory.messages;
DROP POLICY honcho_rows ON vec.embeddings;
DROP FUNCTION memory.honcho_holds_message(bigint);
REVOKE ALL ON memory.messages, vec.embeddings FROM honcho;
REVOKE ALL ON SCHEMA memory, vec FROM honcho;
DROP SCHEMA IF EXISTS ltm;

-- A role belongs to the cluster, not to this database. It can no longer log in from here on, and it is dropped once
-- no other database of the cluster uses it: a second store on an earlier migration still holds grants to it, and
-- drops it when it gets here.
ALTER ROLE honcho NOLOGIN PASSWORD NULL;
DO $$
DECLARE
    this oid := (SELECT oid FROM pg_database WHERE datname = current_database());
    here bigint;
    elsewhere bigint;
BEGIN
    EXECUTE format('REVOKE ALL ON DATABASE %I FROM honcho', current_database());
    SELECT count(*) FILTER (WHERE dbid = this OR (classid = 'pg_database'::regclass AND objid = this)),
           count(*) FILTER (WHERE NOT (dbid = this OR (classid = 'pg_database'::regclass AND objid = this)))
    INTO here, elsewhere
    FROM pg_shdepend WHERE refclassid = 'pg_authid'::regclass AND refobjid = 'honcho'::regrole;
    IF here > 0 THEN
        RAISE EXCEPTION 'role honcho still owns or may use % object(s) of this database', here;
    END IF;
    IF elsewhere = 0 THEN
        DROP ROLE honcho;
    END IF;
END $$;
