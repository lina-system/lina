-- Detached background job records and session generation guard (lina#1999).
-- Rollback: DROP TABLE talk.background_jobs; ALTER TABLE talk.conversations DROP COLUMN session_epoch;

ALTER TABLE talk.conversations
    ADD COLUMN session_epoch bigint NOT NULL DEFAULT 0;

CREATE TABLE talk.background_jobs (
    job_id uuid PRIMARY KEY,
    agent_id text NOT NULL,
    conversation_id uuid NOT NULL,
    session_epoch bigint NOT NULL,
    origin_turn_id uuid NOT NULL,
    origin_message_uid text,
    call_id text NOT NULL,
    label text NOT NULL,
    state text NOT NULL CHECK (state IN ('running', 'observed', 'queued', 'delivered', 'cancelled', 'stale', 'failed')),
    result_text text,
    error_text text,
    created_at timestamptz NOT NULL DEFAULT now(),
    observed_at timestamptz,
    queued_at timestamptz,
    delivered_at timestamptz,
    cancelled_at timestamptz,
    delivery_turn_id uuid,
    FOREIGN KEY (conversation_id, agent_id) REFERENCES talk.conversations (conversation_id, agent_id) ON DELETE CASCADE,
    FOREIGN KEY (origin_turn_id, agent_id) REFERENCES talk.turns (turn_id, agent_id) ON DELETE CASCADE,
    CHECK (queued_at IS NULL OR observed_at IS NOT NULL),
    CHECK (delivered_at IS NULL OR queued_at IS NOT NULL),
    CHECK (state <> 'observed' OR observed_at IS NOT NULL),
    CHECK (state <> 'queued' OR queued_at IS NOT NULL),
    CHECK (state <> 'delivered' OR delivered_at IS NOT NULL),
    CHECK (state <> 'cancelled' OR cancelled_at IS NOT NULL),
    CHECK (observed_at IS NULL OR queued_at IS NULL OR queued_at >= observed_at),
    CHECK (queued_at IS NULL OR delivered_at IS NULL OR delivered_at >= queued_at)
);

CREATE INDEX background_jobs_pending
    ON talk.background_jobs (conversation_id, session_epoch, queued_at, created_at, job_id)
    WHERE state IN ('observed', 'queued');

REVOKE ALL ON talk.background_jobs FROM lina_app;
GRANT SELECT, INSERT, UPDATE ON talk.background_jobs TO lina_app;
