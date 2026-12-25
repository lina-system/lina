-- A remember or rule call carries the person's words in its arguments. A forget empties the arguments of the calls that
-- can hold the forgotten words, rewrites their results and the saved session lines of both, in the same transaction and
-- in every conversation that holds the call. A call that still runs is left alone and emptied when it ends.
-- Rollback: DROP TRIGGER messages_forget_late_call ON talk.messages; DROP TRIGGER forget_ended_calls ON talk.turns; DROP
--     TRIGGER line_sources_keep_gone ON memory.line_sources; restore talk.forget_quoted_results from
--     0383_forget_expand_ask_results.sql and memory.note_forgotten_summary from 0447_withdrawn_grounds.sql; DROP FUNCTION talk.forget_late_call(), talk.forget_ended_calls(),
--     talk.forget_due_calls(uuid), talk.calls_open(uuid), talk.forget_rule_calls(uuid), talk.empty_call_lines(uuid),
--     talk.empty_call(bigint, text), talk.calls_of(text[]), talk.shortest_copy(), talk.keeping_calls(uuid[]),
--     talk.emptied_result(text, text, text[]), talk.calling_message(bigint), talk.kept_refs(text),
--     talk.call_result(text), memory.messages_under_lines(bigint[]), memory.line_is_there(text),
--     memory.messages_of_rule(uuid), memory.forgotten_rules_in(text), memory.corrected_messages_in(text), memory.shown_by_rule(text[]), memory.move_forget_mark(),
--     talk.keep_gone_source(), talk.keeping_tools(); DROP TABLE talk.due_calls, talk.gone_rule_messages, talk.gone_line_sources, talk.gone_lines. Arguments already emptied stay empty.

-- The tools whose calls carry what they keep. KEEPING_TOOLS in core/src/talk/tool_calls.rs is the same list.
CREATE FUNCTION talk.keeping_tools() RETURNS text[]
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT ARRAY['remember', 'rule'];
$$;
REVOKE ALL ON FUNCTION talk.keeping_tools() FROM PUBLIC;

-- The ids of forgotten lines, so a result stored after the forget is known by its line. A line can also go without a
-- forget (a Brain index rebuild, two accounts split), and no time tells whether a forget that waited came first.
CREATE TABLE talk.gone_lines (line_id bigint PRIMARY KEY);
ALTER TABLE talk.gone_lines ENABLE ROW LEVEL SECURITY;
ALTER TABLE talk.gone_lines FORCE ROW LEVEL SECURITY;
REVOKE ALL ON talk.gone_lines FROM lina_app, PUBLIC;

-- The messages a forgotten rule was said in. Forgetting a rule clears that link in its own row.
CREATE TABLE talk.gone_rule_messages (rule_id uuid, message_id bigint, PRIMARY KEY (rule_id, message_id));
CREATE INDEX gone_rule_messages_message ON talk.gone_rule_messages (message_id);
ALTER TABLE talk.gone_rule_messages ENABLE ROW LEVEL SECURITY;
ALTER TABLE talk.gone_rule_messages FORCE ROW LEVEL SECURITY;
REVOKE ALL ON talk.gone_rule_messages FROM lina_app, PUBLIC;

-- The messages a deleted line rested on. The line and its sources are gone when a forget rewrites the calls, and a
-- call that kept nothing is found by those messages. Read only for the lines in talk.gone_lines.
CREATE TABLE talk.gone_line_sources (line_id bigint, message_id bigint, PRIMARY KEY (line_id, message_id));
CREATE INDEX gone_line_sources_message ON talk.gone_line_sources (message_id);
ALTER TABLE talk.gone_line_sources ENABLE ROW LEVEL SECURITY;
ALTER TABLE talk.gone_line_sources FORCE ROW LEVEL SECURITY;
REVOKE ALL ON talk.gone_line_sources FROM lina_app, PUBLIC;

-- Calls that still ran when a forget found them by the text of a forgotten line. The text is gone when they end.
CREATE TABLE talk.due_calls (turn_id uuid, call_id text, PRIMARY KEY (turn_id, call_id));
ALTER TABLE talk.due_calls ENABLE ROW LEVEL SECURITY;
ALTER TABLE talk.due_calls FORCE ROW LEVEL SECURITY;
REVOKE ALL ON talk.due_calls FROM lina_app, PUBLIC;

CREATE FUNCTION talk.keep_gone_source() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    INSERT INTO talk.gone_line_sources (line_id, message_id) VALUES (OLD.line_id, OLD.message_id) ON CONFLICT DO NOTHING;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.keep_gone_source() FROM PUBLIC;
CREATE TRIGGER line_sources_keep_gone AFTER DELETE ON memory.line_sources
    FOR EACH ROW EXECUTE FUNCTION talk.keep_gone_source();

-- The JSON a call answered with, on its first line: a note of the turn can follow it.
CREATE FUNCTION talk.call_result(content text) RETURNS jsonb
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT talk.try_jsonb(split_part(content, E'\n', 1));
$$;
REVOKE ALL ON FUNCTION talk.call_result(text) FROM PUBLIC;

-- The lines the result of a remember call names: the one it kept or found already kept, or a similar one it quotes. A line
-- the call replaced held other words, and the prose of an error can name a line that never was.
CREATE FUNCTION talk.kept_refs(content text) RETURNS text[]
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(array_agg(ref[1]), '{}')
    FROM (SELECT talk.call_result(content) AS doc) AS result,
        LATERAL regexp_matches(
            CASE WHEN jsonb_typeof(result.doc) = 'object' THEN (result.doc - 'replaced' - 'error')::text ELSE '' END,
            '"(line:[0-9]{1,18})"', 'g') AS ref;
$$;
REVOKE ALL ON FUNCTION talk.kept_refs(text) FROM PUBLIC;

-- The assistant message that made the call a tool message answers. Goal turns reuse call ids, so the nearest one before.
CREATE FUNCTION talk.calling_message(result_message bigint) RETURNS bigint
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT max(made.message_id)
    FROM talk.messages AS result
    JOIN talk.messages AS made ON made.turn_id = result.turn_id AND made.message_id < result.message_id
    WHERE result.message_id = result_message AND made.role = 'assistant'
        AND made.tool_calls @> jsonb_build_array(jsonb_build_object('id', result.tool_call_id));
$$;
REVOKE ALL ON FUNCTION talk.calling_message(bigint) FROM PUBLIC;

-- The messages the given lines rest on, while they are there.
CREATE FUNCTION memory.messages_under_lines(lines bigint[]) RETURNS SETOF bigint
    LANGUAGE sql STABLE ROWS 5 SET search_path = pg_catalog, pg_temp AS $$
    SELECT s.message_id FROM memory.line_sources AS s WHERE s.line_id = ANY(lines);
$$;
REVOKE ALL ON FUNCTION memory.messages_under_lines(bigint[]) FROM PUBLIC;

-- Whether the line a `line:` reference names still exists, in any state.
CREATE FUNCTION memory.line_is_there(ref text) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT FROM memory.lines AS l
        WHERE l.line_id = CASE WHEN ref ~ '^line:[0-9]{1,18}$' THEN substr(ref, 6)::bigint END);
