-- What the person asked LINA not to keep from now on (lina#2323).
-- memory.exclusions holds the scope alone ("studio room number"), for every agent, until the person releases it.
-- What a message says of it is lost on three levels, the reach of a talk.withheld row:
--   statement  the whole sentence that names the scope goes from the person's message and from text copied from it;
--   turn       what looks like the value, dates and times among it, goes from the other rows of the turn;
--   wide       what the agent named, and long numbers and codes, go from everything the turn read or caused as well.
-- talk.withheld lives only while the turn is open. When that turn ends, in whatever way, the same transaction takes
-- these texts out of the turn's rows and drops them, so no reader after the turn can find them.
-- Adds tables and functions and rewrites no existing row.
-- Rollback:
--   DROP TRIGGER turns_erase_withheld ON talk.turns; DROP TRIGGER messages_withhold ON talk.messages;
--   DROP FUNCTION talk.erase_withheld_on_settle(), talk.withhold_on_message(), talk.erase_withheld(uuid),
--       talk.withhold_open_turns(), talk.keep_from(bigint, text), talk.withhold_named(uuid, text, text[]), talk.withholds(uuid, text),
--       talk.withheld_values(uuid), talk.withheld_at_start(), talk.erase_in_text(text, text[], text[]), talk.erase_in_json(jsonb, text[], text[]),
--       goals.erase_withheld_requests(uuid[], text[], text[], text[]), goals.without_withheld(text, text[], text[], text[]),
--       memory.erase_withheld_sources(bigint[], text[]), memory.exclude(text, bigint, text),
--       memory.release_exclusion(text, bigint, text), memory.states_excluded(text), memory.without_excluded(text, text),
--       memory.without_statements(text, text[]), memory.excluded_values(text, text), memory.stated(text, text),
--       memory.stated_phrases(text, text), memory.statements(text, text), memory.only_asks(text, text),
--       memory.scope_pattern(text, text), memory.sentences(text), memory.writes(text, text), memory.value_pattern(text),
--       memory.when_pattern(), memory.is_short(text);
--   recreate memory.add_line, memory.add_channel_line and memory.remember_line without the exclusion check;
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

-- A year, a date or a time in its usual forms, or a span of them. These stand on too many pages and reminders to be a
-- value there. WHEN in core/src/memory/exclusion.rs is the same pattern.
CREATE FUNCTION memory.when_pattern() RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT '(?:' || one || ')(?:[T~–-](?:' || one || '))*'
    FROM (SELECT '(?:0?[1-9]|1[0-2])' AS month, '(?:0?[1-9]|[12][0-9]|3[01])' AS day, '(?:19|20)[0-9]{2}' AS year) AS p,
        LATERAL (SELECT year || '(?:[/-]' || month || '(?:[/-]' || day || ')?|[.] ?' || month || '[.] ?' || day || '[.]?)?'
            || '|(?:' || month || '[./-]' || day || '|' || day || '[./-]' || month || ')(?:[./-](?:' || year || '|[0-9]{2}))?'
            || '|(?:[01]?[0-9]|2[0-4])[:.][0-5][0-9](?::[0-5][0-9](?:[.][0-9]+)?)?(?:[AaPp][Mm]|Z|[+-][0-9]{2}:[0-9]{2})?' AS one) AS o;
$$;

-- A pattern for the places a text writes "value", never inside a longer word or number. A number is also found with other
-- separators, 1207 as 12-07, but not across the ", " of a list. A date or time counts only as it stands. In a value
-- without a digit a capital letter counts as written: "US" is not "us". In JSON a line break before it is written as "\n".
-- as_written in core/src/memory/exclusion.rs is the same pattern.
CREATE FUNCTION memory.value_pattern(value text) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE WHEN value ~ '[0-9]' THEN '(?i)' ELSE '' END
        || '(?:(?<![0-9A-Za-z' || CASE WHEN value ~ '^[가-힣]' THEN '가-힣' ELSE '' END || '])'
        || CASE WHEN is_when THEN '(?<![0-9][./:~–-])' ELSE '' END || '|(?<=\\[nrt]))(?:' || string_agg(CASE
            WHEN c = ' ' THEN '\s+'
            WHEN c ~ '[a-z]' THEN '[' || c || upper(c) || ']'
            WHEN c ~ '[!-/:-@[-`{-~]' THEN '\' || c
            ELSE c END, '' ORDER BY n)
        || CASE WHEN value ~ '[0-9]' AND NOT is_when
            THEN '|' || string_agg(c, '(?:[ ./-]|\) )?' ORDER BY n) FILTER (WHERE c ~ '[0-9A-Za-z가-힣]') ELSE '' END
        || ')(?![0-9A-Za-z])' || CASE WHEN is_when THEN '(?![./:~–-][0-9])' ELSE '' END
    FROM regexp_split_to_table(regexp_replace(btrim(value), '\s+', ' ', 'g'), '') WITH ORDINALITY AS s(c, n),
        LATERAL (SELECT value ~ ('^' || memory.when_pattern() || '$') AS is_when) AS w
    GROUP BY is_when;
$$;

-- Whether "body" writes "value". A very long value, such as a key, is looked for as it stands: a pattern made from it can
-- be more than PostgreSQL compiles, and the person's message would not be stored.
CREATE FUNCTION memory.writes(body text, value text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp
RETURN CASE WHEN char_length(value) > 200 THEN strpos(body, value) > 0 ELSE body ~ memory.value_pattern(value) END;

-- The sentences of a text with every sign of it, in order. A full stop ends none after an initial, a short capitalized
-- word such as "Dr." or "St.", inside "..." or inside a date such as "1990. 5. 3.". A line break ends one only after a
-- sentence mark, at an empty line or before a list item, since an address runs over several lines. Two sentences taken
-- for one lose too much; one cut in two would leave a value behind.
CREATE FUNCTION memory.sentences(content text) RETURNS SETOF text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    WITH pieces AS (
        SELECT s, n, right(s, 40) AS close, lag(right(s, 1)) OVER (ORDER BY n) AS before, lead(s) OVER (ORDER BY n) AS next
        FROM regexp_split_to_table(content, '(?<=[.!?？！。\n])') WITH ORDINALITY AS p(s, n)
    ), ends AS (
        SELECT s, n, CASE right(s, 1)
            WHEN E'\n' THEN s ~ '^\s*$' AND before = E'\n' OR s ~ '^["”’'')]+\s*$' OR next ~ '^\s*(?:[*•-]|[0-9]+[.)])\s'
            WHEN '.' THEN next ~ '^\s' AND close !~ '(?:^|[.\s])\.$'
                AND NOT (close ~ '[0-9]\.$' AND next ~ '^\s+[0-9]')
                AND close !~ '(?<![0-9A-Za-z가-힣])(?:[A-Za-z]|[A-Z][a-z]{1,2}|Capt|Cmdr|Supt|Prof|Blvd|Dept|Bldg|capt|lt|sgt|st|apt|rd|ave|dr|mrs?|ms)\.$'
                AND NOT (close ~ '\yno\.$' AND next ~ '^\s+[0-9#]')
            WHEN '!' THEN next ~ '^\s'
            WHEN '?' THEN next ~ '^\s'
            ELSE true END AS is_end
        FROM pieces
    ), numbered AS (
        SELECT s, n, count(*) FILTER (WHERE is_end) OVER (ORDER BY n ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS sentence
        FROM ends
    )
    SELECT string_agg(s, '' ORDER BY n) FROM numbered GROUP BY sentence ORDER BY sentence;
$$;

-- A pattern for "word" of the scope, or for any of its words, in a folded text. Korean writes compounds closed as well as
-- open, 방번호 and 방 번호, and hangs particles on them. Other syllables make another word: 나이 is not in 나이키 or 하나이고.
CREATE FUNCTION memory.scope_pattern(scope text, word text DEFAULT NULL) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT '(?<![0-9a-z가-힣])(?:우리|저희|내|제)?(?:' || words || ')*'
        || coalesce(regexp_replace(memory.fold(word), '([!-/:-@[-`{-~])', '\\\1', 'g'), '(?:' || words || ')') || '(?:' || words || ')*'
        || CASE WHEN coalesce(word, scope) ~ '[가-힣]' THEN '(?:님|들)?(?:'
            || '(?:은|는|이|가|을|를|의|도|만|요|에|으?로|와|과|이?랑|하고|께|에게|한테|에서|부터|까지|마다|보다|처럼|이?나|이?라도|밖에|조차)(?:은|는|도|만|의|이|가|요)?'
            || '|이?(?:야|고|며|다|지|죠|네|라|란|라고|라는|라서|니까|지만|거든|잖아|셔|세요|십니다)요?|이?에요|이?예요|입니다|인데요?|인지|인가요?|일까요?|임'
            || '|(?:이었|였)(?:어|지|죠|고|다|는데|더라|나)요?)?'
            ELSE '(?:[''’]s|[가-힣]*)' END || '(?![0-9a-z가-힣])'
    FROM (SELECT string_agg(regexp_replace(w, '([!-/:-@[-`{-~])', '\\\1', 'g'), '|' ORDER BY char_length(w) DESC) AS words
          FROM regexp_split_to_table(memory.fold(scope), '\s+') AS w) AS s;
$$;

-- Whether a sentence only asks for the detail: a question whose other words are all in one list of question and function
-- words. A name, a clause after a comma or any other word may be the value or lead to it.
CREATE FUNCTION memory.only_asks(sentence text, scope text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT sentence ~ '[?？]["”’'')\s]*$' AND body !~ '[^A-Za-z가-힣''’\s]' AND NOT EXISTS (
        SELECT FROM regexp_split_to_table(btrim(body), '\s+') WITH ORDINALITY AS t(word, n)
        WHERE word !~ ('(?i)^' || memory.scope_pattern(scope) || '$')
            -- "Will" and "Mark" inside a sentence are names.
            AND NOT ((n = 1 OR word = lower(word) OR word ~ '^I\y') AND lower(replace(word, '’', '''')) = ANY (
                '{what,what''s,whats,which,who,who''s,whose,where,where''s,when,when''s,why,how,is,was,are,were,do,does,did,don''t,not
                ,can,could,would,should,you,i,me,my,our,us,we,the,a,an,of,to,for,it,this,that,and,or,again,please,now,still,name,called
                ,tell,remind,remember,recall,know,have,find,get,see,show,give,keep,kept,forget,forgot
                ,내,제,나의,저의,우리,저희,그,좀,혹시,지금,이제,다시,이름,이름이,이름은,뭐,뭐야,뭐지,뭐죠,뭐였지,뭐였죠,뭐였어,뭐였더라,뭐예요,뭐에요,뭔가요,뭔지
                ,무엇,무엇인가요,무엇이었지,몇,몇이야,몇이지,몇이었지,몇이에요,누구,누구야,누구지,누구였지,누구였더라,누구예요,어디,어디야,어디지,어디였지,어디예요
                ,언제,언제야,언제지,언제였지,언제예요,얼마,얼마야,얼마지,얼마였지,어떻게,왜,안,돼,되지,알아,알아요,알고,있어,있어요,알려,알려줘,줘,줄래,줘요,주세요
                ,기억,기억해,기억나,기억하고,했어,했지}'::text[])))
    FROM regexp_replace(sentence, '[?？]["”’'')\s]*$', '') AS body;
$$;

-- The parts of a text that state the scope: each sentence that names it, with the sentences after it that only go on
-- ("not QZ1100. It is QZ4471."). A sentence that names it and tells no value takes the next one along, whatever that says
-- ("My number changed. The new one is ..."). A sentence that only asks states nothing, unless the next one answers it.
-- Text cleaned before states nothing either.
CREATE FUNCTION memory.statements(content text, scope text) RETURNS SETOF text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    named CONSTANT text[] := ARRAY(SELECT memory.scope_pattern(scope, w) FROM regexp_split_to_table(scope, '\s+') AS w);
    item CONSTANT text := '^\s*(?:[*•-]|[0-9]+[.)])\s';
    sentence text;
    uncleaned text;
    names boolean;
    tells boolean;
    part text;
    states boolean := false;
    -- No value was told so far.
    is_open boolean;
    in_list boolean;
BEGIN
    IF NOT (SELECT bool_and(memory.fold(content) ~ p) FROM unnest(named) AS p) THEN
        RETURN;
    END IF;
    FOR sentence IN SELECT s FROM memory.sentences(content) AS s UNION ALL SELECT NULL LOOP
        uncleaned := regexp_replace(sentence, '\[not kept[^]]*\]', '', 'g');
        names := (SELECT bool_and(memory.fold(uncleaned) ~ p) FROM unnest(named) AS p)
            AND (uncleaned = sentence OR EXISTS (
                SELECT FROM regexp_matches(uncleaned, '[0-9A-Za-z-]*[0-9][0-9A-Za-z-]*', 'g') AS d WHERE NOT memory.is_short(d[1])));
        IF part IS NOT NULL AND NOT names THEN
            tells := is_open AND (sentence ~ '[0-9]'
                OR EXISTS (SELECT FROM memory.stated_phrases(scope || ' is 는 ' || sentence, scope)));
            IF sentence ~ '^\s*$' OR in_list AND sentence ~ item OR is_open AND (states OR tells)
                OR sentence ~* ('^\s*(?:(?:no|sorry|actually|now|and|아니|아)[,\s]+)?'
                    || '(?:(?:it is|it[''’]s|that is|that[''’]s)\y|그건|그게|이건)') THEN
                in_list := in_list OR is_open AND sentence ~ item AND part !~ item;
                is_open := is_open AND (sentence ~ '^\s*$'
                    OR NOT tells AND sentence ~* '^\s*(?:(?:no|sorry|actually|now|and|아니|아)[,\s]+)?(?:(?:it|that)\y|그건|그게|이건)');
                part := part || sentence;
                states := states OR sentence !~ '^\s*$';
                CONTINUE;
            END IF;
        END IF;
        IF states THEN
            RETURN NEXT regexp_replace(part, '^\s+|[.!?？！。\s]+$', '', 'g');
        END IF;
        part := NULL;
        states := false;
        IF names THEN
            part := sentence;
            states := NOT memory.only_asks(sentence, scope);
            is_open := sentence !~ '[0-9]' AND NOT EXISTS (SELECT FROM memory.stated_phrases(sentence, scope));
            in_list := false;
        END IF;
    END LOOP;
END $$;

-- The words of a statement that look like the value and hold no long number: capitalized words after "is", ":", "=", "changed to"
-- or the scope and a comma, or before "is my ...", a Korean phrase that an ending such as 이야 closes, and Korean lines after ":".
CREATE FUNCTION memory.stated_phrases(statement text, scope text) RETURNS SETOF text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    named_from integer;
    named_to integer;
    before text;
    rest text;
    english text;
    phrase text;
    -- Words that are capitalized or stand before 은/는/이/가 without being anyone's or anything's name.
    plain CONSTANT text := 'What|Which|Who|Whose|Whom|Where|When|Why|How|I|Me|My|Mine|You|Your|We|Us|Our|He|Him|His|She|Her|They|Them|Their|It|Its|This|That|These|Those|There|Here'
        || '|Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday|Mon|Tue|Tues|Wed|Thu|Thurs|Fri|Sat|Sun|Today|Tomorrow|Yesterday|AM|PM'
        || '|The|An?|And|But|Or|So|If|Is|Was|Are|Do|Don[''’]t|Does|Did|Can|Could|Would|Should|Not|No|Yes|Ok|Okay|Please|Remember|Remind|Note|Also|Now|Actually'
        || '|Dr|Mr|Mrs|Ms|Prof|Capt|Cmdr|Supt|Lt|Sgt|Col|Maj|Gen|Rev';
    months CONSTANT text := '^(?:January|February|March|April|May|June|July|August|September|October|November|December)$';
    korean_plain CONSTANT text := '^(?:지금은|지금|이제는|이제|오늘|내일|어제|[월화수목금토일]요일|무엇|무슨|누구|어디|언제|얼마|어느|어떤|어떻게|우리|저희|너희|당신|본인|자기|이것|그것|저것|이거|그거|저거|여기|거기|저기|이건|그건|저건|이게|그게|저게)$';
    word CONSTANT text := '(?:[A-ZÀ-ÖØ-Þ][0-9A-Za-zÀ-ÖØ-öø-ÿ''’&-]*|[0-9]+[0-9A-Za-z-]*)';
    copula CONSTANT text := '(?:이야|이에요|이예요|예요|입니다|이셔|이세요|이십니다|이고|이며|이지만|인데|이니까|이다|이었어|였어|야|고|며|지만|니까|(?:으)?로\s+(?:바뀌|바꾸|변경|옮)[가-힣]*)(?=[\s,.!?]|$)';
BEGIN
    statement := normalize(statement, NFC);
    SELECT min(at), max(at) INTO named_from, named_to
    FROM regexp_split_to_table(scope, '\s+') AS w, regexp_instr(memory.fold(statement), memory.scope_pattern(scope, w)) AS at;
    before := left(statement, named_from - 1);
    rest := substr(statement, named_to);

    english := coalesce(substr(rest, nullif(regexp_instr(rest, '^[^\s,]*,|\y(?:is|was|are|were|(?:it|that)[''’]s|(?:changed|moved) to)\y|[=:]', 1, 1, 1, 'i'), 0)), '');
    -- Without a link after the scope only the clause before "is my <scope>" can be the value.
    IF before ~* '\s(?:is|was|are|were)\s+(?:(?:my|our|the|his|her|their|your)\s+)?$' THEN
        english := english || ', ' || coalesce(substring(
            regexp_replace(before, '\s(?:is|was|are|were)\s+(?:(?:my|our|the|his|her|their|your)\s+)?$', '', 'i')
            FROM '((?:' || word || '\s+(?:(?:and|of|the|&)\s+)*)*' || word || ')$'), '');
    END IF;
    -- Each line of an address is a value of its own: another text may write them in one.
    english := regexp_replace(replace(english, E'\n', ','), '\y(?:' || plain || ')\y(?![''’-])\.?|[''’][stSdm]\y|[''’](?:ll|re|ve)\y', ',', 'g');
    RETURN QUERY
        SELECT r[1] FROM regexp_matches(english, '(?<![0-9A-Za-zÀ-ÖØ-öø-ÿ])(' || word || '(?:\s+' || word || ')*)', 'g') AS r
        WHERE r[1] ~ '[A-ZÀ-ÖØ-Þ][A-Za-zÀ-ÖØ-öø-ÿ]' AND r[1] !~ months AND (r[1] ~ '\s' OR r[1] !~ '[0-9]');

    FOREACH phrase IN ARRAY ARRAY[
        substring(rest FROM '^[^,]*?[은는이가]\s+(?:(?:지금은|지금|이제)\s+)?([^,]+?)' || copula),
        CASE WHEN rest ~ ('^[가-힣]*?' || copula)
            THEN substring(before FROM '([^,.!?:]+)[은는이가]\s+(?:(?:내|제|우리)\s+)?$') END
    ] || ARRAY(
        -- "집 주소: ..." links the scope to each line after it and needs no ending.
        SELECT split_part(line, ',', 1) FROM regexp_split_to_table(substring(rest FROM '^[^\s:=]*\s*[:=](.*)$'), '\n') AS line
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

-- Everything a text states of a scope, by how far it reaches.
CREATE FUNCTION memory.stated(content text, scope text) RETURNS TABLE (reach text, value text)
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    WITH said AS MATERIALIZED (
        SELECT s FROM memory.statements(content, stated.scope) AS s
    ), dated AS (
        SELECT '(?<![0-9A-Za-z])(?<![0-9][./:~–-])(?:' || memory.when_pattern() || ')(?![0-9A-Za-z])(?![./:~–-][0-9])' AS pattern
    )
    SELECT 'statement', s FROM said
    UNION
    SELECT v.reach, v.value
    FROM (
        SELECT 'turn' AS reach, btrim(t[1], '. ') AS value FROM said, dated, regexp_matches(s, '(' || pattern || ')', 'g') AS t
        UNION ALL
        SELECT 'wide', btrim(t[1], '.,:/+-')
        FROM said, dated, unnest(ARRAY[
            '((?:[0-9A-Za-z+-]|,(?=[0-9]{3}))*[0-9](?:[0-9A-Za-z:./+-]|,(?=[0-9]{3}))*)',
            -- One number written in groups, such as 010 1234 5678.
            '(?<![0-9A-Za-z])([0-9]+(?:(?:[ ./-]|\) )[0-9]+)+)(?![0-9A-Za-z])']) AS p,
            regexp_matches(regexp_replace(s, pattern, ' , ', 'g'), p, 'g') AS t
        UNION ALL
        -- A sentence that goes on tells what the first one named. Its first word is capitalized anyway.
        SELECT 'turn', f
        FROM said, memory.sentences(s) WITH ORDINALITY AS o(own, n), memory.stated_phrases(CASE WHEN n = 1 THEN own
            ELSE stated.scope || ' is 는 ' || regexp_replace(own, '^\s*[A-Z][^\s,]*\s+(?=[a-z])', '') END, stated.scope) AS f
    ) AS v
    -- A scope holds no digit.
    WHERE NOT memory.is_short(v.value) AND (v.value ~ '[0-9]' OR NOT memory.writes(stated.scope, lower(v.value)));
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

-- A text with "[not kept: <scope>]" in place of each statement of one of the scopes.
CREATE FUNCTION memory.without_statements(content text, scopes text[]) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    scope text;
    statement text;
BEGIN
    FOREACH scope IN ARRAY scopes LOOP
        FOR statement IN SELECT s FROM memory.statements(content, scope) AS s ORDER BY char_length(s) DESC LOOP
            content := replace(content, statement, '[not kept: ' || scope || ']');
        END LOOP;
    END LOOP;
    RETURN content;
END $$;

-- Takes each text of "gone" out. A statement is replaced as it stands by its entry in "marks"; a value has no entry there
-- and goes wherever it is written, as "[not kept]".
CREATE FUNCTION talk.erase_in_json(doc jsonb, gone text[], marks text[]) RETURNS jsonb
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    CASE jsonb_typeof(doc)
        WHEN 'object' THEN
            RETURN (SELECT coalesce(jsonb_object_agg(
                    -- A field's name, such as "name", is no value.
                    CASE WHEN key ~ '^[a-z_]*$' THEN key ELSE talk.erase_in_text(key, gone, marks) END, CASE
                    WHEN key IN ('id', 'uid', 'ref', 'reply_to', 'retry_of') THEN value
                    ELSE talk.erase_in_json(value, gone, marks) END), '{}')
                FROM jsonb_each(doc));
        WHEN 'array' THEN
            RETURN (SELECT coalesce(jsonb_agg(talk.erase_in_json(value, gone, marks) ORDER BY n), '[]')
                FROM jsonb_array_elements(doc) WITH ORDINALITY AS a(value, n));
        WHEN 'string' THEN
            RETURN to_jsonb(talk.erase_in_text(doc #>> '{}', gone, marks));
        WHEN 'number' THEN
            RETURN CASE WHEN doc #>> '{}' = ANY (gone) THEN to_jsonb('[not kept]'::text) ELSE doc END;
        ELSE
            RETURN doc;
    END CASE;
END $$;

CREATE FUNCTION talk.erase_in_text(body text, gone text[], marks text[]) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    doc jsonb;
    erased jsonb;
BEGIN
    -- A tool's arguments and results are JSON kept as text, and stay JSON.
    IF body ~ '^\s*[\[{]' THEN
        doc := talk.try_jsonb(body);
        IF doc IS NOT NULL THEN
            erased := talk.erase_in_json(doc, gone, marks);
            RETURN CASE WHEN erased = doc THEN body ELSE erased::text END;
        END IF;
    END IF;
    FOR n IN 1 .. cardinality(gone) LOOP
        body := CASE WHEN marks[n] IS NULL AND char_length(gone[n]) <= 200
                THEN regexp_replace(body, memory.value_pattern(gone[n]), '[not kept]', 'g')
            ELSE replace(body, gone[n], coalesce(marks[n], '[not kept]')) END;
    END LOOP;
    RETURN body;
END $$;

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

-- The words of the person's message that the agent names as the value. A short one goes with its sentence alone, and one
-- word in small letters, such as "iron", with its sentence and from the turn: elsewhere it is an ordinary word.
CREATE FUNCTION talk.withhold_named(turn uuid, scope text, named text[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO talk.withheld (turn_id, scope, reach, value)
    SELECT t.turn_id, withhold_named.scope, r, CASE r WHEN 'statement' THEN regexp_replace(s, '^\s+|[.!?？！。\s]+$', '', 'g') ELSE v END
    FROM talk.turns AS t JOIN talk.messages AS m USING (turn_id), unnest(named) AS v, memory.sentences(m.content) AS s,
        unnest(CASE WHEN memory.is_short(v) THEN '{statement}'
            WHEN v = lower(v) AND v !~ '[0-9가-힣\s]' THEN '{statement,turn}' ELSE '{wide}' END::text[]) AS r
    WHERE t.turn_id = withhold_named.turn AND t.state = 'running' AND t.agent_id = public.lina_current_agent()
        AND m.role = 'user' AND NOT memory.writes(withhold_named.scope, lower(v))
        AND memory.writes(CASE r WHEN 'statement' THEN s ELSE m.content END, v)
    ON CONFLICT DO NOTHING;
$$;

CREATE FUNCTION talk.withheld_values(turn uuid) RETURNS TABLE (scope text, reach text, value text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT w.scope, w.reach, w.value FROM talk.withheld AS w JOIN talk.turns AS t USING (turn_id)
    WHERE w.turn_id = withheld_values.turn AND t.agent_id = public.lina_current_agent();
$$;

-- What the turns still open withhold from everything they wrote. A core that starts reads it before talk.recover_turns, which
-- erases the values, and removes the files those turns saved.
CREATE FUNCTION talk.withheld_at_start() RETURNS TABLE (conversation uuid, since timestamptz, gone text[])
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT t.conversation_id, t.created_at, array_agg(DISTINCT w.value)
    FROM talk.withheld AS w JOIN talk.turns AS t USING (turn_id)
    WHERE w.reach = 'wide' AND t.state IN ('queued', 'running')
    GROUP BY t.turn_id;
$$;

-- Whether a text the open turn would write outside itself holds what it withholds there.
CREATE FUNCTION talk.withholds(turn uuid, content text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT FROM talk.withheld_values(withholds.turn) AS w WHERE w.reach = 'wide' AND memory.writes(content, w.value));
$$;

-- A page read during the turn that quotes the value goes whole: its passages are offsets into the text.
CREATE FUNCTION memory.erase_withheld_sources(messages bigint[], wide text[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    DELETE FROM memory.sources AS s
    WHERE s.message_id = ANY (messages)
        AND EXISTS (SELECT FROM unnest(wide) AS w WHERE memory.writes(concat_ws(' ', s.origin, s.body), w));
    -- A search or open under way reads again instead of delivering what it already fetched.
    INSERT INTO memory.shared_forget_marks DEFAULT VALUES;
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

-- Takes what is withheld out of everything the turn wrote. The session's lines go whole, since an engine's stored
-- reasoning cannot be edited: the next turn opens from the message rows.
CREATE FUNCTION talk.erase_withheld(turn uuid) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    scopes text[];
    gone text[];
    marks text[];
    wide text[];
    ended talk.turns;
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

    PERFORM memory.erase_withheld_sources(
        ARRAY(SELECT m.message_id FROM talk.messages AS m WHERE m.turn_id = ended.turn_id), wide);
    UPDATE talk.message_parts AS p SET content = talk.erase_in_text(p.content, gone, marks)
    FROM talk.messages AS m WHERE m.message_id = p.message_id AND m.turn_id = ended.turn_id;
    UPDATE talk.messages AS m
    SET content = e.content,
        content_sha256 = encode(sha256(convert_to(e.content, 'UTF8')), 'hex'),
        tool_calls = talk.erase_in_json(m.tool_calls, gone, marks),
        native = talk.erase_in_json(m.native, gone, marks)
    FROM (SELECT o.message_id, talk.erase_in_text(coalesce(o.content, ''), gone, marks) AS content
          FROM talk.messages AS o WHERE o.turn_id = ended.turn_id AND o.forgotten_at IS NULL) AS e
    WHERE m.message_id = e.message_id
        AND (m.content, m.tool_calls, m.native) IS DISTINCT FROM
            (e.content, talk.erase_in_json(m.tool_calls, gone, marks), talk.erase_in_json(m.native, gone, marks));
    DELETE FROM talk.session_lines AS l WHERE l.conversation_id = ended.conversation_id;
    UPDATE talk.conversations AS c SET stale = true WHERE c.conversation_id = ended.conversation_id;

    UPDATE talk.turns AS t SET error = talk.erase_in_text(t.error, gone, marks)
    WHERE t.turn_id = ended.turn_id AND t.error IS NOT NULL;
    UPDATE talk.tool_calls AS c
    SET question = talk.erase_in_json(c.question, gone, marks), answer = talk.erase_in_text(c.answer, gone, marks)
    WHERE c.turn_id = ended.turn_id AND (c.question IS NOT NULL OR c.answer IS NOT NULL);
    UPDATE talk.calculations AS c
    SET inputs = talk.erase_in_json(c.inputs, gone, marks), value = talk.erase_in_text(c.value, gone, marks)
    WHERE c.turn_id = ended.turn_id;
    UPDATE talk.figure_checks AS f
    SET figure = talk.erase_in_text(f.figure, gone, marks), link = talk.erase_in_text(f.link, gone, marks),
        resolved_link = talk.erase_in_text(f.resolved_link, gone, marks),
        answer_value = talk.erase_in_text(f.answer_value, gone, marks),
        source_value = talk.erase_in_text(f.source_value, gone, marks), reason = talk.erase_in_text(f.reason, gone, marks)
    WHERE f.turn_id = ended.turn_id;
    UPDATE talk.notices AS n
    SET data = talk.erase_in_json(n.data, wide, '{}'), sentence = talk.erase_in_text(n.sentence, wide, '{}')
    WHERE n.agent = ended.agent_id AND n.at >= ended.created_at AND cardinality(wide) > 0;
    -- The request of a message that joined the running turn is filed under that message's own id.
    PERFORM goals.erase_withheld_requests(ended.turn_id || ARRAY(
        SELECT substring(m.uid FROM ':([0-9a-f]{32})$')::uuid FROM talk.messages AS m
        WHERE m.turn_id = ended.turn_id AND m.role = 'user' AND m.uid ~ ':[0-9a-f]{32}$'), scopes, gone, marks);
    -- A detached job started with the value may still answer with it, and nothing is left to know the value by.
    UPDATE talk.background_jobs AS j
    SET state = CASE WHEN j.state IN ('running', 'observed', 'queued') THEN 'stale' ELSE j.state END,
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
CREATE OR REPLACE FUNCTION memory.add_line(page text, who text, at date, text text, sources bigint[],
        spans bigint[] DEFAULT '{}'::bigint[], use_state text DEFAULT 'used'::text, subject_key text DEFAULT NULL::text)
    RETURNS bigint LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    written record;
BEGIN
    IF memory.states_excluded(add_line.text) THEN
        RETURN NULL;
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
END $$;

CREATE OR REPLACE FUNCTION memory.add_channel_line(page text, who text, at date, text text, source bigint,
        subject_key text DEFAULT NULL::text)
    RETURNS bigint LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    written record;
BEGIN
    IF memory.states_excluded(add_channel_line.text) THEN
        RETURN NULL;
    END IF;
    SELECT * INTO written
    FROM memory.write_line(add_channel_line.page, add_channel_line.who, add_channel_line.at, add_channel_line.text,
                           '{}', add_channel_line.source, '{}', 'used', NULL, NULL, add_channel_line.subject_key);
    IF written.outcome = 'similar' THEN
        SELECT * INTO written
        FROM memory.write_line(add_channel_line.page, add_channel_line.who, add_channel_line.at, add_channel_line.text,
                               '{}', add_channel_line.source, '{}', 'used', NULL, written.line_id,
                               add_channel_line.subject_key);
    END IF;
    RETURN CASE WHEN written.outcome = 'added' THEN written.line_id END;
END $$;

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

-- The core calls these nine. The others run only inside them, a trigger or a line writer, and check no caller.
REVOKE ALL ON FUNCTION memory.statements(text, text), memory.stated(text, text), memory.exclude(text, bigint, text),
    memory.release_exclusion(text, bigint, text), talk.withhold_named(uuid, text, text[]), talk.withheld_values(uuid),
    talk.withheld_at_start(), talk.withholds(uuid, text), memory.without_excluded(text, text),
    memory.is_short(text), memory.sentences(text), memory.scope_pattern(text, text), memory.only_asks(text, text),
    memory.stated_phrases(text, text), memory.when_pattern(), memory.writes(text, text), memory.value_pattern(text),
    memory.excluded_values(text, text), memory.states_excluded(text), memory.without_statements(text, text[]),
    memory.erase_withheld_sources(bigint[], text[]), goals.without_withheld(text, text[], text[], text[]),
    goals.erase_withheld_requests(uuid[], text[], text[], text[]), talk.erase_in_json(jsonb, text[], text[]),
    talk.erase_in_text(text, text[], text[]), talk.withhold_on_message(), talk.withhold_open_turns(),
    talk.erase_withheld(uuid), talk.erase_withheld_on_settle(), talk.keep_from(bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.statements(text, text), memory.stated(text, text), memory.exclude(text, bigint, text),
    memory.release_exclusion(text, bigint, text), talk.withhold_named(uuid, text, text[]), talk.withheld_values(uuid),
    talk.withheld_at_start(), talk.withholds(uuid, text), memory.without_excluded(text, text) TO lina_app;
