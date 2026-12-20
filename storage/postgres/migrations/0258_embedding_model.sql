-- The first server or reembed command pins the serving model. Batch counts
-- cannot identify it once a replacement is in progress.
-- Rollback: remove memory.embedding_model after stopping the new server.
CREATE TABLE memory.embedding_model (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    model text NOT NULL CHECK (model <> '')
);
GRANT SELECT ON memory.embedding_model TO lina_app;