$$;
REVOKE ALL ON FUNCTION memory.line_is_there(text) FROM PUBLIC;

-- Makes every running turn check what its engine holds. memory.forget_mark() does not count the forget of a rule that
-- one agent keeps.
CREATE FUNCTION memory.move_forget_mark() RETURNS void
    LANGUAGE sql SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO memory.shared_forget_marks DEFAULT VALUES;
$$;
REVOKE ALL ON FUNCTION memory.move_forget_mark() FROM PUBLIC;

-- The messages the versions of a rule were said in.
CREATE FUNCTION memory.messages_of_rule(rule uuid) RETURNS SETOF text
    LANGUAGE sql STABLE ROWS 5 SET search_path = pg_catalog, pg_temp AS $$
    SELECT r.source_uid FROM memory.standing_rules AS r WHERE r.rule_id = rule;
$$;
REVOKE ALL ON FUNCTION memory.messages_of_rule(uuid) FROM PUBLIC;

CREATE FUNCTION memory.forgotten_rules_in(said text) RETURNS SETOF uuid
    LANGUAGE sql STABLE ROWS 1 SET search_path = pg_catalog, pg_temp AS $$
    SELECT DISTINCT r.rule_id FROM memory.standing_rules AS r
    WHERE r.forgotten_at IS NOT NULL AND strpos(said, r.rule_id::text) > 0;
$$;
REVOKE ALL ON FUNCTION memory.forgotten_rules_in(text) FROM PUBLIC;

-- The messages of the corrections a text names.
CREATE FUNCTION memory.corrected_messages_in(shown text) RETURNS SETOF text
    LANGUAGE sql STABLE ROWS 5 SET search_path = pg_catalog, pg_temp AS $$
    SELECT c.message_uid FROM memory.corrections AS c
    WHERE c.correction_id IN (
        SELECT found[1]::uuid FROM regexp_matches(shown, '[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}', 'g') AS found);
$$;
REVOKE ALL ON FUNCTION memory.corrected_messages_in(text) FROM PUBLIC;

-- The ids by which a result of the rule tool shows what these refs name: a rule by its own, and a message by the
-- correction made from it, under a habit of a list or among the earlier ones of another correction.
CREATE FUNCTION memory.shown_by_rule(refs text[]) RETURNS SETOF text
    LANGUAGE sql STABLE ROWS 5 SET search_path = pg_catalog, pg_temp AS $$
    SELECT substr(ref, 6) FROM unnest(refs) AS ref WHERE starts_with(ref, 'rule:')
    UNION ALL
    SELECT c.correction_id::text FROM memory.corrections AS c
    WHERE c.message_uid IN (SELECT substr(ref, 5) FROM unnest(refs) AS ref WHERE starts_with(ref, 'msg:'));
$$;
REVOKE ALL ON FUNCTION memory.shown_by_rule(text[]) FROM PUBLIC;

