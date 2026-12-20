-- An agent's close says where its answer came from (lina#1756): the person's message of that turn, something they said
-- or chose earlier, or evidence with no word of theirs. A row an agent ended before reads as that turn's when it holds
-- the person's words, and else as evidence.
ALTER TABLE work.todos ADD COLUMN answer_source text CHECK (answer_source IN ('this_turn', 'earlier', 'evidence'));
UPDATE work.todos SET answer_source = CASE WHEN answer IS NULL THEN 'evidence' ELSE 'this_turn' END
WHERE ended_by = 'agent';
ALTER TABLE work.todos ADD CHECK ((ended_by IS NOT DISTINCT FROM 'agent') = (answer_source IS NOT NULL));
