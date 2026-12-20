-- The method and target a goal was asked for (lina#1573), which its session plans and checks by. NULL on a goal no
-- request was sorted for, as on every row from before these columns.
ALTER TABLE goals.goals ADD COLUMN how text CHECK (how <> ''), ADD COLUMN what text CHECK (what <> ''),
    ADD CONSTRAINT goals_target_has_method CHECK (what IS NULL OR how IS NOT NULL);
-- True while the task's proof stands on a method or target that was corrected since.
ALTER TABLE goals.tasks ADD COLUMN recheck boolean NOT NULL DEFAULT false;
