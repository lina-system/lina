CREATE TABLE talk.calculations (
    row_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    turn_id uuid NOT NULL,
    agent_id text NOT NULL,
    operation text NOT NULL,
    inputs jsonb NOT NULL CHECK (jsonb_typeof(inputs) = 'array' AND jsonb_array_length(inputs) BETWEEN 2 AND 64),
    value text NOT NULL,
    unit text NOT NULL,
    FOREIGN KEY (turn_id, agent_id) REFERENCES talk.turns (turn_id, agent_id)
);
CREATE INDEX calculations_turn ON talk.calculations (turn_id);
REVOKE ALL ON talk.calculations FROM lina_app;
GRANT SELECT, INSERT ON talk.calculations TO lina_app;
