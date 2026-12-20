-- The approvals the person gave on a question's to-do (lina#106). A call that asked for the person's yes becomes a card,
-- and `approve` on its to-do lets that call, same name and same arguments in that conversation, run once without asking
-- again. A turn on the engine asks in one engine process and the call comes again in a later one, so the approval is a
-- row and not the core's memory: it survives a restart. content_version is the SHA-256 of the call's name and
-- arguments (crate::ask::todo::content_version), summary what the to-do showed, masked as the card was: a call whose
-- summary has changed since asks again. used_at is set when the call it lets through starts; a later approve of the
-- same call sets it back to null. No row is deleted. The event trigger (0014) gives the table the agent policy, and the
-- schema's default privileges give lina_app the writes it needs.
-- Rollback: DROP TABLE memory.call_grants;

CREATE TABLE memory.call_grants (
    agent_id text NOT NULL,
    conversation_id uuid NOT NULL,
    content_version text NOT NULL,
    summary text NOT NULL,
    granted_at timestamptz NOT NULL DEFAULT now(),
    used_at timestamptz,
    PRIMARY KEY (conversation_id, content_version),
    FOREIGN KEY (conversation_id, agent_id)
        REFERENCES memory.conversations (conversation_id, agent_id)
);
