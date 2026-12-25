-- What a web read gives beside its text (lina#816). memory.source_entries holds the entries of a feed an agent read:
-- each is a range of the source that shows it, with the identifier, address and dates the feed states. A feed is many
-- announcements, so its source has no publication date of its own. memory.source_reads holds how each address
-- the `read` tool was given answered, so a failed read or an image is told apart from a page that says nothing.
-- memory.sources gets the address a page was at after redirects. lina_app writes these rows and never changes one; they
-- go with their source or their message.
-- Rollback: DROP TRIGGER forget_source_reads ON talk.messages; DROP FUNCTION memory.forget_source_reads();
--     recreate memory.erase_withheld_sources as in 0453;
--     DROP TABLE memory.source_reads, memory.source_entries;
--     ALTER TABLE memory.sources DROP CONSTRAINT sources_owner, DROP COLUMN final_url.

ALTER TABLE memory.sources
    ADD COLUMN final_url text,
    -- For the foreign keys below: a row about a source has the source's agent and holder.
    ADD CONSTRAINT sources_owner UNIQUE (source_id, agent_id, holder);

CREATE TABLE memory.source_entries (
    source_id bigint NOT NULL,
    -- The entry's place among those the source shows, from 0.
    n integer NOT NULL CHECK (n >= 0),
    agent_id text NOT NULL,
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (public.lina_valid_holder(holder)),
    -- The feed's own identifier, else the address, else a digest of the title: the same from one read to the next.
    entry_key text NOT NULL CHECK (entry_key <> ''),
    -- Digest of the title, publication day and words. A new update time or link leaves it as it is.
    revision text NOT NULL CHECK (revision ~ '^[0-9a-f]{64}$'),
    -- Empty: the feed gives none, and the source's text says "Untitled".
    title text NOT NULL,
    link text,
    -- The day the feed names, as written there. NULL: it names none that can be read, whatever updated_at says.
    published_on date,
    published_at timestamptz,
    updated_at timestamptz,
    -- Unicode characters of the source's body, counted from 0; the end is exclusive.
    start_char integer NOT NULL CHECK (start_char >= 0),
    end_char integer NOT NULL,
    PRIMARY KEY (source_id, n),
    FOREIGN KEY (source_id, agent_id, holder) REFERENCES memory.sources (source_id, agent_id, holder)
        ON DELETE CASCADE,
    CHECK (end_char > start_char),
    CHECK (published_at IS NULL OR published_on IS NOT NULL)
);
REVOKE ALL ON memory.source_entries FROM PUBLIC, lina_app;
GRANT SELECT, INSERT ON memory.source_entries TO lina_app;
SELECT public.lina_apply_holder_rls('memory.source_entries'::regclass);

CREATE TABLE memory.source_reads (
    read_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    agent_id text NOT NULL,
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (public.lina_valid_holder(holder)),
    turn_id uuid NOT NULL,
    -- The stored result of the call; the row goes when it goes.
    message_id bigint NOT NULL REFERENCES talk.messages (message_id) ON DELETE CASCADE,
    call_id text NOT NULL,
    address text NOT NULL,
    final_url text,
    -- empty: the address answered with no text, or with a feed that has no entries. no_text: with an image or another
    -- file that has no text to keep. raw: with its source, which the agent asked for. unchecked: with text the core
    -- cannot check, such as a page too large to keep or what one shows before its scripts run.
    outcome text NOT NULL CHECK (outcome IN ('read', 'empty', 'unchecked', 'no_text', 'raw', 'failed')),
    code text CHECK (code IN ('timeout', 'rate_limited', 'refused', 'blocked', 'not_found', 'server_error',
                              'http_error', 'unreadable_feed', 'unreadable_document', 'needs_javascript',
                              'private_address', 'unreachable')),
    http_status integer CHECK (http_status > 0),
    retry_after_s integer CHECK (retry_after_s >= 0),
    source_id bigint,
    -- How many entries the feed held, shown or not. NULL: not a feed.
    entries_total integer CHECK (entries_total >= 0),
    read_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (turn_id, agent_id) REFERENCES talk.turns (turn_id, agent_id),
    FOREIGN KEY (source_id, agent_id, holder) REFERENCES memory.sources (source_id, agent_id, holder)
        ON DELETE CASCADE,
    CHECK ((outcome = 'failed') = (code IS NOT NULL)),
    CHECK (outcome <> 'failed' OR (source_id IS NULL AND entries_total IS NULL))
);
CREATE INDEX source_reads_turn ON memory.source_reads (turn_id);
CREATE INDEX source_reads_message ON memory.source_reads (message_id);
CREATE INDEX source_reads_source ON memory.source_reads (source_id) WHERE source_id IS NOT NULL;
REVOKE ALL ON memory.source_reads FROM PUBLIC, lina_app;
GRANT SELECT, INSERT ON memory.source_reads TO lina_app;
SELECT public.lina_apply_holder_rls('memory.source_reads'::regclass);

-- Forgetting a message keeps its row and deletes its sources (0321). A failed read has no source to go with, and its
-- address may say what was looked for.
CREATE FUNCTION memory.forget_source_reads() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM memory.source_reads WHERE message_id = OLD.message_id;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.forget_source_reads() FROM PUBLIC;
CREATE TRIGGER forget_source_reads AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION memory.forget_source_reads();

-- The function of 0453, which also looks at every address the source was read at and at what a feed says of its entries. A
-- failed read has no source, so its row goes by itself.
CREATE OR REPLACE FUNCTION memory.erase_withheld_sources(messages bigint[], wide text[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    DELETE FROM memory.sources AS s
    WHERE s.message_id = ANY (messages)
        -- The address a redirect led to stands in no column of the source, but a feed contribution keeps it.
        AND EXISTS (SELECT FROM (SELECT t AS body, memory.signs(t) AS signs
                                 FROM talk.web_page_read(s.turn_id, s.message_id, s.source_id) AS r,
                                     concat_ws(' ', s.origin, r.landed, s.final_url,
                                         (SELECT string_agg(concat_ws(' ', d.address, d.final_url), ' ')
                                          FROM memory.source_reads AS d WHERE d.source_id = s.source_id),
                                         (SELECT string_agg(concat_ws(' ', e.entry_key, e.title, e.link), ' ')
                                          FROM memory.source_entries AS e WHERE e.source_id = s.source_id), s.body) AS t OFFSET 0) AS b, unnest(wide) AS w
                    -- CASE keeps the order.
                    WHERE CASE WHEN strpos(b.signs, memory.signs(w)) > 0 THEN memory.writes(b.body, w) END);
    DELETE FROM memory.source_reads AS d
    WHERE d.message_id = ANY (messages)
        AND EXISTS (SELECT FROM unnest(wide) AS w WHERE memory.writes(concat_ws(' ', d.address, d.final_url), w));
    -- A search or open under way reads again instead of delivering what it already fetched.
    INSERT INTO memory.shared_forget_marks DEFAULT VALUES;
$$;
