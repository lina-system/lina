-- A to-do says whether it is a judgement (lina#1537): a decision on the person's ground, which 'all the rest as
-- recommended' never ends. Without the mark, rest ended every open to-do of the goal that had a recommendation.
-- The rows that exist are no judgements.
ALTER TABLE work.todos ADD COLUMN judgement boolean NOT NULL DEFAULT false;
