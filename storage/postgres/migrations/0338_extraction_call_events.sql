-- Record timestamped extraction calls so mid-day day_start_hour changes carry prior calls
-- inside the active window without counting them again after the next rollover (lina#1771).
CREATE TABLE memory.extraction_call_events (
    call_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX extraction_call_events_at ON memory.extraction_call_events (at);
REVOKE ALL ON memory.extraction_call_events FROM lina_app;
GRANT SELECT, INSERT ON memory.extraction_call_events TO lina_app;
