-- Channel messages and the people roster (lina#1468). `lina-core keep channels` takes a channel export into
-- channel; roster holds the people the person confirmed, each linked to their accounts only by that confirmation.
-- Private data: lina_app is granted no table here, only the function that hands extract its next message. A brain
-- page points at the roster row of its person, and nothing in roster points at the brain.

CREATE SCHEMA channel;
CREATE SCHEMA roster;

-- Every account seen on a channel, the person's own included. key is its id on that channel, name the name it has
-- there. phone and mail are evidence for a later linking proposal and link nothing. An own account is one with
-- read_since: when LINA began to read the channel through it, set once by the first intake that writes it as own.
CREATE TABLE channel.accounts (
    account_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    channel text NOT NULL CHECK (length(channel) > 0),
    key text NOT NULL CHECK (length(key) > 0),
    name text,
    phone text,
    mail text,
    read_since timestamptz,
    UNIQUE (channel, key)
);

-- account_id is the person's own account the room is read through. A left-out room is one the person marked as not
-- to be read: intake stores nothing of it, and its messages were deleted when it was marked.
CREATE TABLE channel.rooms (
    room_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    account_id bigint NOT NULL REFERENCES channel.accounts ON DELETE CASCADE,
    key text NOT NULL CHECK (length(key) > 0),
    name text,
    left_out boolean NOT NULL DEFAULT false,
    UNIQUE (account_id, key)
);

-- A message is stored once by its channel, account, room and own id. attachments is an array of {name, kind} and
-- nothing else of an attachment. live says whether it arrived after its channel was switched on, after the own
-- account's read_since; it is decided at insert and never changed, and only a live message is given to extract, so
-- the backlog costs no model call.
CREATE TABLE channel.messages (
    message_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    room_id bigint NOT NULL REFERENCES channel.rooms ON DELETE CASCADE,
    key text NOT NULL CHECK (length(key) > 0),
    sender bigint NOT NULL REFERENCES channel.accounts ON DELETE CASCADE,
    ts timestamptz NOT NULL,
    text text NOT NULL,
    attachments jsonb NOT NULL DEFAULT '[]',
    live boolean NOT NULL,
    UNIQUE (room_id, key)
);
-- A backlog is millions of rows; extract reads the live ones only.
CREATE INDEX messages_live ON channel.messages (message_id) WHERE live;

-- The person using LINA is the one owner row; their name stays in work.person, so it is NULL here. Every other row
-- has the name the person confirmed.
CREATE TABLE roster.people (
    person_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name text CHECK (name IS NULL OR length(name) > 0),
    owner boolean NOT NULL DEFAULT false,
    CHECK (owner = (name IS NULL))
);
CREATE UNIQUE INDEX people_one_owner ON roster.people (owner) WHERE owner;
INSERT INTO roster.people (owner) VALUES (true);

-- One row for each account the person confirmed as a person. Intake never writes here. The person's own accounts are
-- not links: they are the accounts rooms are read through.
CREATE TABLE roster.links (
    account_id bigint PRIMARY KEY REFERENCES channel.accounts ON DELETE CASCADE,
    person_id bigint NOT NULL REFERENCES roster.people ON DELETE CASCADE,
    confirmed_at timestamptz NOT NULL DEFAULT now()
);

-- The roster row a page's person mark names: the owner row for `owner`, row n for `roster:<n>` when it exists, and
-- none for anything else.
CREATE FUNCTION roster.person_of(mark text) RETURNS bigint
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT p.person_id FROM roster.people AS p
    WHERE p.person_id = CASE
        WHEN person_of.mark = 'owner' THEN (SELECT o.person_id FROM roster.people AS o WHERE o.owner)
        WHEN person_of.mark ~ '^roster:[1-9][0-9]{0,17}$' THEN substr(person_of.mark, 8)::bigint
    END;
END;

-- A person's page carries the roster row of its person: a file page by its front matter mark, a rows-only person page
-- by its person. The store fills it, so no writer of a page passes it. A conclusion about the person is a line on the
-- page and carries the row through it. Deleting a page never reaches the roster, and deleting a roster row clears
-- the pointer.
ALTER TABLE brain.pages ADD COLUMN roster_person bigint REFERENCES roster.people (person_id) ON DELETE SET NULL;

-- With the owner's rights, since a page's writer need not read the roster.
CREATE FUNCTION brain.pages_roster_person() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    NEW.roster_person := roster.person_of(coalesce(NEW.marked_person, NEW.person));
    RETURN NEW;
END $$;

CREATE TRIGGER pages_roster_person BEFORE INSERT OR UPDATE ON brain.pages
    FOR EACH ROW EXECUTE FUNCTION brain.pages_roster_person();

UPDATE brain.pages SET roster_person = roster.person_of(coalesce(marked_person, person))
WHERE coalesce(marked_person, person) IS NOT NULL;

-- The channel message a line was drawn from. A line goes when its message goes, as with brain.line_sources.
CREATE TABLE brain.line_channel_sources (
    line_id bigint NOT NULL REFERENCES brain.lines (line_id) ON DELETE CASCADE,
    message_id bigint NOT NULL REFERENCES channel.messages (message_id) ON DELETE CASCADE,
    PRIMARY KEY (line_id, message_id)
);
CREATE INDEX line_channel_sources_message ON brain.line_channel_sources (message_id);

CREATE TRIGGER line_channel_sources_drop_line AFTER DELETE ON brain.line_channel_sources
    FOR EACH ROW EXECUTE FUNCTION brain.line_sources_drop_line();

-- One line drawn from channel message *source*, under add_line's page and repeated-text rules. Every channel message
-- is external, so the line is too.
CREATE FUNCTION brain.add_channel_line(page text, who text, at date, text text, source bigint) RETURNS bigint
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    made bigint := brain.add_line(add_channel_line.page, add_channel_line.who, add_channel_line.at,
                                  add_channel_line.text, '{}');
BEGIN
    IF made IS NOT NULL THEN
        UPDATE brain.lines SET grade = 'external' WHERE line_id = made;
        INSERT INTO brain.line_channel_sources (line_id, message_id) VALUES (made, add_channel_line.source);
    END IF;
    RETURN made;
END $$;

-- The oldest live message past extract's channel mark in a room the person takes part in, one that holds a message
-- sent by the room's own account: its text, its date in *zone*, and its channel, sender and room, by name when
-- stored.
CREATE FUNCTION channel.extract_next(zone text)
    RETURNS TABLE (message_id bigint, text text, date text, origin text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT m.message_id, m.text, to_char(m.ts AT TIME ZONE extract_next.zone, 'YYYY-MM-DD'),
        own.channel || ':' || coalesce(s.name, s.key) || ' in ' || coalesce(r.name, r.key)
    FROM channel.messages AS m
    JOIN channel.rooms AS r ON r.room_id = m.room_id
    JOIN channel.accounts AS own ON own.account_id = r.account_id
    JOIN channel.accounts AS s ON s.account_id = m.sender
    WHERE m.live
        AND m.message_id > coalesce((SELECT mark.mark::bigint FROM memory.refine_marks AS mark
                                     WHERE mark.refiner = 'extract' AND mark.subject = 'channel'), 0)
        AND EXISTS (SELECT FROM channel.messages AS mine WHERE mine.room_id = m.room_id AND mine.sender = r.account_id)
    ORDER BY m.message_id
    LIMIT 1;
END;

REVOKE ALL ON FUNCTION brain.add_channel_line(text, text, date, text, bigint), channel.extract_next(text)
    FROM PUBLIC;
GRANT EXECUTE ON FUNCTION brain.add_channel_line(text, text, date, text, bigint), channel.extract_next(text)
    TO lina_app;
GRANT USAGE ON SCHEMA channel TO lina_app;