-- The calls of these turns that carry the person's words, each with its result when it has one. A later call can have the
-- same id, so the next result with that id counts only when this call is the one it answers. A rule call that only lists
-- carries no words.
CREATE FUNCTION talk.keeping_calls(turns uuid[])
    RETURNS TABLE (turn_id uuid, made bigint, call_id text, tool text, args jsonb, result bigint, content text)
    LANGUAGE sql STABLE ROWS 5 SET search_path = pg_catalog, pg_temp AS $$
    SELECT m.turn_id, m.message_id, c.call ->> 'id', c.call #>> '{function,name}', a.args, r.message_id, r.content
    FROM talk.messages AS m
    CROSS JOIN LATERAL jsonb_array_elements(
        CASE WHEN jsonb_typeof(m.tool_calls) = 'array' THEN m.tool_calls ELSE '[]'::jsonb END) AS c (call)
    CROSS JOIN LATERAL (SELECT talk.try_jsonb(c.call #>> '{function,arguments}') AS args) AS a
    LEFT JOIN LATERAL (
        SELECT t.message_id, t.content FROM talk.messages AS t
        WHERE t.turn_id = m.turn_id AND t.role = 'tool' AND t.tool_call_id = c.call ->> 'id'
            AND t.message_id > m.message_id AND t.forgotten_at IS NULL
        ORDER BY t.message_id LIMIT 1
    ) AS r ON talk.calling_message(r.message_id) = m.message_id
    WHERE m.turn_id = ANY(turns) AND m.role = 'assistant'
        AND c.call #>> '{function,name}' = ANY(talk.keeping_tools())
        AND a.args ->> 'action' IS DISTINCT FROM 'list';
$$;
REVOKE ALL ON FUNCTION talk.keeping_calls(uuid[]) FROM PUBLIC;

-- PROVISIONAL: a text shorter than this is never compared, because a short one equals many unrelated values.
CREATE FUNCTION talk.shortest_copy() RETURNS integer
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$ SELECT 12 $$;
REVOKE ALL ON FUNCTION talk.shortest_copy() FROM PUBLIC;

-- The calls that can hold the words of the forgotten refs and that kept nothing: the result names no kept line. No
-- result says which message such a call was made from, so a call about something else in that turn is found too:
-- calls of a turn with a forgotten message of the person's; remember calls of a turn with a message that a forgotten
-- line rested on; rule calls of a turn a forgotten rule was said in, unless the result names something else; and calls
-- of the same conversation with exactly the text of the call that kept a forgotten line. Another way to find a call
-- belongs here. With a forgotten message also go the calls whose result names a line that no longer says so: a
-- duplicate, which wrote nothing, so its line rests on another message, and a call whose line does not exist any more.
-- A call without a result counts only once its turn has ended: until then it runs, and talk.forget_due_calls empties it
-- when it ends. One found by its text alone is returned as `due`, because nothing leads to it later; a `turn:` ref
-- finds the calls noted so before.
-- Every part starts from the refs and reads only the turns they lead to: a forget holds the lock all others wait for.
-- On a big store the planner would compile this short query first, which costs more than running it.
CREATE FUNCTION talk.calls_of(gone text[]) RETURNS TABLE (made bigint, call_id text, result bigint, turn_id uuid, due boolean)
    LANGUAGE sql STABLE ROWS 5 SET jit = off SET search_path = pg_catalog, pg_temp AS $$
    WITH gone_ids AS (
        SELECT substr(ref, 6)::bigint AS line_id, ref FROM unnest(gone) AS ref WHERE starts_with(ref, 'line:')
    ), sources AS (
        SELECT m.message_id, 'message' AS by FROM talk.messages AS m
        WHERE m.uid IN (SELECT substr(ref, 5) FROM unnest(gone) AS ref WHERE starts_with(ref, 'msg:'))
        UNION ALL
        SELECT under.message_id, 'line'
        FROM memory.messages_under_lines(ARRAY(SELECT line_id FROM gone_ids)) AS under (message_id)
        UNION ALL
        SELECT s.message_id, 'line' FROM talk.gone_line_sources AS s JOIN gone_ids USING (line_id)
        UNION ALL
        SELECT g.message_id, 'rule' FROM talk.gone_rule_messages AS g WHERE 'rule:' || g.rule_id = ANY(gone)
    ), turns AS (
        SELECT said.turn_id, array_agg(DISTINCT sources.by) AS by
        FROM sources JOIN talk.messages AS said USING (message_id)
        WHERE said.role = 'user' AND said.speaker = 'owner' AND said.turn_id IS NOT NULL
        GROUP BY said.turn_id
    ), kept AS (
        SELECT DISTINCT r.conversation_id, btrim(k.args ->> 'text', E' \t\r\n') AS text
        FROM gone_ids
        JOIN talk.messages AS r ON r.content LIKE '%' || gone_ids.ref || '"%'
            AND talk.call_result(r.content) ->> 'kept' = gone_ids.ref
        CROSS JOIN LATERAL talk.keeping_calls(ARRAY[r.turn_id]) AS k
        WHERE r.role = 'tool' AND r.tool_name = 'remember' AND k.result = r.message_id
            AND length(btrim(k.args ->> 'text', E' \t\r\n')) >= talk.shortest_copy()
    ), found AS (
        SELECT k.*, false AS by_text
        FROM turns
        CROSS JOIN LATERAL talk.keeping_calls(ARRAY[turns.turn_id]) AS k
        CROSS JOIN LATERAL (SELECT talk.call_result(k.content) AS doc) AS r
        WHERE CASE WHEN r.doc ->> 'kept' IS NULL THEN 'message' = ANY(turns.by)
                OR ('line' = ANY(turns.by) AND k.tool = 'remember')
                OR ('rule' = ANY(turns.by) AND k.tool = 'rule' AND coalesce('rule:' || (r.doc ->> 'id') = ANY(gone),
                    NOT r.doc ?| ARRAY['corrected', 'explained'], true))
            ELSE 'message' = ANY(turns.by)
                AND (r.doc ->> 'status' = 'held' OR NOT memory.line_is_there(r.doc ->> 'kept')) END
        UNION ALL
        SELECT k.*, false
        FROM talk.due_calls AS d
        JOIN LATERAL talk.keeping_calls(ARRAY[d.turn_id]) AS k ON k.call_id = d.call_id
        WHERE 'turn:' || d.turn_id = ANY(gone) AND talk.call_result(k.content) ->> 'kept' IS NULL
        UNION ALL
        SELECT k.*, true
        FROM (
            SELECT DISTINCT kept.text, m.turn_id
            FROM kept JOIN talk.messages AS m USING (conversation_id)
            WHERE m.role = 'assistant' AND EXISTS (
                SELECT 1 FROM unnest(talk.keeping_tools()) AS tool
                WHERE m.tool_calls @> jsonb_build_array(jsonb_build_object('function', jsonb_build_object('name', tool))))
        ) AS other
        CROSS JOIN LATERAL talk.keeping_calls(ARRAY[other.turn_id]) AS k
        WHERE talk.call_result(k.content) ->> 'kept' IS NULL AND btrim(k.args ->> 'text', E' \t\r\n') = other.text
    )
    SELECT found.made, found.call_id, found.result, found.turn_id, runs.now
    FROM found
    JOIN talk.turns AS t ON t.turn_id = found.turn_id
    CROSS JOIN LATERAL (SELECT found.result IS NULL AND t.state IN ('queued', 'running') AS now) AS runs
    WHERE CASE WHEN runs.now THEN found.by_text
        ELSE found.result IS NOT NULL OR found.args IS DISTINCT FROM '{}'::jsonb END
    GROUP BY 1, 2, 3, 4, 5;
$$;
REVOKE ALL ON FUNCTION talk.calls_of(text[]) FROM PUBLIC;

-- What stays of the result of an emptied call. A rule outlives the message it was said in, so the result still says
-- which rule stands and in what state, without the person's words, unless the rule itself was forgotten.
CREATE FUNCTION talk.emptied_result(tool text, content text, gone text[]) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce((
        SELECT (jsonb_object_agg(f.key, f.value) || '{"words": "This item was forgotten."}')::text
        FROM (SELECT talk.call_result(content) AS doc) AS r
        CROSS JOIN LATERAL jsonb_each(CASE WHEN jsonb_typeof(r.doc) = 'object' THEN r.doc ELSE '{}'::jsonb END) AS f
        WHERE tool = 'rule' AND coalesce('rule:' || (r.doc ->> 'id') <> ALL (gone), true)
            AND f.key IN ('id', 'version', 'status', 'scope', 'goal', 'corrected', 'about', 'style_id', 'term_id', 'explained')
        HAVING count(*) > 0
    ), (
        -- The refusal of remember for a turn without a message of the person's (NO_MESSAGE in core/src/adapters/tools/remember.rs).
        -- Without it the agent would not learn that nothing was written.
        SELECT jsonb_build_object('error', r.doc -> 'error', 'words', 'This item was forgotten.')::text
        FROM (SELECT talk.call_result(content) AS doc) AS r
        WHERE tool = 'remember' AND r.doc ->> 'error' = 'This turn holds no message of the person''s to keep a line from.'
    ), 'This item was forgotten.');
$$;
REVOKE ALL ON FUNCTION talk.emptied_result(text, text, text[]) FROM PUBLIC;

-- The call keeps its id and name, so the engine still finds the pair, and an empty object as arguments.
CREATE FUNCTION talk.empty_call(made bigint, call_id text) RETURNS void
    LANGUAGE sql SET search_path = pg_catalog, pg_temp AS $$
    UPDATE talk.messages AS m
    SET tool_calls = (
        SELECT jsonb_agg(
            CASE WHEN c.call ->> 'id' = empty_call.call_id
                 THEN jsonb_set(c.call, '{function,arguments}', '"{}"') ELSE c.call END
            ORDER BY c.n)
        FROM jsonb_array_elements(m.tool_calls) WITH ORDINALITY AS c (call, n)
    )
    WHERE m.message_id = empty_call.made;
$$;
REVOKE ALL ON FUNCTION talk.empty_call(bigint, text) FROM PUBLIC;

-- Makes the saved session lines of a conversation follow the calls its message rows hold as emptied. The core runs it
-- too when it writes lines back, because the engine or an earlier read can still hold the old ones. A line is found by
-- its own id, as core/src/talk/lines.rs and before.rs derive it, since turns can reuse a call id. It reads the lines
-- once and parses only those that name one of the tools.
CREATE FUNCTION talk.empty_call_lines(conversation uuid) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    turns uuid[];
BEGIN
    SELECT array_agg(DISTINCT m.turn_id) INTO turns
    FROM talk.messages AS m CROSS JOIN LATERAL jsonb_array_elements(m.tool_calls) AS c (call)
    WHERE m.conversation_id = conversation::text AND m.role = 'assistant'
        AND m.tool_calls @> '[{"function": {"arguments": "{}"}}]'
        AND c.call #>> '{function,arguments}' = '{}' AND c.call #>> '{function,name}' = ANY(talk.keeping_tools());
    IF turns IS NULL THEN
        RETURN;
    END IF;

    WITH emptied AS MATERIALIZED (
        SELECT k.made, k.call_id, k.content, lpad(to_hex(k.made), 8, '0') AS row_id,
            split_part(m.uid, ':', -2) AS entry_id
        FROM talk.keeping_calls(turns) AS k JOIN talk.messages AS m ON m.message_id = k.made
        WHERE k.args = '{}'::jsonb
    ), named AS MATERIALIZED (
        SELECT sl.seq, talk.try_jsonb(sl.line) AS doc
        FROM talk.session_lines AS sl
        -- The added empty text unpacks a long line once, not once for each tool.
        CROSS JOIN LATERAL (SELECT sl.line || '' AS line OFFSET 0) AS whole
        WHERE sl.conversation_id = conversation
            AND EXISTS (
                SELECT 1 FROM unnest(talk.keeping_tools()) AS tool WHERE strpos(whole.line, '"' || tool || '"') > 0)
    ), calls AS (
        SELECT e.made, e.call_id, e.content, max(l.seq) AS seq
        FROM emptied AS e
        JOIN named AS l ON l.doc ->> 'id' IN (e.row_id, e.entry_id) OR l.doc #>> '{message,timestamp}' = e.entry_id
        WHERE l.doc #> '{message,content}' @> jsonb_build_array(jsonb_build_object('type', 'toolCall', 'id', e.call_id))
        GROUP BY e.made, e.call_id, e.content
    ), written AS (
        SELECT l.seq, l.doc, jsonb_set(l.doc, '{message,content}', (
            SELECT jsonb_agg(
                -- Built anew: the engine's other fields of a call can repeat its arguments.
                CASE WHEN p.part ->> 'type' = 'toolCall' AND p.part ->> 'id' = ANY(c.call_ids)
                     THEN jsonb_build_object('type', 'toolCall', 'id', p.part -> 'id',
                         'name', p.part -> 'name', 'arguments', '{}'::jsonb)
                     ELSE p.part END
                ORDER BY p.n)
            FROM jsonb_array_elements(l.doc #> '{message,content}') WITH ORDINALITY AS p (part, n)
        )) AS new_doc
        FROM (SELECT seq, array_agg(call_id) AS call_ids FROM calls GROUP BY seq) AS c JOIN named AS l USING (seq)
        UNION ALL
        SELECT l.seq, l.doc, CASE WHEN l.doc #> '{message,content}' = said.content THEN l.doc
            ELSE jsonb_set(l.doc, '{message,content}', said.content) #- '{message,details}' END
        FROM calls AS c
        CROSS JOIN LATERAL (
            SELECT jsonb_build_array(jsonb_build_object('type', 'text', 'text', c.content)) AS content
        ) AS said
        CROSS JOIN LATERAL (
            SELECT r.seq, r.doc FROM named AS r
            WHERE r.seq > c.seq AND r.doc #>> '{message,role}' = 'toolResult'
                AND r.doc #>> '{message,toolCallId}' = c.call_id
            ORDER BY r.seq LIMIT 1
        ) AS l
        WHERE strpos(c.content, 'This item was forgotten.') > 0
    )
    UPDATE talk.session_lines AS sl SET line = w.new_doc::text
    FROM written AS w
    WHERE sl.conversation_id = conversation AND sl.seq = w.seq AND w.new_doc <> w.doc;
END $$;
REVOKE ALL ON FUNCTION talk.empty_call_lines(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION talk.empty_call_lines(uuid) TO lina_app;

-- From 0383, with the calls of talk.keeping_tools().
CREATE OR REPLACE FUNCTION talk.forget_quoted_results(
    p_line_ids bigint[],
    p_span_ids bigint[],
    p_page_slugs text[],
    p_cleared_pages text[],
    p_touched_pages text[] DEFAULT '{}',
    p_gone_entries text[] DEFAULT '{}',
    p_gone_refs text[] DEFAULT '{}'
) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    keeping_tools constant text[] := talk.keeping_tools();
    gone_lines text[];
    gone_spans text[];
    gone_pages text[];
    cleared_pages text[];
    touched_pages text[];
    gone_entries text[];
    gone_refs text[];
    gone_shown text[];
    call_results bigint[] := '{}';
    found_call record;
    found_turn record;
    emptied_turns uuid[] := '{}';
    new_callers text[];
    caller bigint;
    gone_sums text[] := '{}';
    gone_msgs text[] := '{}';
    orig_map jsonb := '{}'::jsonb;
    orig_contents jsonb := '{}'::jsonb;
    orig_bounds jsonb := '{}'::jsonb;
    update_bounds jsonb := '{}'::jsonb;
    orig_slice_bounds jsonb := '{}'::jsonb;
    update_slice_bounds jsonb := '{}'::jsonb;
    msg_slice_bounds jsonb;
    shifted_slice jsonb;
    base_doc jsonb;
    sbound_key text;
    sbound_val jsonb;
    conv_seqs jsonb := '{}'::jsonb;
    touched_msgs jsonb := '{}'::jsonb;
    conv_key text;
    conv_min_seq bigint;
    tmsg jsonb;
    tmsg_key text;
    tmsg_base text;
    tmsg_new text;
    tmsg_call_id text;
    tmsg_tool_name text;
    tmsg_bound jsonb;
    tmsg_comp integer;
    tmsg_starts integer[];
    bound_obj jsonb;
    bound_compiled_chars integer;
    bound_entry_starts integer[];
    shifted_bounds jsonb;
    new_comp_chars integer;
    bound_val jsonb;
    msg_id_key text;
    base_content text;
    needles text[];
    cand_ids bigint[];
    cand_id bigint;
    new_sums text[];
    new_msgs text[];
    new_orig jsonb;
    msg_spans jsonb;
    sl_spans jsonb;
    withdrawn_sums text[];
    msg_row record;
    sl_row record;
    new_content text;
    sl_doc jsonb;
    sl_text text;
    sl_redacted text;
BEGIN
    gone_lines := coalesce((SELECT array_agg(DISTINCT 'line:' || id) FROM unnest(coalesce(p_line_ids, '{}')) AS id), '{}');
    gone_spans := coalesce((SELECT array_agg(DISTINCT 'span:' || id) FROM unnest(coalesce(p_span_ids, '{}')) AS id), '{}');
    gone_pages := coalesce((SELECT array_agg(DISTINCT 'page:' || slug) FROM unnest(coalesce(p_page_slugs, '{}')) AS slug), '{}');
    cleared_pages := coalesce((SELECT array_agg(DISTINCT 'page:' || slug) FROM unnest(coalesce(p_cleared_pages, '{}')) AS slug), '{}');
    touched_pages := coalesce((SELECT array_agg(DISTINCT 'page:' || slug) FROM unnest(coalesce(p_touched_pages, '{}')) AS slug), '{}');
    gone_entries := coalesce(p_gone_entries, '{}');
    gone_refs := coalesce(p_gone_refs, '{}');
    needles := gone_lines || gone_spans || gone_pages || cleared_pages || touched_pages || gone_refs;
    INSERT INTO talk.gone_lines (line_id)
    SELECT DISTINCT substr(ref, 6)::bigint FROM unnest(gone_lines || gone_refs) AS ref WHERE starts_with(ref, 'line:')
    ON CONFLICT DO NOTHING;
    IF cardinality(needles) = 0 THEN
        RETURN;
    END IF;

    FOR found_call IN
        SELECT c.* FROM talk.calls_of(gone_lines || gone_refs) AS c ORDER BY c.made, c.call_id
    LOOP
        IF found_call.result IS NOT NULL THEN
            call_results := array_append(call_results, found_call.result);
            CONTINUE;
        END IF;
        PERFORM pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0));
        IF found_call.due THEN
            INSERT INTO talk.due_calls (turn_id, call_id) VALUES (found_call.turn_id, found_call.call_id)
            ON CONFLICT DO NOTHING;
            CONTINUE;
        END IF;
        -- Its turn ended before a result was stored.
        PERFORM talk.empty_call(found_call.made, found_call.call_id);
        emptied_turns := array_append(emptied_turns, found_call.turn_id);
        gone_refs := gone_refs || ARRAY(SELECT 'msg:' || m.uid FROM talk.messages AS m WHERE m.message_id = found_call.made);
        SELECT t.turn_id, t.conversation_id::text AS conv, t.seq INTO found_turn
        FROM talk.messages AS m JOIN talk.turns AS t USING (turn_id) WHERE m.message_id = found_call.made;
        conv_seqs := jsonb_set(conv_seqs, ARRAY[found_turn.conv],
            to_jsonb(least((conv_seqs ->> found_turn.conv)::bigint, found_turn.seq::bigint)), true);
        gone_sums := gone_sums || ARRAY(
            SELECT 'sum:' || id FROM unnest(memory.withdraw_summaries_returning(found_turn.turn_id)) AS id);
    END LOOP;
    -- A result of the rule tool shows a rule or a correction under its bare id, and others beside it. It goes whole: the
    -- agent can list again.
    gone_shown := ARRAY(SELECT memory.shown_by_rule(gone_refs));
    call_results := call_results || ARRAY(
        SELECT m.message_id FROM talk.messages AS m
        WHERE m.role = 'tool' AND m.tool_name = 'rule' AND m.forgotten_at IS NULL AND EXISTS (
            SELECT 1 FROM unnest(gone_shown) AS id WHERE strpos(m.content, id) > 0));
    needles := needles || gone_refs || gone_sums;

    LOOP
        new_sums := '{}';
        new_msgs := '{}';
        new_callers := '{}';
        new_orig := '{}'::jsonb;

        SELECT coalesce(array_agg(m.message_id ORDER BY m.message_id), '{}') INTO cand_ids
        FROM talk.messages AS m
        WHERE m.role = 'tool'
            AND (m.tool_name IN ('search', 'open', 'expand', 'ask') OR m.tool_name = ANY(keeping_tools))
            AND m.forgotten_at IS NULL
            AND (m.message_id = ANY(call_results) OR EXISTS (
                SELECT 1 FROM unnest(needles) AS needle
                WHERE strpos(m.content, needle) > 0
            ));

        -- Serialize non-empty scrubs before locking any row so cross-pass summary/msg propagation
        -- cannot invert message locks across concurrent forgets, while target-free forgets still
        -- run concurrently (e.g. out-of-order shared_forget_marks commits).
        IF cardinality(cand_ids) > 0 THEN
            PERFORM pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0));
        END IF;

        -- Pre-lock every candidate tool message in ascending message_id order before touching any
        -- message or conversation row so concurrent forgets on different targets cannot deadlock.
        PERFORM m.message_id
        FROM talk.messages AS m
        WHERE m.message_id = ANY(cand_ids)
            AND m.role = 'tool'
            AND (m.tool_name IN ('search', 'open', 'expand', 'ask') OR m.tool_name = ANY(keeping_tools))
            AND m.forgotten_at IS NULL
        ORDER BY m.message_id
        FOR UPDATE OF m;

        FOREACH cand_id IN ARRAY cand_ids LOOP
            SELECT m.message_id, m.uid, m.content, m.conversation_id AS msg_conversation_id,
                   m.turn_id AS msg_turn_id, m.tool_call_id, m.tool_name, t.turn_id, t.conversation_id, t.seq
            INTO msg_row
            FROM talk.messages AS m
            LEFT JOIN talk.turns AS t ON t.turn_id = m.turn_id
            WHERE m.message_id = cand_id
                AND m.role = 'tool'
                AND (m.tool_name IN ('search', 'open', 'expand', 'ask') OR m.tool_name = ANY(keeping_tools))
                AND m.forgotten_at IS NULL
            FOR UPDATE OF m;
            IF NOT FOUND THEN
                CONTINUE;
            END IF;

            msg_id_key := msg_row.message_id::text;
            base_content := CASE WHEN orig_contents ? msg_id_key THEN orig_contents ->> msg_id_key ELSE msg_row.content END;
            IF orig_bounds ? msg_id_key THEN
                bound_obj := orig_bounds -> msg_id_key;
                bound_compiled_chars := CASE WHEN jsonb_typeof(bound_obj -> 'compiled_chars') = 'number'
                                             THEN (bound_obj ->> 'compiled_chars')::integer ELSE NULL END;
                bound_entry_starts := CASE WHEN jsonb_typeof(bound_obj -> 'entry_starts') = 'array'
                                           THEN ARRAY(SELECT x::integer FROM jsonb_array_elements_text(bound_obj -> 'entry_starts') AS x)
                                           ELSE NULL END;
            ELSIF msg_row.tool_name = 'open' AND msg_row.msg_turn_id IS NOT NULL AND msg_row.tool_call_id IS NOT NULL THEN
                SELECT b.compiled_chars, b.entry_starts INTO bound_compiled_chars, bound_entry_starts
                FROM talk.page_open_bounds AS b
                WHERE b.conversation_id = msg_row.msg_conversation_id
                    AND b.turn_id = msg_row.msg_turn_id
                    AND b.call_id = msg_row.tool_call_id;
                IF NOT FOUND THEN
                    bound_compiled_chars := NULL;
                    bound_entry_starts := NULL;
                END IF;
                orig_bounds := jsonb_set(
                    orig_bounds,
                    ARRAY[msg_id_key],
                    jsonb_build_object(
                        'compiled_chars', bound_compiled_chars,
                        'entry_starts', CASE WHEN bound_entry_starts IS NULL THEN NULL::jsonb ELSE to_jsonb(bound_entry_starts) END
                    ),
                    true
                );
            ELSE
                bound_compiled_chars := NULL;
                bound_entry_starts := NULL;
            END IF;

            IF orig_slice_bounds ? msg_id_key THEN
                msg_slice_bounds := orig_slice_bounds -> msg_id_key;
            ELSIF msg_row.tool_name = 'open' THEN
                SELECT coalesce(jsonb_object_agg(sb.field, jsonb_build_array(sb.slice_start, sb.slice_end)), '{}'::jsonb)
                INTO msg_slice_bounds
                FROM talk.msg_slice_bounds AS sb
                WHERE sb.message_id = msg_row.message_id;
                orig_slice_bounds := jsonb_set(orig_slice_bounds, ARRAY[msg_id_key], msg_slice_bounds, true);
            ELSE
                msg_slice_bounds := '{}'::jsonb;
            END IF;

            IF msg_row.tool_name IN ('expand', 'ask') THEN
                -- One span over the whole result, so an open(msg:...) copy of it is cut by the same map.
                msg_spans := CASE
                    WHEN talk.result_rests_on(
                        base_content,
                        gone_lines || gone_spans || gone_pages || gone_sums || gone_msgs || gone_refs,
                        cleared_pages || touched_pages
                    ) THEN jsonb_build_array(
                        jsonb_build_array(1, length(base_content) + 1, 'This item was forgotten.')
                    )
                    ELSE '[]'::jsonb
                END;
            ELSIF msg_row.tool_name = ANY(keeping_tools) THEN
                msg_spans := CASE
                    WHEN msg_row.message_id = ANY(call_results) OR (msg_row.tool_name = 'remember'
                        AND talk.kept_refs(base_content) && (gone_lines || gone_refs))
                    THEN jsonb_build_array(jsonb_build_array(1, length(base_content) + 1,
                        talk.emptied_result(msg_row.tool_name, base_content, gone_refs)))
                    ELSE '[]'::jsonb
                END;
            ELSE
                msg_spans := talk.collect_redaction_spans(
                    base_content, gone_lines, gone_spans, gone_pages,
                    cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs, orig_map,
                    bound_compiled_chars, bound_entry_starts, msg_slice_bounds
                );
            END IF;
            IF msg_spans IS NOT NULL THEN
                new_content := talk.apply_text_spans(base_content, msg_spans);
            ELSE
                new_content := talk.redact_tool_json(
                    base_content, gone_lines, gone_spans, gone_pages,
                    cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs,
                    bound_compiled_chars, bound_entry_starts
                );
            END IF;

            -- Persist shifted [slice_start, slice_end) even when this sibling slice did not overlap
            -- the edit, so a later forget still locates it inside the shortened or expanded source.
            IF msg_row.tool_name = 'open' THEN
                base_doc := talk.try_jsonb(base_content);
                IF base_doc IS NOT NULL AND jsonb_typeof(base_doc) = 'object'
                    AND (base_doc ->> 'ref') = ANY(gone_msgs)
                    AND orig_map ? (base_doc ->> 'ref')
                THEN
                    shifted_slice := talk.updated_msg_slice_bounds(
                        base_content, orig_map -> (base_doc ->> 'ref'), msg_slice_bounds
                    );
                    IF shifted_slice IS NOT NULL THEN
                        FOR sbound_key, sbound_val IN SELECT key, value FROM jsonb_each(shifted_slice) LOOP
                            update_slice_bounds := jsonb_set(
                                update_slice_bounds,
                                ARRAY[msg_id_key || ':' || sbound_key],
                                jsonb_build_object(
                                    'message_id', msg_row.message_id,
                                    'field', sbound_key,
                                    'slice_start', sbound_val -> 0,
                                    'slice_end', sbound_val -> 1
                                ),
                                true
                            );
                        END LOOP;
                    END IF;
                END IF;
            END IF;

            IF new_content IS NOT DISTINCT FROM msg_row.content THEN
                CONTINUE;
            END IF;

            IF bound_compiled_chars IS NOT NULL THEN
                IF msg_spans IS NOT NULL THEN
                    shifted_bounds := talk.shift_page_bounds(
                        base_content, msg_spans, bound_compiled_chars, bound_entry_starts
                    );
                    update_bounds := jsonb_set(
                        update_bounds,
                        ARRAY[msg_id_key],
                        jsonb_build_object(
                            'conv', msg_row.msg_conversation_id,
                            'turn', msg_row.msg_turn_id::text,
                            'call', msg_row.tool_call_id,
                            'compiled_chars', shifted_bounds -> 'compiled_chars',
                            'entry_starts', shifted_bounds -> 'entry_starts'
                        ),
                        true
                    );
                ELSE
                    new_comp_chars := bound_compiled_chars;
                    IF bound_compiled_chars > 0
                        AND starts_with(coalesce(talk.try_jsonb(new_content) ->> 'text', ''), 'This item was forgotten.')
                        AND substr(coalesce(talk.try_jsonb(base_content) ->> 'text', ''), 1, bound_compiled_chars) <> 'This item was forgotten.'
                    THEN
                        new_comp_chars := length('This item was forgotten.');
                    END IF;
                    update_bounds := jsonb_set(
                        update_bounds,
                        ARRAY[msg_id_key],
                        jsonb_build_object(
                            'conv', msg_row.msg_conversation_id,
                            'turn', msg_row.msg_turn_id::text,
                            'call', msg_row.tool_call_id,
                            'compiled_chars', new_comp_chars,
                            'entry_starts', NULL::jsonb
                        ),
                        true
                    );
                END IF;
            END IF;

            IF NOT (orig_contents ? msg_id_key) THEN
                orig_contents := jsonb_set(orig_contents, ARRAY[msg_id_key], to_jsonb(msg_row.content), true);
            END IF;

            IF msg_spans IS NOT NULL AND jsonb_array_length(msg_spans) > 0 THEN
                new_orig := jsonb_set(
                    new_orig,
                    ARRAY['msg:' || msg_row.uid],
                    jsonb_build_object('before', base_content, 'spans', msg_spans),
                    true
                );
            END IF;

            UPDATE talk.messages
            SET content = new_content,
                content_sha256 = encode(sha256(convert_to(new_content, 'UTF8')), 'hex')
            WHERE message_id = msg_row.message_id;

            IF msg_row.tool_name = ANY(keeping_tools) THEN
                caller := talk.calling_message(msg_row.message_id);
                PERFORM talk.empty_call(caller, msg_row.tool_call_id);
                -- An expand result names the message whose calls it shows, also where it was cut inside a call.
                new_callers := new_callers || ARRAY(SELECT 'msg:' || m.uid FROM talk.messages AS m WHERE m.message_id = caller);
            END IF;
            emptied_turns := array_append(emptied_turns, msg_row.turn_id);

            -- Requeue every content revision so copies pick up cumulative spans from later passes.
            IF NOT (('msg:' || msg_row.uid) = ANY(new_msgs)) THEN
                new_msgs := array_append(new_msgs, 'msg:' || msg_row.uid);
            END IF;

            IF msg_row.turn_id IS NULL THEN
                CONTINUE;
            END IF;

            -- Defer conversation and session_lines writes until all message locks across all passes
            -- are held, then apply them in ascending conversation_id order to prevent lock cycles.
            conv_key := msg_row.conversation_id::text;
            IF conv_seqs ? conv_key THEN
                conv_seqs := jsonb_set(
                    conv_seqs,
                    ARRAY[conv_key],
                    to_jsonb(least((conv_seqs ->> conv_key)::bigint, msg_row.seq::bigint)),
                    true
                );
            ELSE
                conv_seqs := jsonb_set(conv_seqs, ARRAY[conv_key], to_jsonb(msg_row.seq::bigint), true);
            END IF;

            touched_msgs := jsonb_set(
                touched_msgs,
                ARRAY[msg_id_key],
                jsonb_build_object(
                    'id', msg_row.message_id,
                    'conv', conv_key,
                    'call_id', msg_row.tool_call_id,
                    'tool_name', msg_row.tool_name,
                    'new_content', new_content
                ),
                true
            );

            SELECT coalesce(array_agg('sum:' || id), '{}') INTO withdrawn_sums
            FROM unnest(memory.withdraw_summaries_returning(msg_row.turn_id)) AS id;

            IF cardinality(withdrawn_sums) > 0 THEN
                new_sums := new_sums || ARRAY(
                    SELECT s FROM unnest(withdrawn_sums) AS s
                    WHERE NOT (s = ANY(gone_sums)) AND NOT (s = ANY(new_sums))
                );
            END IF;
        END LOOP;

        EXIT WHEN cardinality(new_sums) = 0 AND cardinality(new_msgs) = 0;
        gone_sums := gone_sums || new_sums;
        gone_msgs := gone_msgs || ARRAY(
            SELECT m FROM unnest(new_msgs) AS m WHERE NOT (m = ANY(gone_msgs))
        );
        orig_map := orig_map || new_orig;
        gone_refs := gone_refs || new_callers;
        needles := new_sums || new_msgs || new_callers;
    END LOOP;

    FOR conv_key, conv_min_seq IN
        SELECT key, value::bigint FROM jsonb_each_text(conv_seqs) ORDER BY key ASC
    LOOP
        UPDATE talk.conversations AS c
        SET summary = CASE WHEN c.after_turn IS NOT NULL AND conv_min_seq <= c.after_turn THEN NULL ELSE c.summary END,
            stale = true
        WHERE c.conversation_id = conv_key::uuid;

        -- memory.store_summary checks its sources while it holds that row. One that held it before this forget still
        -- read the old arguments and results, and stored its summary after the ones above were withdrawn.
        PERFORM memory.withdraw_summaries_returning(t.turn_id)
        FROM talk.turns AS t
        WHERE t.turn_id = ANY(emptied_turns) AND t.conversation_id = conv_key::uuid;

        IF EXISTS (
            SELECT 1 FROM talk.turns AS rt
            WHERE rt.conversation_id = conv_key::uuid AND rt.state = 'running'
        ) THEN
            DELETE FROM talk.session_lines AS sl
            WHERE sl.conversation_id = conv_key::uuid
                AND sl.line LIKE '%compaction%'
                AND talk.try_jsonb(sl.line) ->> 'type' = 'compaction';

            FOR tmsg IN
                SELECT value
                FROM jsonb_each(touched_msgs)
                WHERE value ->> 'conv' = conv_key
                    AND jsonb_typeof(value -> 'call_id') = 'string'
                    AND jsonb_typeof(value -> 'tool_name') = 'string'
                    AND value ->> 'tool_name' <> ALL (keeping_tools)
                ORDER BY (value ->> 'id')::bigint ASC
            LOOP
                tmsg_key := tmsg ->> 'id';
                tmsg_base := orig_contents ->> tmsg_key;
                tmsg_new := tmsg ->> 'new_content';
                tmsg_call_id := tmsg ->> 'call_id';
                tmsg_tool_name := tmsg ->> 'tool_name';
                tmsg_bound := orig_bounds -> tmsg_key;
                tmsg_comp := CASE WHEN jsonb_typeof(tmsg_bound -> 'compiled_chars') = 'number'
                                  THEN (tmsg_bound ->> 'compiled_chars')::integer ELSE NULL END;
                tmsg_starts := CASE WHEN jsonb_typeof(tmsg_bound -> 'entry_starts') = 'array'
                                    THEN ARRAY(SELECT x::integer FROM jsonb_array_elements_text(tmsg_bound -> 'entry_starts') AS x)
                                    ELSE NULL END;

                FOR sl_row IN
                    SELECT sl.seq, sl.line
                    FROM talk.session_lines AS sl
                    WHERE sl.conversation_id = conv_key::uuid
                        AND sl.line LIKE '%toolResult%'
                        AND talk.try_jsonb(sl.line) ->> 'type' = 'message'
                        AND talk.try_jsonb(sl.line) #>> '{message,role}' = 'toolResult'
                        AND talk.try_jsonb(sl.line) #>> '{message,toolCallId}' = tmsg_call_id
                        AND talk.try_jsonb(sl.line) #>> '{message,toolName}' = tmsg_tool_name
                    ORDER BY sl.seq ASC
                LOOP
                    sl_doc := sl_row.line::jsonb;
                    sl_text := coalesce((
                        SELECT string_agg(p ->> 'text', E'\n')
                        FROM jsonb_array_elements(
                            CASE WHEN jsonb_typeof(sl_doc #> '{message,content}') = 'array'
                                 THEN sl_doc #> '{message,content}' ELSE '[]'::jsonb END
                        ) AS p
                        WHERE p ->> 'type' = 'text' AND p ? 'text'
                    ), '');
                    IF sl_text = tmsg_base OR tmsg_tool_name IN ('expand', 'ask') THEN
                        sl_redacted := tmsg_new;
                    ELSE
                        sl_spans := talk.collect_redaction_spans(
                            sl_text, gone_lines, gone_spans, gone_pages,
                            cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs, orig_map,
                            tmsg_comp, tmsg_starts, orig_slice_bounds -> tmsg_key
                        );
                        IF sl_spans IS NOT NULL THEN
                            sl_redacted := talk.apply_text_spans(sl_text, sl_spans);
                        ELSE
                            sl_redacted := talk.redact_tool_json(
                                sl_text, gone_lines, gone_spans, gone_pages,
                                cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs,
                                tmsg_comp, tmsg_starts
                            );
                        END IF;
                    END IF;
                    IF sl_redacted IS DISTINCT FROM sl_text THEN
                        UPDATE talk.session_lines
                        SET line = (jsonb_set(
                            sl_doc,
                            '{message,content}',
                            jsonb_build_array(jsonb_build_object('type', 'text', 'text', sl_redacted)),
                            true
                        ) #- '{message,details}')::text
                        WHERE conversation_id = conv_key::uuid AND seq = sl_row.seq;
                    ELSIF talk.try_jsonb(sl_text) IS NULL AND sl_text <> tmsg_new THEN
                        UPDATE talk.session_lines
                        SET line = (jsonb_set(
                            sl_doc,
                            '{message,content}',
                            jsonb_build_array(jsonb_build_object('type', 'text', 'text', tmsg_new)),
                            true
                        ) #- '{message,details}')::text
                        WHERE conversation_id = conv_key::uuid AND seq = sl_row.seq;
                    END IF;
                END LOOP;
            END LOOP;
            PERFORM talk.empty_call_lines(conv_key::uuid);
        ELSE
            DELETE FROM talk.session_lines AS sl
            WHERE sl.conversation_id = conv_key::uuid;
        END IF;
    END LOOP;

    FOR bound_val IN
        SELECT value FROM jsonb_each(update_bounds)
        ORDER BY value ->> 'conv', value ->> 'turn', value ->> 'call'
    LOOP
        UPDATE talk.page_open_bounds
        SET compiled_chars = (bound_val ->> 'compiled_chars')::integer,
            entry_starts = CASE WHEN jsonb_typeof(bound_val -> 'entry_starts') = 'array'
                                THEN ARRAY(SELECT x::integer FROM jsonb_array_elements_text(bound_val -> 'entry_starts') AS x)
                                ELSE NULL END
        WHERE conversation_id = bound_val ->> 'conv'
            AND turn_id = (bound_val ->> 'turn')::uuid
            AND call_id = bound_val ->> 'call';
    END LOOP;

    FOR sbound_val IN
        SELECT value FROM jsonb_each(update_slice_bounds)
        ORDER BY (value ->> 'message_id')::bigint ASC, value ->> 'field' ASC
    LOOP
        INSERT INTO talk.msg_slice_bounds (message_id, field, slice_start, slice_end)
        VALUES (
            (sbound_val ->> 'message_id')::bigint,
            sbound_val ->> 'field',
            (sbound_val ->> 'slice_start')::integer,
            (sbound_val ->> 'slice_end')::integer
        )
        ON CONFLICT (message_id, field) DO UPDATE
            SET slice_start = EXCLUDED.slice_start,
                slice_end = EXCLUDED.slice_end;
    END LOOP;
END $$;
REVOKE ALL ON FUNCTION talk.forget_quoted_results(bigint[], bigint[], text[], text[], text[], text[], text[]) FROM PUBLIC;

-- Empties the calls that made or changed a rule. The core runs it just before it forgets the rule.
CREATE FUNCTION talk.forget_rule_calls(rule uuid) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO talk.gone_rule_messages (rule_id, message_id)
    SELECT rule, m.message_id FROM talk.messages AS m WHERE m.uid IN (SELECT memory.messages_of_rule(rule))
    ON CONFLICT DO NOTHING;
    -- The ledger row comes only after this (memory.note_forgotten_summary).
    SELECT set_config('lina.forgets', 'on', true);
    SELECT memory.move_forget_mark();
    SELECT talk.forget_quoted_results('{}'::bigint[], '{}'::bigint[], '{}'::text[], '{}'::text[],
        p_gone_refs => ARRAY['rule:' || rule]);
$$;
REVOKE ALL ON FUNCTION talk.forget_rule_calls(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION talk.forget_rule_calls(uuid) TO lina_app;

-- Empties what was forgotten under the calls of a turn while they ran. Only ids say what is due, so a restart between the
-- forget and the end of a call loses nothing. The lock makes this wait for a forget that is still running. A transaction
-- that already holds what a forget needs (the events lock, session lines) takes it before those:
-- talk::tool_calls::lock_forgets.
CREATE FUNCTION talk.forget_due_calls(turn uuid) RETURNS void
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gone text[];
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0));
    gone := ARRAY(
        SELECT 'msg:' || m.uid FROM talk.messages AS m
        WHERE m.turn_id = turn AND m.role = 'user' AND m.speaker = 'owner' AND m.forgotten_at IS NOT NULL
        UNION
        SELECT 'line:' || s.line_id
        FROM talk.messages AS m
        JOIN talk.gone_line_sources AS s USING (message_id)
        JOIN talk.gone_lines USING (line_id)
        WHERE m.turn_id = turn AND m.role = 'user' AND m.speaker = 'owner'
        UNION
        SELECT ref
        FROM talk.keeping_calls(ARRAY[turn]) AS k
        CROSS JOIN LATERAL unnest(talk.kept_refs(k.content)) AS ref
        JOIN talk.gone_lines AS g ON g.line_id = substr(ref, 6)::bigint
        WHERE k.tool = 'remember'
        UNION
        SELECT 'rule:' || g.rule_id
        FROM talk.messages AS m JOIN talk.gone_rule_messages AS g USING (message_id)
        WHERE m.turn_id = turn AND m.role = 'user' AND m.speaker = 'owner'
        UNION
        SELECT 'turn:' || d.turn_id FROM talk.due_calls AS d WHERE d.turn_id = turn
        UNION
        -- A list read before the forget and stored after it.
        SELECT 'rule:' || r.rule_id
        FROM talk.messages AS m CROSS JOIN LATERAL memory.forgotten_rules_in(m.content) AS r (rule_id)
        WHERE m.turn_id = turn AND m.role = 'tool' AND m.tool_name = 'rule'
        UNION
        -- The same for a list or a correction that quotes earlier ones.
        SELECT 'msg:' || said.uid
        FROM talk.messages AS m CROSS JOIN LATERAL memory.corrected_messages_in(m.content) AS c (uid)
        JOIN talk.messages AS said ON said.uid = c.uid
        WHERE m.turn_id = turn AND m.role = 'tool' AND m.tool_name = 'rule' AND said.forgotten_at IS NOT NULL
    );
    IF cardinality(gone) > 0 THEN
        -- The ledger row was written by the request, in an earlier transaction (memory.note_forgotten_summary).
        PERFORM set_config('lina.forgets', 'on', true);
        PERFORM talk.forget_quoted_results('{}'::bigint[], '{}'::bigint[], '{}'::text[], '{}'::text[], p_gone_refs => gone);
    END IF;
END $$;
REVOKE ALL ON FUNCTION talk.forget_due_calls(uuid) FROM PUBLIC;

-- From 0447. A summary is also withdrawn before the ledger row of its request, or at the end of a call, when there is none.
-- Such a transaction sets lina.forgets until it commits, because digests that lose the summary withdraw others only then
-- (talk.digests_leave_results).
CREATE OR REPLACE FUNCTION memory.note_forgotten_summary() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF (current_setting('lina.forgets', true) = 'on' OR EXISTS (SELECT FROM memory.forgotten WHERE forgotten_at = now()))
        AND EXISTS (SELECT FROM memory.reads WHERE summary_id = OLD.summary_id) THEN
        -- A note locks its goal, which others lock after the events lock. A request holds that by now, the end of a call may not.
        PERFORM pg_advisory_xact_lock(hashtextextended('public.events', 0));
        PERFORM goals.note_withdrawn_ground(r.turn_id, r.run_id, NULL, NULL)
        FROM memory.reads r WHERE r.summary_id = OLD.summary_id ORDER BY r.turn_id, r.run_id;
    END IF;
    RETURN OLD;
END $$;

-- Whether the turn holds a call without a result.
CREATE FUNCTION talk.calls_open(turn uuid) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT 1 FROM talk.keeping_calls(ARRAY[turn]) AS k WHERE k.result IS NULL);
$$;
REVOKE ALL ON FUNCTION talk.calls_open(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION talk.calls_open(uuid) TO lina_app;

-- A call ends when its result is stored, or with its turn when no result comes.
CREATE FUNCTION talk.forget_late_call() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NEW.tool_name = ANY (talk.keeping_tools()) THEN
        PERFORM talk.forget_due_calls(NEW.turn_id);
    END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.forget_late_call() FROM PUBLIC;
CREATE TRIGGER messages_forget_late_call AFTER INSERT ON talk.messages
    FOR EACH ROW WHEN (NEW.role = 'tool') EXECUTE FUNCTION talk.forget_late_call();

CREATE FUNCTION talk.forget_ended_calls() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF talk.calls_open(NEW.turn_id) THEN
        PERFORM talk.forget_due_calls(NEW.turn_id);
    END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.forget_ended_calls() FROM PUBLIC;
-- Its name sorts before routine_settle and routine_dispatch, which take the events lock.
CREATE TRIGGER forget_ended_calls AFTER UPDATE OF state ON talk.turns
    FOR EACH ROW WHEN (OLD.state IN ('queued', 'running') AND NEW.state NOT IN ('queued', 'running'))
    EXECUTE FUNCTION talk.forget_ended_calls();
