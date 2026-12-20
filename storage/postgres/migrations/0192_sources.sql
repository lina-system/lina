-- What an agent reads outside a conversation is kept whole (lina#1899). memory.sources holds one original (a web
-- page, a file, a tool's result) for each turn that read it, with a digest; an original above 8 MiB keeps its address
-- and digest only, until the large-file store holds it (lina#1578). lina_app writes a source and may delete it
-- (forgetting it), and never changes one.
-- Rollback: DROP TABLE memory.sources;

-- One original read in a turn. The event trigger (0014) gives it the agent policy, as memory.messages has it.
CREATE TABLE memory.sources (
    source_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    agent_id text NOT NULL,
    turn_id uuid NOT NULL,
    -- The stored message that carried the original into the conversation; the source goes when it goes.
    message_id bigint NOT NULL REFERENCES memory.messages (message_id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('web_page', 'file', 'tool_result', 'pasted_text', 'channel_message')),
    -- Who stands behind it. NULL: not judged yet.
    standing text CHECK (standing IN ('official', 'first_hand', 'secondary', 'anonymous')),
    -- Where it came from: the address, the path, or the tool's name.
    origin text NOT NULL,
    read_at timestamptz NOT NULL DEFAULT now(),
    -- Of the original's UTF-8 bytes, for a reference too.
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    bytes bigint NOT NULL CHECK (bytes >= 0),
    -- The original; NULL when it is above 8 MiB, which keeps origin and sha256 as its reference.
    body text,
    FOREIGN KEY (turn_id, agent_id) REFERENCES memory.turns (turn_id, agent_id),
    CHECK ((body IS NULL) = (bytes > 8388608))
);
-- A turn keeps an original once, however many times it read it. The origin is hashed: an address may be long.
CREATE UNIQUE INDEX sources_once ON memory.sources (turn_id, kind, sha256, md5(origin));
CREATE INDEX sources_message ON memory.sources (message_id);

-- The schema's default privileges give lina_app every new table (0016); take the writes it must not have back.
REVOKE ALL ON memory.sources FROM lina_app;
GRANT SELECT, INSERT, DELETE ON memory.sources TO lina_app;
