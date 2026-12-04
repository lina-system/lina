-- A decision holds a sentence or data (lina#1669, docs/design/secrets.md "Writes"): the model's rows and the person's
-- hold a sentence, as before, and a write the core made holds its data, so the core writes no sentence for the person.
-- Exactly one of the two is set, so a reader never meets a row with both or with neither.
ALTER TABLE work.decisions ADD COLUMN data jsonb;
ALTER TABLE work.decisions ALTER COLUMN sentence DROP NOT NULL;
ALTER TABLE work.decisions ADD CONSTRAINT decisions_sentence_or_data CHECK ((sentence IS NULL) <> (data IS NULL));
