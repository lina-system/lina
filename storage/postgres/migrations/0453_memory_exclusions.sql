-- What the person asked LINA not to keep from now on (lina#2323).
-- memory.exclusions holds the scope alone ("studio room number"), for every agent, until the person releases it.
-- What a message says of it is lost on three levels, the reach of a talk.withheld row:
--   statement  the whole sentence that names the scope goes from the person's message and from text copied from it;
--   turn       what looks like the value, dates and times among it, goes from the other rows of the turn;
--   wide       what the agent named, and long numbers and codes, go from everything the turn read or caused as well.
-- talk.withheld lives only while the turn is open. When that turn ends, in whatever way, the same transaction takes
-- these texts out of the turn's rows and drops them, so no reader after the turn can find them. An exclusion that reaches
-- a turn just as it ends does that itself right after it is stored; if it cannot, the next start of the core does.
-- Adds tables and functions and rewrites no existing row.
-- Rollback:
--   DROP TRIGGER turns_erase_withheld ON talk.turns; DROP TRIGGER messages_withhold ON talk.messages;
--   DROP FUNCTION talk.erase_withheld_on_settle(), talk.withhold_on_message(), talk.erase_withheld(uuid, boolean),
--       goals.erase_withheld_answers(text, uuid, timestamptz, jsonb, text[], text[], text[]),
--       memory.erase_withheld_rules(text, timestamptz, text[], text[], text[], text[]), talk.withholds_from(text),
--       memory.says_nothing(text), talk.without_withheld(text, text[], text[], text[]),
--       talk.withhold_open_turns(), talk.keep_from(bigint, text), talk.withhold_named(uuid, text, text[]), talk.withholds(uuid, text),
--       talk.withheld_values(uuid), talk.withheld_turns(), talk.has_ended(uuid), talk.finish_withheld(uuid),
--       talk.withhold_later(uuid), talk.later_without(uuid), talk.withhold_own(uuid, boolean),
--       talk.withhold_at_start(), talk.withhold_again(uuid[]), talk.withhold_earlier(uuid[]),
--       talk.erase_places(text, text[], text[], jsonb), talk.erase_in_digest(text, jsonb, text[], text[]), talk.erase_in_text(text, text[], text[]), talk.erase_in_json(jsonb, text[], text[], text, text),
--       goals.erase_withheld_requests(uuid[], text[], text[], text[]), goals.without_withheld(text, text[], text[], text[]),
--       memory.erase_withheld_sources(bigint[], text[]), memory.erase_withheld_notes(text, text, bigint[], timestamptz, text[], text[], text[]),
--       world.erase_withheld_mood(text, bigint[], timestamptz, text[], text[], text[]), memory.corrects_work(text, text[]), memory.exclude(text, bigint, text),
--       memory.release_exclusion(text, bigint, text), memory.states_excluded(text), memory.without_excluded(text, text),
--       memory.without_statements(text, text[]), memory.excluded_values(text, text), memory.stated(text, text),
--       memory.stated_phrases(text, text[]), memory.stated_word(text, text[]), memory.going_on(text, boolean), memory.statements(text, text), memory.only_asks(text, text),
--       memory.scope_pattern(text, text), memory.sentences(text), memory.item_pattern(), memory.signs(text), memory.writes(text, text),
--       memory.value_pattern(text), memory.when_pattern(text), memory.is_short(text);
--   recreate memory.add_line as in 0435, channels.add_line as in 0384, memory.remember_line as in 0292,
--   memory.keep_standing_rule_version as in 0206 and memory.forget_order_context as in 0321;
--   DROP TABLE talk.withheld, memory.exclusions.

CREATE TABLE memory.exclusions (
    exclusion_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (public.lina_valid_holder(holder)),
    scope text NOT NULL CHECK (scope = btrim(scope) AND char_length(scope) BETWEEN 2 AND 80),
    excluded_at timestamptz NOT NULL DEFAULT now(),
    released_at timestamptz
);
CREATE UNIQUE INDEX exclusions_active ON memory.exclusions (holder, memory.fold(scope)) WHERE released_at IS NULL;
CREATE POLICY exclusions_read ON memory.exclusions FOR SELECT TO lina_app USING (true);
SELECT public.lina_apply_holder_rls('memory.exclusions');
REVOKE ALL ON memory.exclusions FROM lina_app;
GRANT SELECT ON memory.exclusions TO lina_app;

CREATE TABLE talk.withheld (
    turn_id uuid NOT NULL REFERENCES talk.turns (turn_id) ON DELETE CASCADE,
    scope text NOT NULL,
    reach text NOT NULL CHECK (reach IN ('statement', 'turn', 'wide')),
    value text NOT NULL CHECK (btrim(value) <> ''),
    -- A sentence can be longer than an index row may be.
    value_key text NOT NULL GENERATED ALWAYS AS (md5(value)) STORED,
    PRIMARY KEY (turn_id, scope, reach, value_key)
);
ALTER TABLE talk.withheld ENABLE ROW LEVEL SECURITY;
REVOKE ALL ON talk.withheld FROM lina_app;

-- Whether a value says too little to be the same thing wherever it stands: "3" or "312" also counts brushes and pages.
CREATE FUNCTION memory.is_short(value text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp
RETURN char_length(regexp_replace(value, '[^0-9A-Za-z가-힣]', '', 'g')) < CASE WHEN value ~ '[0-9]' THEN 4 ELSE 2 END;

-- A year, a date or a time in its usual forms, or a span of them; with "kind" one of these alone. They stand on too many
-- pages and reminders to be a value there. WHEN in core/src/memory/exclusion.rs is the same pattern.
CREATE FUNCTION memory.when_pattern(kind text DEFAULT NULL) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE kind WHEN 'year' THEN year WHEN 'date' THEN date WHEN 'time' THEN time
        ELSE '(?:' || one || ')(?:[T~–-](?:' || one || '))*' END
    FROM (SELECT '(?:0?[1-9]|1[0-2])' AS month, '(?:0?[1-9]|[12][0-9]|3[01])' AS day, '(?:19|20)[0-9]{2}' AS year) AS p,
        LATERAL (SELECT year || '(?:[/-]' || month || '(?:[/-]' || day || ')?|[.] ?' || month || '[.] ?' || day || '[.]?)'
            || '|(?:' || month || '[./-]' || day || '|' || day || '[./-]' || month || ')(?:[./-](?:' || year || '|[0-9]{2}))?' AS date,
            '(?:[01]?[0-9]|2[0-4])[:.][0-5][0-9](?::[0-5][0-9](?:[.][0-9]+)?)?(?:[AaPp][Mm]|Z|[+-][0-9]{2}:[0-9]{2})?|(?:0?[1-9]|1[0-2])[AaPp][Mm]' AS time) AS k,
        LATERAL (SELECT date || '|' || year || '|' || time AS one) AS o;
$$;

-- A pattern for the places a text writes "value", never inside a longer word or number. A number is also found with other
-- separators, 1207 as 12-07, but not across the ", " of a list. A date or time counts as it stands or as one end of a span
-- of its kind, 10:30 in 10:30-11:30. In a value without a digit, unless it is an address, a handle or a joined name such as
-- dana_reed, a capital letter counts as written: "US" is not "us". A handle, @da1, is found with its @ alone. Both
-- apostrophes are one sign, and so are the hyphens and the spaces. In JSON a line break before it is written as "\n".
-- as_written in core/src/memory/exclusion.rs is the same pattern.
CREATE FUNCTION memory.value_pattern(value text) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE WHEN value ~ '[0-9]|^@|[A-Za-z][_.@/]+[A-Za-z]' THEN '(?i)' ELSE '' END
        || '(?:(?<![0-9A-Za-z' || CASE WHEN value ~ '^[가-힣]' THEN '가-힣' ELSE '' END || '])'
        || CASE WHEN is_when THEN '(?<![0-9][./:])(?:(?<![0-9][~–-])' || coalesce('|(?<=(?:^|[^0-9A-Za-z./:~–-])(?:(?:' || kinds
            || ')[~–-])+)', '') || ')' ELSE '' END || '|(?<=\\[nrt]))(?:' || string_agg(CASE
            WHEN c = ' ' THEN '[\s\u00a0\u2007\u202f]+'
            WHEN c ~ '[''‘’]' THEN '[''‘’]'
            WHEN c ~ '[\u2010\u2011-]' THEN '[\u2010\u2011-]'
            WHEN c ~ '[a-z]' THEN '[' || c || upper(c) || ']'
            WHEN c ~ '[!-/:-@[-`{-~]' THEN '\' || c
            ELSE c END, '' ORDER BY n)
        || CASE WHEN value ~ '[0-9]' AND value !~ '^@' AND NOT is_when
            THEN '|' || string_agg(c, '(?:[ ./_\u00a0\u2010\u2011\u2013\u2014-]|\) ?)?' ORDER BY n) FILTER (WHERE c ~ '[0-9A-Za-z가-힣]') ELSE '' END
        || ')(?![0-9A-Za-z])' || CASE WHEN is_when THEN '(?![./:][0-9])(?:(?![~–-][0-9])' || coalesce('|(?=(?:[~–-](?:' || kinds
            || '))+(?![0-9A-Za-z])(?![./:~–-][0-9]))', '') || ')' ELSE '' END
    FROM regexp_split_to_table(regexp_replace(btrim(value), '[\s\u00a0\u2007\u202f]+', ' ', 'g'), '') WITH ORDINALITY AS s(c, n),
        LATERAL (SELECT value ~ ('^' || memory.when_pattern() || '$') AS is_when,
            (SELECT string_agg(memory.when_pattern(k), '|') FROM unnest('{year,date,time}'::text[]) AS k
             WHERE value ~ ('^(?:' || memory.when_pattern(k) || ')$')) AS kinds) AS w
    GROUP BY is_when, kinds;
$$;

-- Whether "body" writes "value". A very long value, such as a key, is looked for as it stands: a pattern made from it can
-- be more than PostgreSQL compiles, and the person's message would not be stored.
CREATE FUNCTION memory.writes(body text, value text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp
RETURN CASE WHEN char_length(value) > 200 THEN strpos(body, value) > 0 ELSE body ~ memory.value_pattern(value) END;

-- The letters and digits of a text in their order. However a text writes a value, the text's signs hold the value's, and
-- looking for that first spares nearly every pattern.
CREATE FUNCTION memory.signs(body text) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp
RETURN lower(regexp_replace(body, '[^0-9A-Za-z가-힣]', '', 'g'));

-- What may open an item of a list: a sign, a number, a letter or a syllable.
CREATE FUNCTION memory.item_pattern() RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp
RETURN '^\s*(?:(?:[^\s\w가-힣"''“”‘’()]+|[(\[]?(?:[0-9]{1,3}|[A-Za-z]|[ivxIVX]{2,4}|[가-힣])[.):\]]+)\s|[\u2460-\u24ff\u2776-\u2793])';

-- The sentences of a text with every sign of it, in order. A full stop ends none after an initial, a short capitalized
-- word such as "Dr." or "St.", inside "..." or inside a date such as "1990. 5. 3.", nor after the number of a list item: one
-- that starts a line, follows a colon or has a "1." on its line. A line break ends one only after a sentence mark, at an
-- empty line or before a list item, since an address runs over several lines. Two sentences taken for one lose too much;
-- one cut in two would leave a value behind.
CREATE FUNCTION memory.sentences(content text) RETURNS SETOF text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    WITH pieces AS (
        SELECT s, plain, n, right(plain, 40) AS close, lag(right(s, 1)) OVER o AS before, lead(plain) OVER o AS next, lead(plain, 2) OVER o AS after,
            count(*) FILTER (WHERE right(s, 1) = E'\n') OVER (ORDER BY n ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS line
        FROM regexp_split_to_table(content, '(?<=[.!?？！。\n])') WITH ORDINALITY AS p(s, n),
            translate(s, E'\u00a0\u2007\u202f', '   ') AS plain
        WINDOW o AS (ORDER BY n)
    ), listed AS (
        SELECT *, close ~ '(?<![0-9A-Za-z가-힣.,-])(?<![0-9]:)[0-9]{1,3}\.$' AND (coalesce(before, E'\n') = E'\n' AND plain ~ '^\s*[(\[]?[0-9]+\.$'
            OR bool_or(close ~ '(?:[:：=]\s*[(\[]?[0-9]{1,3}|(?<![0-9A-Za-z가-힣.,-])(?<![0-9]:)1)\.$') OVER (PARTITION BY line)) AS is_number
        FROM pieces
    ), ends AS (
        SELECT s, n, CASE right(s, 1)
            WHEN E'\n' THEN before = E'\n' AND plain ~ '^\s*$' AND next !~ '^\s*$' OR plain ~ '^["”’'')]+\s*$' OR next ~ '^\s*(?:[*•-]|[0-9]+\))\s'
                OR next ~ '^\s*[0-9]{1,3}\.$' AND after ~ '^\s'
            WHEN '.' THEN next ~ '^\s' AND NOT is_number AND close !~ '(?:^|[.\s])\.$'
                AND NOT (close ~ '[0-9]\.$' AND next ~ '^\s+[0-9]')
                AND close !~ '(?<![0-9A-Za-z가-힣''‘’])(?:[A-Za-z가나다라마바사아자차카타파하]|[ivx]{2,4}|[IVX]{2,4}|[A-Z][a-z]{1,2}|Capt|Cmdr|Supt|Prof|Blvd|Dept|Bldg|capt|lt|sgt|st|apt|rd|ave|dr|mrs?|ms)\.$'
                AND NOT (close ~ '\yno\.$' AND next ~ '^\s+[0-9#]')
            WHEN '!' THEN next ~ '^\s'
            WHEN '?' THEN next ~ '^\s'
            ELSE true END AS is_end
        FROM listed
    ), numbered AS (
        SELECT s, n, count(*) FILTER (WHERE is_end) OVER (ORDER BY n ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS sentence
        FROM ends
    )
    SELECT string_agg(s, '' ORDER BY n) FROM numbered GROUP BY sentence ORDER BY sentence;
$$;

-- A pattern for "word" of the scope in a folded text, or without "word" for a whole word that names the scope. Korean writes
-- compounds closed as well as open, 방번호 and 방 번호. A Korean scope of several words or of three syllables counts at the
-- start of a word whatever follows it, and a word of three syllables also inside one, 비밀번호 in 와이파이비밀번호. A shorter
-- scope is also the start of other words, 나이 of 나이키, so only the endings listed may follow it. In a Latin word a hyphen, an
-- apostrophe and an "s" at the end make no difference. A scope of three syllables or six letters is also found with a space
-- inside, 전화 번호 for 전화번호 and "pass code" for "passcode". A single syllable cut off by that space must start or end a
-- word: 치료 사진 is no 치료사.
CREATE FUNCTION memory.scope_pattern(scope text, word text DEFAULT NULL) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT '(?:' || CASE WHEN word ~ '[가-힣]{3}' THEN '' ELSE '(?<![0-9a-z가-힣])' END || own_start || '(?:' || words || ')*' || coalesce(own, '(?:' || words || ')') || '(?:' || words || ')*'
        || CASE WHEN word ~ '[가-힣]$' AND (several OR char_length(regexp_replace(scope, '[^가-힣]', '', 'g')) > 2) THEN ''
            WHEN word ~ '[가-힣]$' THEN endings || '(?![가-힣])'
            -- A code may follow at once: pin4471, 비밀번호는qz4471.
            WHEN word IS NOT NULL THEN '(?:[''‘’]s|e?s[''‘’]?)?(?:[가-힣]+|(?![0-9a-z])|(?=[a-z_-]{0,4}[0-9]))'
            ELSE '(?:[''‘’]s|e?s[''‘’]?)?' || endings || '(?![0-9a-z가-힣])' END
        || coalesce((
            SELECT string_agg('|' || CASE WHEN word IS NULL OR w ~ '\s' THEN '(?<![0-9a-z가-힣])' ELSE '' END
                || '(?:(?<![0-9a-z가-힣])' || own_start || letters[1] || space || '|' || CASE WHEN w ~ '\s' THEN own_start ELSE '' END || letters[1] || ')'
                || array_to_string(letters[2:cardinality(letters) - 1], '(?:' || space || ')?')
                || '(?:' || letters[cardinality(letters)] || '|' || space || letters[cardinality(letters)] || '(?=' || cut_endings || '(?![가-힣])))'
                || CASE WHEN word IS NULL THEN endings || '(?![0-9a-z가-힣])' ELSE '' END, '')
            FROM (SELECT o AS w FROM regexp_split_to_table(memory.fold(scope), '\s+') AS o
                      WHERE (word IS NULL OR o = memory.fold(word)) AND o ~ '[가-힣]{3}'
                  UNION SELECT memory.fold(scope) WHERE several AND scope ~ '[가-힣]') AS a,
                LATERAL (SELECT regexp_split_to_array(regexp_replace(w, '[^0-9a-z가-힣]', '', 'g'), '') AS letters) AS l
            WHERE is_long), '') || ')'
    FROM (SELECT string_agg(p, '|' ORDER BY char_length(p) DESC) AS words, max(p) FILTER (WHERE w = memory.fold(word)) AS own,
              count(*) > 1 AS several, is_long, space, '(?:우리|저희|내|제|새|현|옛)?' AS own_start,
              '(?:님|들|분|날)?(?:(?:이|인|였|라|에|께|로|으로|입니|한테|까지|부터|처럼|보다|마다|밖에|조차|마저)[가-힣]*'
              || '|(?:은|는|가|을|를|의|도|만|요|엔|론|와|과|랑|하고|나|든|뿐|대로|야|고|며|다|지|죠|네|란|니까|니깐|지만|거든|잖아|구나|래|셔|세요|십니다|예요|일까|임)(?:은|는|도|만|의|이|가|요)?)?' AS endings,
              '(?:님|들|분)?(?:(?:은|는|이|가|을|를|의|도|만|에|에게|께|께서|한테|로|으로|와|과|랑|이랑|하고)(?:는|도|만)?|(?:였|입니)[가-힣]*'
              || '|야|이야|예요|이에요|이예요|고|이고|며|이며|지만|이지만|인데|지|이지|죠|이죠|네|이네|다|이다|란|이란)?' AS cut_endings
          FROM (SELECT '[\s\u00a0\u2007\u202f]+' AS space,
                    2 * char_length(regexp_replace(scope, '[^가-힣]', '', 'g')) + char_length(regexp_replace(memory.fold(scope), '[^a-z]', '', 'g')) >= 6 AS is_long) AS c,
              regexp_split_to_table(memory.fold(scope), '\s+') AS w,
              LATERAL (SELECT string_agg(CASE WHEN c ~ '[\u2010\u2011-]' THEN '[\s\u00a0\u2010\u2011-]?' WHEN c ~ '[''‘’]' THEN '[''‘’]?'
                      WHEN c ~ '[!-/:-@[-`{-~]' THEN '\' || c ELSE c END
                      || CASE WHEN c !~ '[a-z]' OR substr(bare, n::integer + 1, 1) !~ '[a-z]' THEN ''
                          WHEN is_long THEN '(?:[\u2010\u2011-]|' || space || ')?' ELSE '[\u2010\u2011-]?' END, '' ORDER BY n) AS p
                  -- "drivers", "driver's" and "driver" are one word; "bus" and "address" are no plural.
                  FROM (SELECT regexp_replace(w, '[''‘’]s?$|(?<=[a-z]{3}[^s''‘’])s$', '') AS bare) AS b, regexp_split_to_table(bare, '') WITH ORDINALITY AS t(c, n)) AS q
          GROUP BY is_long, space) AS s;
$$;

-- Whether a sentence only asks for the detail: a question whose other words are all in one list of question and function
-- words. A name, a clause after a comma or any other word may be the value or lead to it. "asked" is a scope_pattern.
CREATE FUNCTION memory.only_asks(sentence text, asked text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT sentence ~ '[?？]["”’'')\s]*$' AND body !~ '[^A-Za-z가-힣''‘’\s\u2010\u2011-]' AND NOT EXISTS (
        SELECT FROM regexp_split_to_table(btrim(regexp_replace(body, '(?i)' || asked, ' ', 'g')), '\s+') WITH ORDINALITY AS t(word, n)
        WHERE word <> ''
            -- "Will" and "Mark" inside a sentence are names.
            AND NOT ((n = 1 OR word = lower(word) OR word ~ '^I\y') AND lower(translate(word, '‘’', '''''')) = ANY (
                '{what,what''s,whats,which,who,who''s,whose,where,where''s,when,when''s,why,how,is,was,are,were,do,does,did,don''t,not
                ,can,could,would,should,you,i,me,my,our,us,we,the,a,an,of,to,for,it,this,that,and,or,again,please,now,still,name,called
                ,tell,remind,remember,recall,know,have,find,get,see,show,give,keep,kept,forget,forgot
                ,내,제,나의,저의,우리,저희,그,좀,혹시,지금,이제,다시,이름,이름이,이름은,뭐,뭐야,뭐지,뭐죠,뭐였지,뭐였죠,뭐였어,뭐였더라,뭐예요,뭐에요,뭔가요,뭔지
                ,무엇,무엇인가요,무엇이었지,몇,몇이야,몇이지,몇이었지,몇이에요,누구,누구야,누구지,누구였지,누구였더라,누구예요,어디,어디야,어디지,어디였지,어디예요
                ,언제,언제야,언제지,언제였지,언제예요,얼마,얼마야,얼마지,얼마였지,어떻게,왜,안,돼,되지,알아,알아요,알고,있어,있어요,알려,알려줘,줘,줄래,줘요,주세요
                ,기억,기억해,기억나,기억하고,했어,했지}'::text[])))
    FROM regexp_replace(sentence, '[?？]["”’'')\s]*$', '') AS body;
$$;

-- What a sentence taken along tells, as stated_phrases reads it. Its first word is capitalized anyway, so alone it is no
-- value ("Sorry.", "Ready?"). An item of a list may be nothing but the value.
CREATE FUNCTION memory.going_on(sentence text, is_item boolean) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp
RETURN CASE WHEN is_item THEN ': ' || regexp_replace(regexp_replace(sentence, memory.item_pattern(), ''), '^\s*[A-Z][^\s,]*\s+(?=[a-z])', '')
    ELSE ' is 는 ' || regexp_replace(sentence,
        '^\s*(?:(?:아+\s*맞[다아]|아+|아하|맞다|맞아|참|음+|어+)[,.\s]+)+|^[\s"''“‘(]*[A-ZÀ-ÖØ-Þ][^\s,.!?;:]*(?=[\s,.!?;:]|$)(?!\s+[A-ZÀ-ÖØ-Þ])', '') END;

-- The parts of a text that state the scope: each sentence that names it, with the sentences after it that only go on
-- ("not QZ1100. It is QZ4471."). A sentence that names it and tells no value takes the next one along, whatever that says
-- ("My number changed. The new one is ..."), and a list that belongs to it up to the empty line after it. A sentence that
-- only asks states nothing, unless the next one answers it. Text cleaned before states nothing either.
CREATE FUNCTION memory.statements(content text, scope text) RETURNS SETOF text
    LANGUAGE plpgsql IMMUTABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp SET jit = off AS $$
DECLARE
    named CONSTANT text[] := ARRAY(SELECT memory.scope_pattern(scope, w) FROM regexp_split_to_table(scope, '\s+') AS w);
    asked CONSTANT text := memory.scope_pattern(scope);
    item CONSTANT text := memory.item_pattern();
    goes_on CONSTANT text := '^\s*(?:(?:no|sorry|actually|now|and|아니|아)[,\s]+)?(?:(?:it is|it[''‘’]s|that is|that[''‘’]s)\y|그건|그게|이건)';
    recalls CONSTANT text := '^\s*(?:아+\s*맞[다아]|아+|아하|맞다|맞아|참|음+|어+|oh+|ah+|aha|right|wait|hm+|um+|i (?:forgot|remember(?:ed)?|know|knew|think|guess|believe))(?![0-9A-Za-z가-힣])';
    -- A colon or a like sign at the end of a line, or the first number, opens a list.
    opens CONSTANT text := '[:：=→>,;、~–—-]\s*(?:\n|$)';
    listed CONSTANT text := '\n' || substr(item, 2) || '|(?<![0-9A-Za-z가-힣.,-])(?<![0-9]:)[(\[]?(?:1|a|가)[.)\]]+\s';
    own text;
    sentence text;
    uncleaned text;
    names boolean;
    is_blank boolean;
    is_item boolean;
    -- The sentence that names the scope, and it with what follows it.
    naming text;
    part text;
    states boolean;
    -- No value was told so far.
    is_open boolean;
    in_list boolean;
    has_items boolean;
    -- Something of the list was taken, and an empty line came after it.
    is_taken boolean;
    is_past boolean;
BEGIN
    IF NOT (SELECT bool_and(memory.fold(content) ~ p) FROM unnest(named) AS p) THEN
        RETURN;
    END IF;
    FOR own IN SELECT s FROM memory.sentences(content) AS s UNION ALL SELECT NULL LOOP
        sentence := translate(own, E'\u00a0\u2007\u202f', '   ');
        uncleaned := CASE WHEN strpos(sentence, '[not kept') = 0 THEN sentence ELSE regexp_replace(sentence, '\[not kept[^]]*\]', '', 'g') END;
        names := (SELECT bool_and(memory.fold(uncleaned) ~ p) FROM unnest(named) AS p)
            AND (uncleaned = sentence OR EXISTS (
                SELECT FROM regexp_matches(uncleaned, '[0-9A-Za-z-]*[0-9][0-9A-Za-z-]*', 'g') AS d WHERE NOT memory.is_short(d[1])));
        IF own IS NOT NULL AND part IS NOT NULL AND (NOT names OR in_list AND NOT is_past) THEN
            is_blank := sentence ~ '^\s*$';
            is_item := sentence ~ item;
            is_open := coalesce(is_open, regexp_replace(naming, item, '') !~ '[0-9]' AND NOT EXISTS (SELECT FROM memory.stated_phrases(naming, named)));
            IF is_blank OR in_list AND (NOT is_past OR has_items AND (is_item OR sentence ~ '^[ \t]{2,}\S'))
                OR is_open AND (states OR sentence ~ '[0-9]' OR EXISTS (SELECT FROM memory.stated_phrases(' is 는 ' || sentence, '{}')))
                -- After a mere question one or two words are likely the answer.
                OR NOT states AND (sentence ~* recalls OR sentence !~ '\S\s+\S+\s+\S|[?？]')
                OR sentence ~* goes_on THEN
                IF is_blank THEN
                    is_past := is_taken;
                ELSE
                    in_list := in_list OR is_item AND (is_open AND naming !~ item
                        OR char_length(substring(sentence FROM '^\s*')) > char_length(substring(naming FROM '^\s*')));
                    has_items := has_items OR is_item;
                    -- "Oh, right." and "Sorry." tell nothing yet.
                    is_open := is_open AND sentence !~ '[0-9]'
                        AND (sentence !~ '\S\s+\S' OR sentence ~* recalls
                            OR sentence ~* '^\s*(?:(?:no|sorry|actually|now|and|아니|아)[,\s]+)?(?:(?:it|that)\y|그건|그게|이건)')
                        AND NOT EXISTS (SELECT FROM memory.stated_phrases(memory.going_on(sentence, is_item), '{}'));
                    is_taken := true;
                    is_past := sentence ~ '\n\s*\n\s*$';
                    states := true;
                END IF;
                part := part || own;
                CONTINUE;
            END IF;
        END IF;
        IF states THEN
            RETURN NEXT ltrim(rtrim(part, E'.!?？！。 \t\r\n\u00a0\u2007\u202f'), E' \t\r\n\u00a0\u2007\u202f');
        END IF;
        part := NULL;
        states := false;
        IF names THEN
            part := own;
            naming := sentence;
            states := NOT memory.only_asks(sentence, asked);
            is_open := NULL;
            -- From the scope on.
            uncleaned := memory.fold(sentence);
            uncleaned := substr(uncleaned, (SELECT max(regexp_instr(uncleaned, p)) FROM unnest(named) AS p));
            has_items := uncleaned ~ listed;
            in_list := has_items OR uncleaned ~ opens;
            is_taken := uncleaned !~ (opens || '(?!\s*\S)');
            is_past := in_list AND is_taken AND sentence ~ '\n\s*\n\s*$';
        END IF;
    END LOOP;
END $$;

-- The words of a statement that look like the value and hold no long number: capitalized words after "is", ":", "=", "changed to"
-- or the scope and a comma, or before "is my ...", a Korean phrase that an ending such as 이야 closes, and Korean lines after ":".
-- "named" holds the patterns of the scope's words. Without one the text starts at the link.
CREATE FUNCTION memory.stated_phrases(statement text, named text[]) RETURNS SETOF text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    named_from integer;
    named_to integer;
    before text;
    rest text;
    english text;
    phrase text;
    -- Words that are capitalized or stand before 은/는/이/가 without being anyone's or anything's name.
    plain CONSTANT text := 'What|Which|Who|Whose|Whom|Where|When|Why|How|I|Me|My|Mine|You|Your|Yours|We|Us|Our|Ours|He|Him|His|She|Her|Hers|They|Them|Their|Theirs|It|Its|This|That|These|Those|There|Here'
        || '|Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday|Mon|Tue|Tues|Wed|Thu|Thurs|Fri|Sat|Sun|Today|Tomorrow|Yesterday|AM|PM'
        || '|The|An?|And|But|Or|So|If|Is|Was|Are|Do|Does|Did|Can|Could|Would|Should|Not|No|Yes|Ok|Okay|OK|Please|Remember|Remind|Note|Also|Now|Actually'
        || '|Sorry|Thanks|Thank|Hello|Hi|Hey|Well|Oh|Ah|Right|Wait|Let|Just|Maybe|Then|Ready|Sure|Great'
        || '|Dr|Mr|Mrs|Ms|Prof|Capt|Cmdr|Supt|Lt|Sgt|Col|Maj|Gen|Rev';
    months CONSTANT text := '^(?:January|February|March|April|May|June|July|August|September|October|November|December)$';
    korean_plain CONSTANT text := '^(?:지금은|지금|이제는|이제|오늘|내일|어제|[월화수목금토일]요일|무엇|무슨|누구|어디|언제|얼마|어느|어떤|어떻게|우리|저희|너희|당신|본인|자기|이것|그것|저것|이거|그거|저거|여기|거기|저기|이건|그건|저건|이게|그게|저게)$';
    word CONSTANT text := '(?:[A-ZÀ-ÖØ-Þ][0-9A-Za-zÀ-ÖØ-öø-ÿ''‘’&\u2010\u2011-]*|[0-9]+[0-9A-Za-z-]*)';
    copula CONSTANT text := '(?:이야|이에요|이예요|예요|입니다|이셔|이세요|이십니다|이고|이며|이지만|인데|이니까|이다|이었어|였어|이지|이죠|이잖아|이거든|이네|이구나|이래|이라고|야|고|며|지만|니까|(?:으)?로\s+(?:바뀌|바꾸|변경|옮)[가-힣]*)요?(?=[\s,.!?]|$)';
BEGIN
    statement := normalize(statement, NFC);
    IF cardinality(named) = 0 THEN
        before := '';
        rest := statement;
    ELSE
        -- Of a scope written with a space inside, the last part leads to the value.
        SELECT min(at), max(till - char_length(substring(substr(folded, at, till - at) FROM '\S*$'))) INTO named_from, named_to
        FROM memory.fold(statement) AS folded, unnest(named) AS p, regexp_instr(folded, p) AS at, regexp_instr(folded, p, 1, 1, 1) AS till;
        before := left(statement, named_from - 1);
        rest := substr(statement, named_to);
    END IF;

    IF before || rest ~ '[A-ZÀ-ÖØ-Þ]' THEN
        english := coalesce(substr(rest, nullif(regexp_instr(rest, '^[^\s,]*,|\y(?:is|was|are|were|(?:it|that)[''‘’]s|(?:changed|moved) to)\y|[=:]', 1, 1, 1, 'i'), 0)), '');
        -- Without a link after the scope only the clause before "is my <scope>" can be the value.
        IF before ~* '\s(?:is|was|are|were)\s+(?:(?:my|our|the|his|her|their|your)\s+)?$' THEN
            english := english || ', ' || coalesce(substring(
                regexp_replace(before, '\s(?:is|was|are|were)\s+(?:(?:my|our|the|his|her|their|your)\s+)?$', '', 'i')
                FROM '((?:' || word || '\s+(?:(?:and|of|the|&)\s+)*)*' || word || ')$'), '');
        END IF;
        -- Each line of an address and each item of a list is a value of its own: another text may write them in one.
        english := regexp_replace(replace(english, E'\n', ','), '(?<![0-9A-Za-z])[0-9]{1,3}[.)](?=\s)|\y(?:' || plain
            || ')\y(?!-)(?:[''‘’](?:s|m|d|re|ve|ll)\y)?\.?|\y[A-Z][a-z]*n[''‘’]t\y|[''‘’](?:s|S|m|d|re|ve|ll)\y', ',', 'g');
        RETURN QUERY
            SELECT r[1] FROM regexp_matches(english, '(?<![0-9A-Za-zÀ-ÖØ-öø-ÿ])(' || word || '(?:\s+' || word || ')*)(?![0-9A-Za-zÀ-ÖØ-öø-ÿ''‘’&-]|[./_#+@*—\\]+[0-9])', 'g') AS r
            WHERE r[1] ~ '[A-ZÀ-ÖØ-Þ][A-Za-zÀ-ÖØ-öø-ÿ]' AND r[1] !~ months AND (r[1] ~ '\s' OR r[1] !~ '[0-9]');
    END IF;

    IF before || rest !~ '[가-힣].*[가-힣]' THEN
        RETURN;
    END IF;
    FOREACH phrase IN ARRAY ARRAY[
        substring(rest FROM '^[^,]*?[은는이가]\s+(?:(?:지금은|지금|이제)\s+)?([^,]+?)' || copula),
        CASE WHEN rest ~ ('^[가-힣]*?' || copula)
            THEN substring(before FROM '([^,.!?:]+)[은는이가]\s+(?:(?:내|제|우리)\s+)?$') END
    ] || ARRAY(
        -- "집 주소: ..." links the scope to each line after it and needs no ending.
        SELECT split_part(regexp_replace(line, memory.item_pattern(), ''), ',', 1)
        FROM regexp_split_to_table(substring(rest FROM '^[^\s:=]*\s*[:=](.*)$'), '\n') AS line
    ) LOOP
        phrase := btrim(phrase, E' \t\r\n"''“”‘’().!*•-');
        CONTINUE WHEN phrase IS NULL OR phrase ~ korean_plain OR phrase !~ '[가-힣].*[가-힣]'
            -- 고, 며, 지만 and 니까 also follow a verb. Its past ends in ㅆ, as in "잊어버렸고", and so does 있.
            OR phrase ~ '[가-힣]$' AND (ascii(right(phrase, 1)) - ascii('가')) % 28 = 20;
        RETURN NEXT phrase;
        -- Another sentence may say 김하늘 where this one says 김하늘 선생님, or "참고로 김하늘".
        phrase := regexp_replace(phrase, '\s*(?:선생님|교수님|박사님|원장님|님|씨)$', '');
        IF phrase ~ '[가-힣].*[가-힣]' THEN
            RETURN NEXT phrase;
        END IF;
    END LOOP;
END $$;

-- The plain word in small letters that a sentence links to the scope: after "is" and like links up to the end of the clause, or
-- before a Korean ending. "named" is as for stated_phrases; without it the sentence must start with "it is" or like words.
CREATE FUNCTION memory.stated_word(sentence text, named text[]) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce((
        SELECT w[1] FROM regexp_matches(clause, '(?:\y(?:is|was|are|were|(?:[Ii]t|[Tt]hat)[''‘’]s|(?:changed|moved|set) to)\y|[=:])\s*(?:(?:now|still|just|actually|simply|currently|always|called|named|(?:changed|moved|set) to)\s+)*["''“‘]?'
            || '([a-zß-öø-ÿ][a-zß-öø-ÿ''‘’\u2010\u2011-]+)(?![0-9A-Za-zÀ-ÖØ-öø-ÿ_@/&]|[.:][0-9A-Za-z/])(\s+\S)?', 'g') WITH ORDINALITY AS m(w, n)
        -- "is changed to", "is getting old": more follows and tells what the word is about.
        WHERE NOT (w[1] ~ '(?:ed|ing)$' AND w[2] IS NOT NULL) AND w[1] <> ALL (
            '{mine,yours,now,still,just,actually,simply,currently,always,changed,moved,set,a,an,the,my,our,your,his,her,their,its,this,that,these,those,it,he,she,they,we,you,i,me,us,them,who,what,where,when,why,how,which,there,here
            ,in,on,at,by,for,from,with,without,of,to,as,into,near,under,over,above,below,behind,between,inside,outside,before,after,until,since,about,around,up,down,off,out
            ,not,no,yes,never,also,so,too,very,really,quite,only,even,again,already,almost,maybe,probably,please,then,than,if,or,and,but,because
            ,be,been,being,do,does,did,have,has,had,can,could,will,would,shall,should,may,might,must
            ,new,old,good,great,bad,nice,fine,best,better,worse,easy,hard,important,private,secret,wrong,right,correct,different,same,similar,available,unknown,ready,done,gone,lost,free,full,empty
            ,called,named,located,written,kept,known,hidden,taken,one,some,any,all,both,each,every,many,more,most,much,few,something,nothing,upstairs,downstairs,today,tomorrow,yesterday}'::text[])
        ORDER BY n LIMIT 1),
        substring(rest FROM '(?<![0-9A-Za-z._@/-])([A-Za-z][A-Za-z''‘’-]+(?:\s+[A-Z][A-Za-z''‘’-]+)*)(?:(?:이?(?:야|에요|예요|다|고|며|지만|니까|네|래|라고)|입니다|인데|이었어|였어|이지|이죠|이잖아|이거든|이구나)요?(?:[\s,.!?]|$)|(?:으)?로\s+(?:바뀌|바꾸|바꿨|변경|옮))'))
    FROM (SELECT CASE WHEN cardinality(named) = 0 THEN substring(sentence FROM '^\s*(?:(?:[Nn]o|[Ss]orry|[Aa]ctually|[Nn]ow|[Aa]nd|아니|아)[,\s]+)?((?:[Ii]t|[Tt]hat)(?:[''‘’]s| is)\y.*|(?:그건|그게|이건)\s.*)$')
            ELSE (SELECT substr(sentence, max(at)) FROM unnest(named) AS p, regexp_instr(memory.fold(sentence), p) AS at) END AS rest) AS r,
        LATERAL regexp_replace(rest, '(?<=[0-9A-Za-z''’"”])(?:,\s|;|\s(?:and|but|so|because|which|when|if)\s).*$', '') AS clause;
$$;

-- Everything a text states of a scope, by how far it reaches. A date or time is of the turn alone. Joined to a letter, or to a
-- group that holds one, it is part of a code, KX-2031, and the whole code reaches as far as any other. An address and a joined
-- name, dana_reed, are codes also without a digit, but "e.g.", "and/or" and "km/h" are none. A handle, @danareed, is one with
-- its @, and without it from four signs on. Compiling this query would take longer than running it.
CREATE FUNCTION memory.stated(content text, scope text) RETURNS TABLE (reach text, value text)
    LANGUAGE sql IMMUTABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp SET jit = off AS $$
    WITH said AS MATERIALIZED (
        SELECT row_number() OVER () AS id, s AS raw, translate(s, E'\u00a0\u2007\u202f', '   ') AS s
        FROM (SELECT DISTINCT s FROM memory.statements(content, stated.scope) AS s) AS d
    ), pieces AS MATERIALIZED (
        -- A pattern that looks back searches from the start of its text, so a long text is cut where no date goes on.
        SELECT id, n, string_agg(piece, '' ORDER BY i) AS piece
        FROM (SELECT id, i, piece, sum(char_length(piece)) OVER (PARTITION BY id ORDER BY i) / 500 AS n
              FROM said, regexp_split_to_table(s, '(?<=\s)(?!\s|[0-9]{1,2}(?![0-9:/]))') WITH ORDINALITY AS p(piece, i)) AS p
        GROUP BY id, n
    ), dated AS MATERIALIZED (
        SELECT '(?<![0-9A-Za-z])(?<![0-9][./:~–-])(?:' || w || ')(?![0-9A-Za-z])(?![./:~–-][0-9])' AS pattern,
            '(?<![0-9A-Za-z])(?<![0-9][:~])(?<![0-9A-Za-z][./_#+&@*—\\\u2010\u2011\u2013-])(?<![가-힣][/_#+&@*—\\\u2010\u2011\u2013-])(?:' || w
                || ')(?![0-9A-Za-z])(?![:~][0-9])(?![./_#+&@*—\\\u2010\u2011\u2013-]+[0-9A-Za-z])(?![/_#+&@*—\\\u2010\u2011\u2013-]+[가-힣])' AS alone,
            '^' || w || '$' AS whole,
            ARRAY(SELECT memory.scope_pattern(stated.scope, o) FROM regexp_split_to_table(stated.scope, '\s+') AS o) AS named
        FROM memory.when_pattern() AS w
    ), undated AS MATERIALIZED (
        SELECT string_agg(regexp_replace(piece, alone, ' , ', 'g'), '' ORDER BY n) AS s FROM pieces, dated GROUP BY id
    )
    SELECT 'statement', raw FROM said
    UNION
    SELECT v.reach, v.value
    FROM (
        SELECT 'turn' AS reach, btrim(t[1], '. ') AS value FROM pieces, dated, regexp_matches(piece, '(' || pattern || ')', 'g') AS t
        UNION ALL
        SELECT 'wide', c.code
        FROM undated, dated, unnest(ARRAY[
            '((?:[0-9A-Za-z+-]|,(?=[0-9]{3}))*[0-9](?:[0-9A-Za-z:./+-]|,(?=[0-9]{3}))*)',
            -- One number written in groups, such as 010 1234 5678.
            '(?<![0-9A-Za-z])([0-9]+(?:(?:[ ./-]|\) )[0-9]+)+)(?![0-9A-Za-z])',
            -- Groups of letters and digits joined by a sign. After a digit the Korean one may carry a particle.
            '(?<![0-9A-Za-z가-힣])((?:[0-9A-Za-z]+|[가-힣]+(?=[/_#+&@*—\\\u2010\u2011\u2013-]))(?:(?:[./_#+&@*—\\\u2010\u2011\u2013-]+|(?<=[0-9]):)[0-9A-Za-z]+'
                || '|[/_#+&@*—\\\u2010\u2011\u2013-]+[가-힣]+(?=[/_#+&@*—\\\u2010\u2011\u2013-])|[/_#+&@*—\\\u2010\u2011\u2013-]+[가-힣])+)']) WITH ORDINALITY AS p(p, n),
            regexp_matches(s, p, 'g') AS t, btrim(t[1], '.,:/+-') AS c(code)
        WHERE c.code !~ whole AND (n < 3 OR c.code ~ '[0-9]' AND c.code ~ '[A-Za-z가-힣]')
        UNION ALL
        SELECT 'wide', regexp_replace(t[1], '[].,;:!?''’)}/_-]+$', '')
        FROM said, dated, unnest(ARRAY[
            '([A-Za-z][0-9A-Za-z+.-]*://[^\s<>"“”가-힣]+(?:[가-힣]+[/_=&?#%-][^\s<>"“”가-힣]*)*)',
            '([0-9A-Za-zÀ-ÖØ-öø-ÿ][0-9A-Za-zÀ-ÖØ-öø-ÿ._%+''’-]*@[0-9A-Za-zÀ-ÖØ-öø-ÿ-]+(?:[.][0-9A-Za-zÀ-ÖØ-öø-ÿ-]+)*)',
            '(?<![0-9A-Za-zÀ-ÖØ-öø-ÿ])([0-9A-Za-zÀ-ÖØ-öø-ÿ+-]+(?:[_.@/][0-9A-Za-zÀ-ÖØ-öø-ÿ+-]+)+)']) AS p,
            regexp_matches(s, p, 'g') AS t
        WHERE t[1] ~ '[A-Za-zÀ-ÖØ-öø-ÿ]' AND t[1] !~ whole
            AND t[1] !~* '^(?:[a-z](?:[./][a-z])+|[a-z]{1,2}(?:/[a-z]{1,2})+|ph[.]d|and/or|s?he/s?he|his/hers?|hers?/his|him/her|yes/no)$'
            -- "email/phone" repeats the scope.
            AND NOT (t[1] !~ '[.@_]' AND memory.fold(t[1]) ~ ANY (named))
        UNION ALL
        -- A Korean plate, 12가2031, whatever year or time its digits look like, but no "10시30분", and a code written in groups,
        -- DE89 3704 0044 or QZ 4471, which another text may write closed. "KX 2031" may be a year.
        SELECT 'wide', t[1]
        FROM said, dated, LATERAL (SELECT '(?!(?:I|A[MNST]|B[EY]|I[FNS]|MY|NO|O[FKNR]|PM|SO|TO|WE|AND|ARE|BUT|FOR|NOT|NOW|THE|WAS|YOU)\y)(?:[A-Z]{1,3}|[0-9]{1,4})' AS beside) AS g, unnest(ARRAY[
            '(?<![0-9])([0-9]{1,4}[가-힣]{1,2}[0-9]+|[0-9]{2,3}(?:[가-힣]{1,2}| [가-힣]) ?[0-9]{4})(?![0-9])',
            '(?<![0-9A-Za-z])([0-9A-Z]{0,7}[0-9][0-9A-Z]{0,7}(?: [0-9A-Z]{1,5})* [0-9A-Z]{0,7}[0-9][0-9A-Z]{0,7})(?![0-9A-Za-z])',
            '(?<![0-9A-Za-z])((?:[B-HJ-Z]|[A-Z]{2,5})(?: [0-9A-Z]{1,5})* [0-9A-Z]{0,7}[0-9][0-9A-Z]{0,7})(?![0-9A-Za-z])',
            '(?<![0-9A-Za-z])([A-Za-z]{2}[0-9]{2}(?: [A-Za-z]{4})?(?: [0-9]{4}){2,}(?: [0-9]{1,3})?)(?![0-9A-Za-z])',
            -- 010 2031 1998: a group may look like a year.
            '(?<![0-9A-Za-z])([0-9]{2,4}(?: [0-9]{3,4}){2,}(?: [0-9]{1,4})?)(?![0-9A-Za-z])',
            -- AB12 CDE: short groups of capitals or digits beside one that holds both, but no "3PM EST" and no "QZ4471 IS".
            '(?<![0-9A-Za-z])((?:' || beside || ' )*(?![0-9]+(?:[AP]M|ST|ND|RD|TH|[KMGT]B|[KCM]?M|[KM]?G|[KLHX])\y)(?=[A-Z]*[0-9])(?=[0-9]*[A-Z])[0-9A-Z]{2,7}(?: '
                || beside || ')+)(?![0-9A-Za-z])',
            -- LB 19 XYZ, but no "DEC 24 THU".
            '(?<![0-9A-Za-z])((?!(?:JAN|FEB|MAR|APR|MAY|JUN|JUL|AUG|SEP|OCT|NOV|DEC|MON|TUE|WED|THU|FRI|SAT|SUN)\y)(?=[A-Z])' || beside
                || ' [0-9]{1,4} (?=[A-Z])' || beside || ')(?![0-9A-Za-z])']) AS p,
            -- A time such as 10AM belongs to no code.
            regexp_matches(regexp_replace(s, '(?<![0-9A-Za-z])(?:0?[1-9]|1[0-2])[AP]M(?![0-9A-Za-z])', ',', 'g'), p, 'g') AS t
        WHERE t[1] ~ '[A-Za-z가-힣]|^[0-9]{2,4}(?: [0-9]{3,4}){2}' AND t[1] !~ '^[0-9]+ ?(?:년|월|일|시|분|초|시간|개월|주년|주일|박|명|개|원|천|만|억|천원|만원|살|세|대|장|권|쪽|번|회|차|동|층|평|등)[가-힣]? ?[0-9]'
            AND t[1] !~* '^(?:jan|feb|mar|apr|may|june?|july?|aug|sept?|oct|nov|dec|mon|tue|wed|thu|fri|sat|sun|am|pm) [0-9]{1,4}$'
            AND regexp_replace(t[1], '\y[A-Z]+ ', '', 'g') !~ whole
        UNION ALL
        -- A phone number with its country or area code, +82 10 2031 1998 or (02) 2031-1998, whatever years its groups look
        -- like. Without the brackets, and without the "(0)" of +44 (0)20, it is found closed as well.
        SELECT 'wide', btrim(f.form)
        FROM said, LATERAL regexp_replace(s, '(?<![0-9A-Za-z./-])(?:(?:19|20)[0-9]{2}([./-])[0-9]{1,2}\1[0-9]{1,2}|[0-9]{1,2}([./-])[0-9]{1,2}\2(?:19|20)[0-9]{2})(?![0-9A-Za-z]|[./-][0-9])', ' , ', 'g') AS u,
            LATERAL (SELECT '(?:[ ./\u2010\u2011\u2013-]| ?\(|\)[ ./-]?)' AS sep) AS g, unnest(ARRAY[
            '(?<![0-9A-Za-z+])\+ ?(\(?[0-9]{1,4}(?:' || sep || '[0-9]{1,8})+)(?![0-9A-Za-z:])',
            '(?<![A-Za-z])(?<![0-9+(] ?)(\((?:0[0-9]{0,3}|(?!(?:19|20)[0-9]{2})[1-9][0-9]{2,3})\)[ ./-]?(?:[0-9]{1,4}' || sep || ')?[0-9]{3,4}' || sep || '[0-9]{3,4})(?![0-9A-Za-z:])',
            '(?<![0-9A-Za-z+(])(?<![0-9][ ./-])(0[0-9]{1,3}[ ./-][0-9]{3,4}[ ./-][0-9]{4}|[0-9]{1,4}[ ./-][0-9]{1,4}(?:[ ./-][0-9]{3,4}){2,})(?![0-9A-Za-z:])']) AS p,
            regexp_matches(u, p, 'g') AS t, LATERAL unnest(ARRAY[t[1], regexp_replace(t[1], '[ ]?[()]+[ ]?', ' ', 'g'), replace(t[1], '(0)', '')]) AS f(form)
        WHERE char_length(regexp_replace(f.form, '[^0-9]', '', 'g')) BETWEEN 7 AND 15
        UNION ALL
        SELECT 'wide', h.form
        FROM said, regexp_matches(s, '(?<![0-9A-Za-zÀ-ÖØ-öø-ÿ._%+-])@([A-Za-zÀ-ÖØ-öø-ÿ_](?:[0-9A-Za-zÀ-ÖØ-öø-ÿ_.-]*[0-9A-Za-zÀ-ÖØ-öø-ÿ_])?)', 'g') AS t,
            unnest(ARRAY['@' || t[1], CASE WHEN char_length(t[1]) > 3 THEN t[1] END]) AS h(form)
        WHERE h.form IS NOT NULL
        UNION ALL
        SELECT 'turn', f
        FROM said, dated, LATERAL (SELECT s, 1 WHERE s !~ '[.!?？！。\n]'
                UNION ALL SELECT * FROM memory.sentences(s) WITH ORDINALITY AS o WHERE s ~ '[.!?？！。\n]') AS o(own, n), memory.stated_phrases(CASE WHEN n = 1 THEN own
            -- After a colon at the end of a line each sentence is an item, with or without a mark.
            ELSE memory.going_on(own, own ~ memory.item_pattern() OR s ~ '[:：][ \t]*\r?\n') END,
            CASE WHEN n = 1 THEN named ELSE '{}' END) AS f
        WHERE own ~ '\S'
        UNION ALL
        SELECT 'turn', memory.stated_word(own, CASE WHEN n = 1 THEN named ELSE '{}' END)
        FROM said, dated, LATERAL (SELECT s, 1 WHERE s !~ '[.!?？！。\n]'
                UNION ALL SELECT * FROM memory.sentences(s) WITH ORDINALITY AS o WHERE s ~ '[.!?？！。\n]') AS o(own, n)
    ) AS v
    -- A scope holds no digit.
    WHERE (v.value ~ '^@' OR NOT memory.is_short(v.value)) AND (v.value ~ '[0-9]'
        OR strpos(lower(stated.scope), lower(v.value)) = 0 OR NOT memory.writes(stated.scope, lower(v.value)));
$$;

CREATE FUNCTION memory.excluded_values(content text, person text) RETURNS TABLE (scope text, reach text, value text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT e.scope, v.reach, v.value
    FROM memory.exclusions AS e, memory.stated(content, e.scope) AS v
    WHERE e.holder = person AND e.released_at IS NULL;
$$;

CREATE FUNCTION memory.states_excluded(content text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT FROM memory.exclusions AS e, memory.statements(content, e.scope)
                   WHERE e.holder = public.lina_current_person() AND e.released_at IS NULL);
$$;

-- Takes the texts of "gone" that go as they stand out of a text: a statement, which leaves its entry in "marks", and a value
-- of over 200 signs. "quoted" adds the places of a digest's quotes, by their distances from its end (0431). All are looked up
-- in the text as it was, since two statements can share a sentence. Places that overlap go as one and leave the first mark.
CREATE FUNCTION talk.erase_places(body text, gone text[], marks text[], quoted jsonb DEFAULT '[]') RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    size CONSTANT integer := char_length(body);
    firsts integer[] := '{}';
    pasts integer[] := '{}';
    names text[] := '{}';
    kept text := '';
    unread integer := 1;
    at integer;
    further integer;
    place record;
BEGIN
    FOR n IN 1 .. cardinality(gone) LOOP
        CONTINUE WHEN gone[n] = '' OR marks[n] IS NULL AND char_length(gone[n]) <= 200;
        at := strpos(body, gone[n]);
        WHILE at > 0 LOOP
            firsts := firsts || at;
            pasts := pasts || at + char_length(gone[n]);
            names := names || coalesce(marks[n], '[not kept]');
            further := strpos(substr(body, at + 1), gone[n]);
            at := CASE WHEN further > 0 THEN at + further ELSE 0 END;
        END LOOP;
    END LOOP;
    FOR place IN
        SELECT p.* FROM (
            SELECT * FROM unnest(firsts, pasts, names)
            UNION ALL
            SELECT greatest(size - q."from" + 1, 1), least(size - q."to" + 1, size + 1), '[not kept]'
            FROM jsonb_to_recordset(quoted) AS q ("from" integer, "to" integer) WHERE q."from" > q."to"
        ) AS p (first, past, mark)
        ORDER BY p.first, p.past DESC, p.mark COLLATE "C"
    LOOP
        IF place.first >= unread THEN
            kept := kept || substr(body, unread, place.first - unread) || place.mark;
        END IF;
        unread := greatest(unread, place.past);
    END LOOP;
    RETURN kept || substr(body, unread);
END $$;

-- A text with "[not kept: <scope>]" in place of each statement of one of the scopes.
CREATE FUNCTION memory.without_statements(content text, scopes text[]) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT talk.erase_places(content, coalesce(array_agg(s), '{}'), coalesce(array_agg('[not kept: ' || scope || ']'), '{}'))
    FROM unnest(scopes) AS scope, memory.statements(content, scope) AS s;
$$;

-- Takes each text of "gone" out. A statement is replaced as it stands by its entry in "marks"; a value has no entry there
-- and goes wherever it is written, as "[not kept]". A tool's arguments and results are anyone's data, so a number that is the
-- value goes as well. A row the core builds and reads back passes "fixed", a pattern for the paths of its ids and fixed words:
-- these, its numbers and its UUIDs stay, and only text is erased. "path" is where "doc" stands in that row.
CREATE FUNCTION talk.erase_in_json(doc jsonb, gone text[], marks text[], fixed text DEFAULT NULL, path text DEFAULT '') RETURNS jsonb
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    uuid CONSTANT text := '^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$';
BEGIN
    CASE jsonb_typeof(doc)
        WHEN 'object' THEN
            RETURN (SELECT coalesce(jsonb_object_agg(
                    -- A field's name, such as "name", is no value.
                    CASE WHEN key ~ '^[a-z_]*$' OR fixed IS NOT NULL AND key ~ uuid THEN key ELSE talk.erase_in_text(key, gone, marks) END, CASE
                    -- The core reads these back as ids and numbers.
                    WHEN key IN ('id', 'uid', 'ref', 'reply_to', 'retry_of', 'edit_version', 'approval_answer_id', 'repeated_sources',
                        'background_ids') OR path || '.' || key ~ fixed THEN value
                    -- The name of a called tool, also of one named "read".
                    WHEN key = 'tool_name' OR key = 'name' AND doc ? 'arguments' THEN value
                    ELSE talk.erase_in_json(value, gone, marks, fixed, path || '.' || key) END), '{}')
                FROM jsonb_each(doc));
        WHEN 'array' THEN
            RETURN (SELECT coalesce(jsonb_agg(talk.erase_in_json(value, gone, marks, fixed, path) ORDER BY n), '[]')
                FROM jsonb_array_elements(doc) WITH ORDINALITY AS a(value, n));
        WHEN 'string' THEN
            RETURN CASE WHEN fixed IS NOT NULL AND doc #>> '{}' ~ uuid THEN doc ELSE to_jsonb(talk.erase_in_text(doc #>> '{}', gone, marks)) END;
        WHEN 'number' THEN
            RETURN CASE WHEN fixed IS NULL AND doc #>> '{}' = ANY (gone) THEN to_jsonb('[not kept]'::text) ELSE doc END;
        ELSE
            RETURN doc;
    END CASE;
END $$;

CREATE FUNCTION talk.erase_in_text(body text, gone text[], marks text[]) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    doc jsonb;
    erased jsonb;
    signs text;
BEGIN
    -- A tool's arguments and results are JSON kept as text, and stay JSON.
    IF body ~ '^\s*[\[{]' THEN
        doc := talk.try_jsonb(body);
        IF doc IS NOT NULL THEN
            erased := talk.erase_in_json(doc, gone, marks);
            RETURN CASE WHEN erased = doc THEN body ELSE erased::text END;
        END IF;
    END IF;
    signs := memory.signs(body);
    body := talk.erase_places(body, gone, marks);
    FOR n IN 1 .. cardinality(gone) LOOP
        IF marks[n] IS NULL AND char_length(gone[n]) <= 200 AND strpos(signs, memory.signs(gone[n])) > 0 THEN
            body := regexp_replace(body, memory.value_pattern(gone[n]), '[not kept]', 'g');
        END IF;
    END LOOP;
    RETURN body;
END $$;

-- The same for a digest or note, which names each message it quotes (0431). A changed one loses every quote whole, so that no
-- later forget of such a message has to find it.
CREATE FUNCTION talk.erase_in_digest(body text, quoted jsonb, gone text[], marks text[]) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp
RETURN CASE WHEN talk.erase_in_text(body, gone, marks) = body THEN body
    ELSE talk.erase_in_text(talk.erase_places(body, gone, marks, quoted), gone, marks) END;

-- What may be kept of a text that serves no turn, such as a to-do or an idea. "Buy 3 brushes. My room is 3." keeps the
-- brushes. "about" is a text whose values go too, such as the message a reason was written for.
CREATE FUNCTION memory.without_excluded(content text, about text DEFAULT NULL) RETURNS text
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT talk.erase_in_text(
        memory.without_statements(content, ARRAY(
            SELECT e.scope FROM memory.exclusions AS e
            WHERE e.holder = public.lina_current_person() AND e.released_at IS NULL ORDER BY e.exclusion_id)),
        ARRAY(SELECT e.value
              FROM unnest(ARRAY[content, about]) AS t, memory.excluded_values(t, public.lina_current_person()) AS e
              WHERE e.reach <> 'statement' GROUP BY e.value ORDER BY char_length(e.value) DESC, e.value),
        '{}');
$$;

-- Notes what a message states of an excluded detail for as long as its turn is open. A "user" row is what a turn was
-- given: the person's words, a quoted or forwarded text, or a goal's digest that repeats them. A tool's row counts when
-- it quotes what another open turn of the agent withholds, so a search in between carries no copy out.
CREATE FUNCTION talk.withhold_on_message() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT EXISTS (SELECT FROM talk.turns AS t WHERE t.turn_id = NEW.turn_id AND t.state IN ('queued', 'running')) THEN
        RETURN NULL;
    END IF;
    IF NEW.role = 'user' THEN
        INSERT INTO talk.withheld (turn_id, scope, reach, value)
        SELECT NEW.turn_id, e.scope, e.reach, e.value FROM memory.excluded_values(NEW.content, NEW.holder) AS e
        ON CONFLICT DO NOTHING;
    ELSIF NEW.role = 'tool' THEN
        INSERT INTO talk.withheld (turn_id, scope, reach, value)
        SELECT NEW.turn_id, w.scope, w.reach, w.value
        FROM talk.withheld AS w JOIN talk.turns AS t USING (turn_id)
        WHERE t.agent_id = NEW.agent_id AND t.turn_id <> NEW.turn_id AND w.reach <> 'turn'
            AND talk.erase_in_text(NEW.content, ARRAY[w.value],
                ARRAY[CASE w.reach WHEN 'statement' THEN '[not kept]' END]) <> NEW.content
        ON CONFLICT DO NOTHING;
    END IF;
    RETURN NULL;
END $$;
CREATE TRIGGER messages_withhold AFTER INSERT OR UPDATE OF content ON talk.messages
    FOR EACH ROW WHEN (NEW.turn_id IS NOT NULL) EXECUTE FUNCTION talk.withhold_on_message();

-- A new exclusion covers the messages of the turns still open, the one that asks for it among them.
CREATE FUNCTION talk.withhold_open_turns() RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO talk.withheld (turn_id, scope, reach, value)
    SELECT m.turn_id, e.scope, e.reach, e.value
    FROM talk.turns AS t JOIN talk.messages AS m USING (turn_id),
        memory.excluded_values(m.content, m.holder) AS e
    WHERE t.state IN ('queued', 'running') AND m.role = 'user' AND m.holder = public.lina_current_person()
    ON CONFLICT DO NOTHING;
$$;

-- The same for the messages of these open turns. A message that was being stored while the detail was excluded saw no
-- exclusion, and the exclusion did not see the message, so its turn looks again.
CREATE FUNCTION talk.withhold_again(turns uuid[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO talk.withheld (turn_id, scope, reach, value)
    SELECT m.turn_id, e.scope, e.reach, e.value
    FROM talk.turns AS t JOIN talk.messages AS m USING (turn_id),
        memory.excluded_values(m.content, m.holder) AS e
    WHERE t.turn_id = ANY (turns) AND t.state IN ('queued', 'running') AND m.role = 'user'
    ORDER BY 1, 2, 3, 4
    ON CONFLICT DO NOTHING;
$$;

-- What earlier turns of the same conversation still withhold though they have ended: their erasure failed or is on its way.
-- These open turns are given what those say, so they withhold the same.
CREATE FUNCTION talk.withhold_earlier(turns uuid[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO talk.withheld (turn_id, scope, reach, value)
    SELECT DISTINCT o.turn_id, w.scope, w.reach, w.value
    FROM talk.turns AS o JOIN talk.turns AS t USING (conversation_id) JOIN talk.withheld AS w ON w.turn_id = t.turn_id
    WHERE o.turn_id = ANY (turns) AND o.state IN ('queued', 'running')
        AND t.seq < o.seq AND t.state NOT IN ('queued', 'running')
    ORDER BY 1, 2, 3, 4
    ON CONFLICT DO NOTHING;
$$;

-- Both for a turn of the caller that begins. One that ends looks at its own messages alone: what it was given is noted, and
-- a release in the meantime stands.
CREATE FUNCTION talk.withhold_own(turn uuid, begins boolean) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    own CONSTANT uuid[] := ARRAY(SELECT t.turn_id FROM talk.turns AS t
        WHERE t.turn_id = withhold_own.turn AND t.agent_id = public.lina_current_agent());
BEGIN
    PERFORM talk.withhold_again(own);
    IF begins THEN
        PERFORM talk.withhold_earlier(own);
    END IF;
END $$;

-- Both for every turn a stopped core left open. The start calls it before talk.recover_turns ends them.
CREATE FUNCTION talk.withhold_at_start() RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    unsettled CONSTANT uuid[] := ARRAY(SELECT t.turn_id FROM talk.turns AS t WHERE t.state IN ('queued', 'running'));
BEGIN
    PERFORM talk.withhold_again(unsettled);
    PERFORM talk.withhold_earlier(unsettled);
END $$;

-- The words of the person's message that the agent names as the value. They go from everything the turn read or caused. One
-- that says little, "312" or "iron", takes its whole sentence along: what stands beside it may tell more. A date or
-- time that stands inside a longer one takes the longer one along. Returns those that the message does not hold as a whole.
CREATE FUNCTION talk.withhold_named(turn uuid, scope text, named text[]) RETURNS text[]
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    said CONSTANT text[] := ARRAY(SELECT m.content FROM talk.turns AS t JOIN talk.messages AS m USING (turn_id)
        WHERE t.turn_id = withhold_named.turn AND t.state = 'running' AND t.agent_id = public.lina_current_agent() AND m.role = 'user');
    word text;
    longer text[];
    missing text[] := '{}';
BEGIN
    FOREACH word IN ARRAY named LOOP
        longer := CASE WHEN word ~ ('^' || memory.when_pattern() || '$') THEN ARRAY(
            SELECT t[1] FROM unnest(said) AS c, regexp_matches(c, '([0-9A-Za-z]+(?:[./:~–-][0-9A-Za-z]+)*)', 'g') AS t
            WHERE t[1] <> word AND t[1] ~ ('(?<![0-9])' || regexp_replace(word, '([.+])', '\\\1', 'g') || '(?![0-9])')) ELSE '{}' END;
        INSERT INTO talk.withheld (turn_id, scope, reach, value)
        SELECT withhold_named.turn, withhold_named.scope, r, CASE r WHEN 'statement' THEN ltrim(rtrim(s, E'.!?？！。 \t\r\n\u00a0\u2007\u202f'), E' \t\r\n\u00a0\u2007\u202f') ELSE v END
        FROM unnest(said) AS c, unnest(word || longer) AS v, memory.sentences(c) AS s,
            unnest(CASE WHEN memory.is_short(v) OR v = lower(v) AND v !~ '[0-9가-힣\s]'
                THEN '{statement,wide}' ELSE '{wide}' END::text[]) AS r
        WHERE NOT memory.writes(withhold_named.scope, lower(v)) AND (memory.writes(CASE r WHEN 'statement' THEN s ELSE c END, v)
            OR cardinality(longer) > 0 AND r = 'wide')
        ON CONFLICT DO NOTHING;
        IF NOT FOUND AND NOT EXISTS (SELECT FROM talk.withheld AS w WHERE w.turn_id = withhold_named.turn
                AND memory.fold(w.scope) = memory.fold(withhold_named.scope) AND w.value = word) THEN
            missing := missing || word;
        END IF;
    END LOOP;
    RETURN missing;
END $$;

CREATE FUNCTION talk.withheld_values(turn uuid) RETURNS TABLE (scope text, reach text, value text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT w.scope, w.reach, w.value FROM talk.withheld AS w JOIN talk.turns AS t USING (turn_id)
    WHERE w.turn_id = withheld_values.turn AND t.agent_id = public.lina_current_agent();
$$;

-- The turns that withhold something, with the values their files must lose. An ended one is among them when an exclusion
-- reached it as it ended, too late for its own end to erase it.
CREATE FUNCTION talk.withheld_turns() RETURNS TABLE (turn uuid, conversation uuid, since timestamptz, ended boolean, gone text[])
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT t.turn_id, t.conversation_id, t.created_at, t.state NOT IN ('queued', 'running'),
        coalesce(array_agg(DISTINCT w.value) FILTER (WHERE w.reach = 'wide'), '{}')
    FROM talk.withheld AS w JOIN talk.turns AS t USING (turn_id)
    GROUP BY t.turn_id ORDER BY t.turn_id;
$$;

-- Whether a turn has ended. It waits for a transaction that is ending the turn, and never for a turn that runs.
CREATE FUNCTION talk.has_ended(turn uuid) RETURNS boolean
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT t.state NOT IN ('queued', 'running') FROM talk.turns AS t WHERE t.turn_id = has_ended.turn FOR SHARE;
$$;

-- A later turn of the same conversation was given what the ended turn says, so it withholds the same, and its own end
-- erases what it made of it. Notes that for one open turn and returns it, or NULL when none is left.
CREATE FUNCTION talk.withhold_later(turn uuid) RETURNS uuid
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    later uuid := talk.later_without(turn);
BEGIN
    -- First the row, as the opening of that turn does, which then notes the same values.
    PERFORM FROM talk.turns AS t WHERE t.turn_id = later FOR KEY SHARE;
    INSERT INTO talk.withheld (turn_id, scope, reach, value)
    SELECT later, w.scope, w.reach, w.value FROM talk.withheld AS w
    WHERE w.turn_id = withhold_later.turn AND later IS NOT NULL
    ORDER BY 2, 3, 4
    ON CONFLICT DO NOTHING;
    RETURN later;
END $$;

-- An open turn of the conversation that does not withhold yet what this one does.
CREATE FUNCTION talk.later_without(turn uuid) RETURNS uuid
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT o.turn_id FROM talk.turns AS t JOIN talk.turns AS o USING (conversation_id)
    WHERE t.turn_id = later_without.turn AND o.turn_id <> t.turn_id AND o.state IN ('queued', 'running')
        AND EXISTS (SELECT w.scope, w.reach, w.value FROM talk.withheld AS w WHERE w.turn_id = t.turn_id
                    EXCEPT SELECT w.scope, w.reach, w.value FROM talk.withheld AS w WHERE w.turn_id = o.turn_id)
    ORDER BY o.seq LIMIT 1;
$$;

-- Erases what an ended turn still withholds, with what was made of it since. An open turn is left to its own end. Returns
-- false, and erases nothing, when talk.withhold_later has to run again. The caller holds the forget lock and the events'
-- lock. The conversation's row comes next, before any message, as in the opening of a turn; it also keeps a new turn out.
CREATE FUNCTION talk.finish_withheld(turn uuid) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    ended talk.turns;
BEGIN
    SELECT t.* INTO ended FROM talk.turns AS t WHERE t.turn_id = finish_withheld.turn AND t.state NOT IN ('queued', 'running');
    IF NOT FOUND THEN
        RETURN true;
    END IF;
    PERFORM FROM talk.conversations AS c WHERE c.conversation_id = ended.conversation_id FOR UPDATE;
    IF talk.later_without(ended.turn_id) IS NOT NULL THEN
        RETURN false;
    END IF;
    PERFORM talk.erase_withheld(ended.turn_id, EXISTS (SELECT FROM talk.turns AS o
        WHERE o.conversation_id = ended.conversation_id AND o.state IN ('queued', 'running')));
    PERFORM memory.withdraw_summaries(ended.turn_id);
    UPDATE talk.conversations AS c SET summary = NULL
    WHERE c.conversation_id = ended.conversation_id AND c.after_turn >= ended.seq;
    RETURN true;
END $$;

-- Whether a text the open turn would write outside itself holds what it withholds there. A detached job can outlive the
-- turn. When the turn's end erased the values it also made the job stale, and nothing is left to tell what such a job
-- writes, so everything counts.
CREATE FUNCTION talk.withholds(turn uuid, content text) RETURNS boolean
    LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF EXISTS (SELECT FROM (SELECT memory.signs(withholds.content) AS signs OFFSET 0) AS b, talk.withheld_values(withholds.turn) AS w
               WHERE w.reach = 'wide' AND CASE WHEN strpos(b.signs, memory.signs(w.value)) > 0 THEN memory.writes(withholds.content, w.value) END) THEN
        RETURN true;
    END IF;
    -- An open turn stops here: a statement that names the jobs would lock their table, also where it reads none of them.
    IF NOT EXISTS (SELECT FROM talk.turns AS t WHERE t.turn_id = withholds.turn AND t.state NOT IN ('queued', 'running')
                       AND t.agent_id = public.lina_current_agent()) THEN
        RETURN false;
    END IF;
    RETURN EXISTS (SELECT FROM talk.background_jobs AS j WHERE j.origin_turn_id = withholds.turn AND j.state = 'stale');
END $$;

-- A page read during the turn that quotes the value goes whole: its passages are offsets into the text.
CREATE FUNCTION memory.erase_withheld_sources(messages bigint[], wide text[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    DELETE FROM memory.sources AS s
    WHERE s.message_id = ANY (messages)
        -- The address a redirect led to stands in no column of the source, but a feed contribution keeps it.
        AND EXISTS (SELECT FROM (SELECT t AS body, memory.signs(t) AS signs
                                 FROM talk.web_page_read(s.turn_id, s.message_id, s.source_id) AS r,
                                     concat_ws(' ', s.origin, r.landed, s.body) AS t OFFSET 0) AS b, unnest(wide) AS w
                    -- CASE keeps the order.
                    WHERE CASE WHEN strpos(b.signs, memory.signs(w)) > 0 THEN memory.writes(b.body, w) END);
    -- A search or open under way reads again instead of delivering what it already fetched.
    INSERT INTO memory.shared_forget_marks DEFAULT VALUES;
$$;

-- The agent's inner notes on this holder, and the receipts that copy their lines. An appraisal may have read the turn's
-- "messages" between its end and a late erasure. Another note or receipt counts from "since" on, and only for "wide". A text
-- that would change goes whole: a mark could make it longer than its column takes.
CREATE FUNCTION memory.erase_withheld_notes(agent text, person text, messages bigint[], since timestamptz, gone text[], marks text[], wide text[])
    RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    -- The new revision makes an appraisal that has read the old words start again.
    UPDATE memory.inner_notes AS n
    SET felt = q.felt, plain_unsaid = q.plain_unsaid, held = q.held, revision = n.revision + 1
    FROM (SELECT o.note_id,
              CASE WHEN talk.erase_in_text(o.felt, w.texts, w.names) = o.felt THEN o.felt ELSE '' END AS felt,
              CASE WHEN talk.erase_in_text(o.plain_unsaid, w.texts, w.names) = o.plain_unsaid THEN o.plain_unsaid ELSE '' END AS plain_unsaid,
              CASE WHEN talk.erase_in_text(o.held, w.texts, w.names) = o.held THEN o.held ELSE '' END AS held
          FROM memory.inner_notes AS o, LATERAL (SELECT gone, marks WHERE o.source_message_id = ANY (messages)
              UNION ALL SELECT wide, '{}' WHERE o.source_message_id = ANY (messages) IS NOT TRUE AND o.written_at >= since) AS w(texts, names)
          WHERE o.agent_id = agent AND o.holder = person AND o.state <> 'withdrawn') AS q
    WHERE n.note_id = q.note_id AND (n.felt, n.plain_unsaid, n.held) IS DISTINCT FROM (q.felt, q.plain_unsaid, q.held);
    -- A receipt holds one line for each text of the note. One with no line left goes.
    WITH kept AS (
        SELECT r.turn_id, r.inner_id, r.words AS before, (
            SELECT string_agg(l.line, E'\n' ORDER BY l.n) FROM string_to_table(r.words, E'\n') WITH ORDINALITY AS l(line, n)
            WHERE talk.erase_in_text(l.line, w.texts, w.names) = l.line) AS words
        FROM memory.reads AS r, LATERAL (SELECT gone, marks WHERE r.source_message_id = ANY (messages)
            UNION ALL SELECT wide, '{}' WHERE r.source_message_id = ANY (messages) IS NOT TRUE AND r.received_at >= since) AS w(texts, names)
        WHERE r.agent_id = agent AND r.holder = person AND r.via = 'inner'
    ), emptied AS (
        DELETE FROM memory.reads AS r USING kept AS k
        WHERE r.via = 'inner' AND r.turn_id = k.turn_id AND r.inner_id = k.inner_id AND k.words IS NULL
    )
    UPDATE memory.reads AS r SET words = k.words FROM kept AS k
    WHERE r.via = 'inner' AND r.turn_id = k.turn_id AND r.inner_id = k.inner_id AND k.words <> k.before;
$$;

-- The same for the two phrases of the agent's moods. The caller holds the lock of world.bond_apply_event for each person.
CREATE FUNCTION world.erase_withheld_mood(agent text, messages bigint[], since timestamptz, gone text[], marks text[], wide text[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE world.bonds AS b
    SET mood_about = q.about, mood_expected = q.expected, revision = b.revision + 1, updated_at = now()
    FROM (SELECT o.person_id,
              CASE WHEN talk.erase_in_text(o.mood_about, w.texts, w.names) = o.mood_about THEN o.mood_about END AS about,
              CASE WHEN talk.erase_in_text(o.mood_expected, w.texts, w.names) = o.mood_expected THEN o.mood_expected END AS expected
          FROM world.bonds AS o LEFT JOIN world.bond_events AS e ON e.entry_id = o.mood_entry_id,
              LATERAL (SELECT gone, marks WHERE o.mood_message_id = ANY (messages)
                  UNION ALL SELECT wide, '{}' WHERE o.mood_message_id = ANY (messages) IS NOT TRUE AND e.created_at >= since) AS w(texts, names)
          WHERE o.agent_id = agent) AS q
    WHERE b.agent_id = agent AND b.person_id = q.person_id AND (b.mood_about, b.mood_expected) IS DISTINCT FROM (q.about, q.expected);
$$;

-- What a line copied from the person's message may keep. One cut at 240 characters may end inside a statement, before it
-- names the scope, or inside a value. A written value is less than three times as long as the value: its signs, and at
-- most two more between any two of them.
CREATE FUNCTION goals.without_withheld(line text, scopes text[], gone text[], marks text[]) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    is_cut CONSTANT boolean := char_length(line) >= 240;
    tail text;
    mark text;
    longest integer;
BEGIN
    line := memory.without_statements(line, scopes);
    IF is_cut THEN
        SELECT ltrim(s) INTO tail FROM memory.sentences(line) WITH ORDINALITY AS p(s, n) ORDER BY n DESC LIMIT 1;
        SELECT m INTO mark FROM unnest(gone, marks) AS w(g, m)
        WHERE m IS NOT NULL AND starts_with(regexp_replace(g, '\s+', ' ', 'g'), tail) LIMIT 1;
        IF mark IS NOT NULL THEN
            line := left(line, -char_length(tail)) || mark;
        END IF;
    END IF;
    line := talk.erase_in_text(line, gone, marks);
    IF is_cut AND line !~ '\]\s*$' THEN
        SELECT max(char_length(g)) INTO longest FROM unnest(gone, marks) AS w(g, m) WHERE m IS NULL;
        line := coalesce(nullif(btrim(left(line, greatest(char_length(line) - 3 * coalesce(longest, 0), 0))), ''), '[not kept]');
    END IF;
    RETURN line;
END $$;

-- The owner request ledger copies the request and the answer.
CREATE FUNCTION goals.erase_withheld_requests(turns uuid[], scopes text[], gone text[], marks text[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE goals.request_ledger AS l
    SET summary = goals.without_withheld(l.summary, scopes, gone, marks),
        answer_text = talk.erase_in_text(l.answer_text, gone, marks), result = talk.erase_in_text(l.result, gone, marks),
        next_action = talk.erase_in_text(l.next_action, gone, marks),
        blocker_reason = talk.erase_in_text(l.blocker_reason, gone, marks),
        last_failure_sig = talk.erase_in_text(l.last_failure_sig, gone, marks),
        end_note = talk.erase_in_text(l.end_note, gone, marks)
    WHERE l.turn_id = ANY (turns) OR l.answer_turn_id = ANY (turns);
    -- Why intake sent the message here, in a model's words.
    UPDATE public.intake_decisions AS d
    SET reason = talk.erase_in_text(memory.without_statements(d.reason, scopes), gone, marks),
        timeline_line = talk.erase_in_text(memory.without_statements(d.timeline_line, scopes), gone, marks)
    FROM goals.request_ledger AS l
    WHERE l.intake_decision_id = d.decision_id AND l.turn_id = ANY (turns);
$$;

-- What a record that copies the person's message may keep. The message may quote a card's question before the reply, so a
-- sentence of "words" that stands inside a withheld one goes as well.
CREATE FUNCTION talk.without_withheld(words text, scopes text[], gone text[], marks text[]) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp
RETURN talk.erase_in_text(coalesce((
    SELECT string_agg(coalesce(replace(s, own, (
        SELECT min(m) FROM unnest(gone, marks) AS w(g, m)
        WHERE m IS NOT NULL AND own ~ '[0-9A-Za-zÀ-ÖØ-öø-ÿ가-힣]' AND strpos(g, own) > 0)), s), '' ORDER BY n)
    FROM memory.sentences(memory.without_statements(words, scopes)) WITH ORDINALITY AS p(s, n),
        LATERAL ltrim(rtrim(s, E'.!?？！。 \t\r\n'), E' \t\r\n') AS own), words), gone, marks);

-- Whether a text holds nothing beside what was taken out of it.
CREATE FUNCTION memory.says_nothing(content text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp
RETURN regexp_replace(content, '\[not kept(?:: [^]]*)?\]', '', 'g') !~ '[0-9A-Za-zÀ-ÖØ-öø-ÿ가-힣]';

-- Whether the open turn of a message withholds something.
CREATE FUNCTION talk.withholds_from(message_uid text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT FROM talk.withheld AS w JOIN talk.messages AS m USING (turn_id) WHERE m.uid = withholds_from.message_uid);
$$;

-- A recorded rule version stays as the person said it (0206). Only what the open turn of its message withholds may leave it.
CREATE OR REPLACE FUNCTION memory.keep_standing_rule_version() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF (NEW.rule_id, NEW.version, NEW.kind, NEW.scope, NEW.agent_id, NEW.place_ref,
        NEW.source_uid, NEW.cites, NEW.said_at, NEW.recorded_by, NEW.filter_match, NEW.grade)
       IS DISTINCT FROM
       (OLD.rule_id, OLD.version, OLD.kind, OLD.scope, OLD.agent_id, OLD.place_ref,
        OLD.source_uid, OLD.cites, OLD.said_at, OLD.recorded_by, OLD.filter_match, OLD.grade)
       OR (OLD.forgotten_at IS NOT NULL AND OLD.forgotten_at IS DISTINCT FROM NEW.forgotten_at) THEN
        RAISE EXCEPTION 'a recorded standing rule version is immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.statement IS DISTINCT FROM OLD.statement THEN
        IF NOT talk.withholds_from(OLD.source_uid) THEN
            RAISE EXCEPTION 'a recorded standing rule version is immutable' USING ERRCODE = 'check_violation';
        END IF;
    END IF;
    -- The privileged forget path marks forgotten_at, as on talk.messages. Erase all
    -- versions together and keep only the marked row as the tombstone for this ID.
    IF OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL THEN
        PERFORM pg_advisory_xact_lock(hashtextextended(OLD.rule_id::text, 0));
        IF EXISTS (SELECT FROM memory.standing_rules WHERE rule_id = OLD.rule_id AND version > OLD.version) THEN
            RAISE EXCEPTION 'mark the latest standing rule version to forget it' USING ERRCODE = 'check_violation';
        END IF;
        DELETE FROM memory.standing_rules WHERE rule_id = OLD.rule_id AND version <> OLD.version;
        NEW.status := 'forgotten';
        NEW.statement := NULL;
        NEW.source_uid := NULL;
        NEW.cites := '{}';
        NEW.place_ref := NULL;
        NEW.scope := CASE WHEN OLD.agent_id = '*' THEN 'all' ELSE 'agent' END;
        NEW.filter_match := NULL;
        NEW.filtered_count := NULL;
        NEW.replaced_by := NULL;
        NEW.replaced_at := NULL;
    END IF;
    RETURN NEW;
END $$;

-- The corrections and rules that copy one of the messages "uids" of a turn. The rows stay. A rule in force that said nothing
-- else ends, and such a line on how to talk is forgotten: the turn wrote it before the detail was excluded. Returns the
-- rules it changed.
CREATE FUNCTION memory.erase_withheld_rules(agent text, since timestamptz, uids text[], scopes text[], gone text[], marks text[])
    RETURNS TABLE (rule_id uuid, version integer, statement text, rest text)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    fixed CONSTANT text := '^[.](?:(?:from|to|request|context|area|goal|path)|terms[.](?:person|status|source_uid|ended_at|ended_by_uid))$';
BEGIN
    -- An answer the turn asked its memory for may repeat the value, and is only a cache.
    DELETE FROM memory.ask_cache AS a WHERE a.agent_id = erase_withheld_rules.agent AND a.created_at >= since;
    UPDATE memory.corrections AS c
    SET said = talk.without_withheld(c.said, scopes, gone, marks), reason = talk.without_withheld(c.reason, scopes, gone, marks),
        detail = talk.erase_in_json(c.detail, gone, marks, fixed)
    WHERE c.message_uid = ANY (uids);
    UPDATE memory.corrections AS c SET reason = talk.without_withheld(c.reason, scopes, gone, marks)
    WHERE c.reason_uid = ANY (uids);
    UPDATE memory.style_lines AS l
    SET statement = CASE WHEN NOT nothing THEN rest END, status = CASE WHEN nothing THEN 'forgotten' ELSE l.status END,
        adopted_at = CASE WHEN NOT nothing THEN l.adopted_at END, adopted_on = CASE WHEN NOT nothing THEN l.adopted_on END,
        adopted_after_seq = CASE WHEN NOT nothing THEN l.adopted_after_seq END,
        last_evidenced_at = CASE WHEN NOT nothing THEN l.last_evidenced_at END,
        forgotten_at = CASE WHEN nothing THEN now() END, forgotten_by = CASE WHEN nothing THEN 'owner' END
    FROM (SELECT o.style_id, r.rest, memory.says_nothing(r.rest) AS nothing
          FROM memory.style_lines AS o JOIN memory.style_evidence AS e USING (style_id),
              LATERAL talk.without_withheld(o.statement, scopes, gone, marks) AS r(rest)
          WHERE e.message_uid = ANY (uids) AND o.created_at >= since AND r.rest <> o.statement) AS f
    WHERE l.style_id = f.style_id;
    FOR rule_id, version, statement, rest IN
        SELECT r.rule_id, r.version, r.statement, talk.without_withheld(r.statement, scopes, gone, marks)
        FROM memory.standing_rules AS r WHERE r.source_uid = ANY (uids)
    LOOP
        UPDATE memory.standing_rules AS r
        SET statement = erase_withheld_rules.rest, reason = talk.without_withheld(r.reason, scopes, gone, marks),
            status = CASE WHEN r.status = 'active' AND memory.says_nothing(erase_withheld_rules.rest) THEN 'ended' ELSE r.status END
        WHERE r.rule_id = erase_withheld_rules.rule_id AND r.version = erase_withheld_rules.version;
        IF erase_withheld_rules.rest <> erase_withheld_rules.statement THEN
            UPDATE memory.reads AS r SET words = erase_withheld_rules.rest
            WHERE r.rule_id = erase_withheld_rules.rule_id AND r.rule_version = erase_withheld_rules.version;
            RETURN NEXT;
        END IF;
    END LOOP;
END $$;

-- The person's reply to a card is stored as the to-do's answer, as the answer of the call that asked, often in an earlier turn,
-- and as a decision of the goal. A reply points to its card, or its turn ended the to-do with the whole message. An option
-- offered on the card is the agent's text and stays. The core ends the card first and queues the turn after it in one
-- transaction, so "since" is when that transaction began. A card reopened since then has lost its answer, also when it was
-- ended again without words, but the decision and the call keep theirs. "replies" are the person's messages of the turn,
-- each with its content and native. Returns the cards with what each offered.
CREATE FUNCTION goals.erase_withheld_answers(agent text, conversation uuid, since timestamptz, replies jsonb, scopes text[], gone text[],
        marks text[]) RETURNS TABLE (once_key text, offered text[])
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    card record;
BEGIN
    FOR card IN
        SELECT w.todo_id, w.what || ' -> ' AS asked, w.once_key, w.options || w.recommend AS offered, nullif(w.answer, '') AS answer,
            talk.without_withheld(w.answer, scopes, gone, marks) AS rest
        FROM goals.todos AS w
        WHERE w.state_at >= since AND EXISTS (
            SELECT FROM jsonb_to_recordset(replies) AS m(content text, native jsonb)
            WHERE w.todo_id::text IN (m.native #>> '{ref,id}', m.native ->> 'answers')
                OR (w.answer_source = 'this_turn' AND w.keeper = erase_withheld_answers.agent
                    OR starts_with(w.once_key, 'question:' || conversation || ':clarify:')) AND strpos(m.content, nullif(w.answer, '')) > 0)
    LOOP
        UPDATE goals.todos AS w SET answer = card.rest, note = talk.erase_in_text(w.note, gone, marks)
        WHERE w.todo_id = card.todo_id AND card.answer <> ALL (card.offered);
        -- "<question> -> <answer>", or "<question> -> <the agent's line> (the person: <answer>)".
        UPDATE goals.decisions AS d
        SET sentence = card.asked || CASE WHEN strpos(o.said, card.answer) > 0
            THEN talk.erase_in_text(replace(o.said, card.answer, card.rest), gone, marks)
            ELSE talk.without_withheld(o.said, scopes, gone, marks) END
        FROM (SELECT e.decision_id, substr(e.sentence, char_length(card.asked) + 1) AS said FROM goals.decisions AS e
              WHERE e.todo_id = card.todo_id AND e.at >= since AND starts_with(e.sentence, card.asked)) AS o
        WHERE d.decision_id = o.decision_id AND o.said <> ALL (card.offered);
        RETURN QUERY SELECT card.once_key, card.offered;
    END LOOP;
    -- A message that corrects a done goal's result opens the next goal with its words.
    UPDATE goals.goals AS g SET direction = talk.erase_in_text(g.direction, gone, marks)
    WHERE g.goal_id IN (SELECT o::uuid FROM jsonb_array_elements(replies) AS m, jsonb_array_elements_text(m #> '{native,opened}') AS o);
END $$;

-- Whether one of the messages "uids" corrects the agent's work, so that a habit may quote it.
CREATE FUNCTION memory.corrects_work(agent text, uids text[]) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT FROM memory.corrections AS c WHERE c.agent_id = agent AND c.message_uid = ANY (uids) AND c.about = 'work');
$$;

-- Takes what is withheld out of everything the turn wrote. The session's lines go whole, since an engine's stored
-- reasoning cannot be edited: the next turn opens from the message rows. While a later turn is open they stay, since its
-- engine counts on them; that turn withholds the same, so they go at its end.
CREATE FUNCTION talk.erase_withheld(turn uuid, keep_lines boolean DEFAULT false) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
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
    FROM (SELECT * FROM world.bond_persons(ended.agent_id) UNION SELECT * FROM memory.inner_note_persons(ended.agent_id) ORDER BY 1) AS p(person_id);
    PERFORM memory.erase_withheld_notes(ended.agent_id, c.holder, own, ended.created_at, gone, marks, wide)
    FROM talk.conversations AS c WHERE c.conversation_id = ended.conversation_id;
    PERFORM world.erase_withheld_mood(ended.agent_id, own, ended.created_at, gone, marks, wide);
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
END $$;

CREATE FUNCTION talk.erase_withheld_on_settle() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM talk.erase_withheld(NEW.turn_id);
    RETURN NULL;
END $$;
-- Deferred, so it sees every row the closing transaction writes. It covers a stop, a failure and crash recovery alike.
CREATE CONSTRAINT TRIGGER turns_erase_withheld AFTER UPDATE OF state ON talk.turns
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
    WHEN (OLD.state IN ('queued', 'running') AND NEW.state NOT IN ('queued', 'running'))
    EXECUTE FUNCTION talk.erase_withheld_on_settle();

-- The function of 0321, but only a message the person wrote counts. The core writes rows of its own into the turn after it:
-- a note of the open to-dos, or the text the person pasted or forwarded. The answer to a card is left out as well, because it
-- quotes the card's title, which the agent wrote.
CREATE OR REPLACE FUNCTION memory.forget_order_context(turn uuid)
    RETURNS TABLE (
        message_id bigint,
        uid text,
        conversation_id uuid,
        turn_seq bigint,
        turn_state text,
        speaker text,
        person_ref text,
        content text,
        has_own_text boolean,
        prev_msg_uid text,
        prev_msg_count integer
    )
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT m.message_id,
        m.uid,
        t.conversation_id,
        t.seq,
        t.state,
        m.speaker,
        coalesce(nullif(btrim(m.speaker_ref), ''), m.speaker),
        CASE WHEN m.native ? 'input' THEN coalesce((
            SELECT string_agg(part->>'text', E'\n\n' ORDER BY n)
            FROM jsonb_array_elements(m.native#>'{input,parts}') WITH ORDINALITY AS parts(part, n)
            WHERE part->>'type' = 'text'
        ), '') ELSE coalesce(m.content, '') END,
        (m.native -> 'input' IS NULL
            OR jsonb_path_exists(m.native, '$.input.parts[*] ? (@.type == "text")')),
        (SELECT CASE WHEN count(*) = 1 THEN min(pm.uid) END
         FROM talk.turns AS pt
         JOIN talk.messages AS pm ON pm.turn_id = pt.turn_id
         WHERE pt.conversation_id = t.conversation_id
             AND pt.agent_id = public.lina_current_agent()
             AND pt.seq = (
                 SELECT max(pt2.seq) FROM talk.turns AS pt2
                 WHERE pt2.conversation_id = t.conversation_id
                     AND pt2.agent_id = public.lina_current_agent()
                     AND pt2.seq < t.seq
             )
             AND pm.role = 'user'
             AND pm.forgotten_at IS NULL
             AND pm.message_id <> m.message_id),
        (SELECT count(*)::integer
         FROM talk.turns AS pt
         JOIN talk.messages AS pm ON pm.turn_id = pt.turn_id
         WHERE pt.conversation_id = t.conversation_id
             AND pt.agent_id = public.lina_current_agent()
             AND pt.seq = (
                 SELECT max(pt2.seq) FROM talk.turns AS pt2
                 WHERE pt2.conversation_id = t.conversation_id
                     AND pt2.agent_id = public.lina_current_agent()
                     AND pt2.seq < t.seq
             )
             AND pm.role = 'user'
             AND pm.forgotten_at IS NULL
             AND pm.message_id <> m.message_id)
    FROM talk.turns AS t
    JOIN talk.messages AS m ON m.turn_id = t.turn_id
    WHERE t.turn_id = forget_order_context.turn
        AND t.agent_id = public.lina_current_agent()
        AND m.agent_id = public.lina_current_agent()
        AND m.role = 'user'
        AND m.speaker = 'owner'
        AND NOT coalesce(m.native ? 'answers', false)
        AND m.forgotten_at IS NULL
    ORDER BY m.message_id DESC
    LIMIT 1;
END;

-- The person's current message is the only authority to add or release an exclusion, as it is to forget.
CREATE FUNCTION memory.exclude(scope text, order_message bigint, actor_person text) RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    added bigint;
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN 'unauthorized';
    END IF;
    INSERT INTO memory.exclusions (holder, scope) VALUES (public.lina_current_person(), exclude.scope)
    ON CONFLICT DO NOTHING RETURNING exclusion_id INTO added;
    PERFORM talk.withhold_open_turns();
    RETURN CASE WHEN added IS NULL THEN 'already_excluded' ELSE 'excluded' END;
END $$;

CREATE FUNCTION memory.release_exclusion(scope text, order_message bigint, actor_person text) RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN 'unauthorized';
    END IF;
    UPDATE memory.exclusions AS e SET released_at = now()
    WHERE e.holder = public.lina_current_person() AND e.released_at IS NULL
        AND memory.fold(e.scope) = memory.fold(release_exclusion.scope);
    IF NOT FOUND THEN
        RETURN 'missing';
    END IF;
    PERFORM talk.keep_from(order_message, release_exclusion.scope);
    RETURN 'released';
END $$;

-- What the releasing message itself states may be kept. Earlier messages of the turn stay withheld.
CREATE FUNCTION talk.keep_from(message bigint, scope text) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    DELETE FROM talk.withheld AS w USING talk.messages AS m
    WHERE m.message_id = keep_from.message AND w.turn_id = m.turn_id
        AND memory.fold(w.scope) = memory.fold(keep_from.scope)
        AND w.value IN (SELECT s.value FROM memory.stated(m.content, w.scope) AS s)
        AND NOT EXISTS (SELECT FROM talk.messages AS o, memory.stated(o.content, w.scope) AS s
                        WHERE o.turn_id = m.turn_id AND o.role = 'user' AND o.message_id <> m.message_id
                            AND s.value = w.value);
$$;

-- No agent writes a line that states an excluded detail, whichever source it comes from. The owner's own Brain files are
-- theirs to edit and go through memory.index.
CREATE OR REPLACE FUNCTION memory.add_line(
    page text,
    who text,
    at date,
    text text,
    sources bigint[],
    spans bigint[] DEFAULT '{}'::bigint[],
    use_state text DEFAULT 'used'::text,
    subject_key text DEFAULT NULL
)
 RETURNS bigint
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    written record;
    folded text := memory.fold(add_line.text);
BEGIN
    IF memory.states_excluded(add_line.text) THEN
        RETURN NULL;
    END IF;
    IF cardinality(add_line.sources) > 0 AND public.lina_current_person() IS NOT NULL THEN
        PERFORM memory.check_sources(add_line.sources);
        IF EXISTS (
            SELECT 1 FROM memory.forgotten AS f
            WHERE f.kind = 'line' AND f.source_message_id = ANY(add_line.sources)
                AND f.content_sha256 = encode(sha256(convert_to(folded, 'UTF8')), 'hex')) THEN
            RETURN NULL;
        END IF;
        -- An old message is one the closed line cites, or one sent no later than the message that corrected it. A
        -- message that took part in the correction itself can also say that the fact holds again.
        IF EXISTS (
            SELECT 1 FROM memory.lines AS l
            JOIN memory.line_events AS e ON e.line_id = l.line_id AND e.kind = l.state
            CROSS JOIN talk.message_times(add_line.sources) AS m
            WHERE l.state IN ('replaced', 'ended')
                AND l.agent_id IN ('*', public.lina_current_agent())
                AND l.holder = public.lina_current_person()
                AND (l.page_slug = add_line.page
                     OR (add_line.page IS NULL AND l.page_slug IS NULL AND l.who = add_line.who))
                AND memory.fold(l.text) = folded
                AND (EXISTS (SELECT 1 FROM memory.line_sources AS s
                             WHERE s.line_id = l.line_id AND s.message_id = m.message_id)
                     OR (m.message_id <> ALL(e.sources)
                         AND m.sent_at <= (SELECT min(k.sent_at) FROM talk.message_times(e.sources) AS k)))) THEN
            RETURN NULL;
        END IF;
    END IF;
    SELECT * INTO written
    FROM memory.write_line(add_line.page, add_line.who, add_line.at, add_line.text, add_line.sources, NULL,
                           add_line.spans, add_line.use_state, NULL, NULL, add_line.subject_key);
    IF written.outcome = 'similar' THEN
        SELECT * INTO written
        FROM memory.write_line(add_line.page, add_line.who, add_line.at, add_line.text, add_line.sources, NULL,
                               add_line.spans, add_line.use_state, NULL, written.line_id, add_line.subject_key);
    END IF;
    RETURN CASE WHEN written.outcome = 'added' THEN written.line_id END;
END $function$;

CREATE OR REPLACE FUNCTION channels.add_line(
    page text,
    who text,
    at date,
    text text,
    source bigint,
    subject_key text DEFAULT NULL
)
 RETURNS bigint
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    written record;
BEGIN
    IF memory.states_excluded(add_line.text) THEN
        RETURN NULL;
    END IF;
    SELECT * INTO written
    FROM memory.write_line(add_line.page, add_line.who, add_line.at, add_line.text,
                           '{}', add_line.source, '{}', 'used', NULL, NULL, add_line.subject_key);
    IF written.outcome = 'similar' THEN
        SELECT * INTO written
        FROM memory.write_line(add_line.page, add_line.who, add_line.at, add_line.text,
                               '{}', add_line.source, '{}', 'used', NULL, written.line_id,
                               add_line.subject_key);
    END IF;
    RETURN CASE WHEN written.outcome = 'added' THEN written.line_id END;
END $function$;

CREATE OR REPLACE FUNCTION memory.remember_line(page text, at date, text text, source bigint, replaces bigint,
        keeps bigint, subject_key text DEFAULT NULL::text)
    RETURNS TABLE (outcome text, line_id bigint)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
BEGIN
    IF memory.states_excluded(remember_line.text) THEN
        RETURN QUERY SELECT 'excluded'::text, NULL::bigint;
        RETURN;
    END IF;
    RETURN QUERY SELECT w.outcome, w.line_id
    FROM memory.write_line(remember_line.page, NULL, remember_line.at, remember_line.text,
                           ARRAY[remember_line.source], NULL, '{}', 'used', remember_line.replaces,
                           remember_line.keeps, remember_line.subject_key) AS w;
END $$;

-- The core calls these fourteen, as the app's role, so each runs with its owner's rights. The others run only inside them, a
-- trigger or a line writer, and check no caller.
REVOKE ALL ON FUNCTION memory.statements(text, text), memory.stated(text, text), memory.exclude(text, bigint, text),
    memory.release_exclusion(text, bigint, text), talk.withhold_named(uuid, text, text[]), talk.withheld_values(uuid),
    talk.withheld_turns(), talk.has_ended(uuid), talk.withhold_own(uuid, boolean), talk.withhold_at_start(), talk.withhold_later(uuid), talk.finish_withheld(uuid), talk.withholds(uuid, text), memory.without_excluded(text, text),
    memory.is_short(text), memory.sentences(text), memory.scope_pattern(text, text), memory.only_asks(text, text),
    memory.stated_phrases(text, text[]), memory.stated_word(text, text[]), memory.going_on(text, boolean), memory.item_pattern(), memory.signs(text), memory.when_pattern(text), memory.writes(text, text), memory.value_pattern(text),
    memory.excluded_values(text, text), memory.states_excluded(text), memory.without_statements(text, text[]),
    memory.erase_withheld_sources(bigint[], text[]), memory.erase_withheld_notes(text, text, bigint[], timestamptz, text[], text[], text[]),
    world.erase_withheld_mood(text, bigint[], timestamptz, text[], text[], text[]), memory.corrects_work(text, text[]), goals.without_withheld(text, text[], text[], text[]),
    goals.erase_withheld_requests(uuid[], text[], text[], text[]), talk.erase_in_json(jsonb, text[], text[], text, text),
    talk.erase_places(text, text[], text[], jsonb), talk.erase_in_digest(text, jsonb, text[], text[]), talk.erase_in_text(text, text[], text[]), talk.withhold_on_message(), talk.withhold_open_turns(),
    talk.erase_withheld(uuid, boolean), talk.later_without(uuid), talk.withhold_again(uuid[]), talk.withhold_earlier(uuid[]), talk.erase_withheld_on_settle(), talk.keep_from(bigint, text),
    talk.without_withheld(text, text[], text[], text[]), memory.says_nothing(text), talk.withholds_from(text),
    memory.erase_withheld_rules(text, timestamptz, text[], text[], text[], text[]),
    goals.erase_withheld_answers(text, uuid, timestamptz, jsonb, text[], text[], text[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.statements(text, text), memory.stated(text, text), memory.exclude(text, bigint, text),
    memory.release_exclusion(text, bigint, text), talk.withhold_named(uuid, text, text[]), talk.withheld_values(uuid),
    talk.withheld_turns(), talk.has_ended(uuid), talk.withhold_own(uuid, boolean), talk.withhold_at_start(), talk.withhold_later(uuid), talk.finish_withheld(uuid), talk.withholds(uuid, text), memory.without_excluded(text, text) TO lina_app;
