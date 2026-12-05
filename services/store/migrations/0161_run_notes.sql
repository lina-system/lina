-- A note the goal session leaves for a running run (lina#1404). It is stored once, pointing at the run, and is no
-- message of a conversation. The poll that next renews the run's claim hands it out and sets `handed_at`. `at` is
-- clock_timestamp(), so two notes of one transaction are handed in the order they were left. The partial index is the
-- poll's read.
CREATE TABLE work.run_notes (
    note_id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES work.runs,
    words text NOT NULL,
    at timestamptz NOT NULL DEFAULT clock_timestamp(),
    handed_at timestamptz
);
CREATE INDEX run_notes_unhanded ON work.run_notes (run_id) WHERE handed_at IS NULL;
GRANT SELECT, INSERT, UPDATE ON work.run_notes TO lina_app;
