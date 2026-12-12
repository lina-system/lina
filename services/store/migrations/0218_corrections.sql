-- The corrections a person makes of how an agent read or did something, each written down so the agent can keep to it
-- (lina#522, lina#89). lina#522 creates the table and writes `sorting`: the kind a request was sorted under, which the
-- person said was another. lina#89 adds `work`, how the agent just worked, and `card`, an approval card the person
-- rejected. `detail` holds what `about` needs, such as {"from": <kind given or null>, "to": <kind meant>} for `sorting`
-- or the card's action and the scope of its target for `card`; its keys are the writer's, not the table's. `check` is
-- how keeping to the correction is checked. `said` is the person's words and `reason` is why, in the same words, empty
-- when the person gave none. The event trigger (0014) gives the table the agent policy, so an agent reads and writes its
-- own rows and sees no other agent's. A row is never deleted.
-- Rollback: DROP TABLE memory.corrections;

CREATE TABLE memory.corrections (
    correction_id uuid PRIMARY KEY,
    agent_id text NOT NULL,
    conversation_id uuid NOT NULL,
    -- The `talk.messages.uid` of the person's message that holds the correction.
    message_uid text NOT NULL,
    said text NOT NULL CHECK (btrim(said) <> ''),
    about text NOT NULL CHECK (about IN ('sorting', 'work', 'card')),
    detail jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(detail) = 'object'),
    reason text NOT NULL DEFAULT '',
    "check" text NOT NULL DEFAULT 'prompt' CHECK ("check" IN ('prompt', 'judge', 'auto')),
    at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX corrections_agent_about_time ON memory.corrections (agent_id, about, at DESC);

-- The schema's default privileges give lina_app every new table (0016); take back the delete it must not have.
REVOKE ALL ON memory.corrections FROM lina_app;
GRANT SELECT, INSERT, UPDATE ON memory.corrections TO lina_app;
