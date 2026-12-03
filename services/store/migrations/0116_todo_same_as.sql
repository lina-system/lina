-- Two to-dos the agent named the same decision stay two rows when they are of another goal or on another task, and
-- the person answers either once (lina#1645). same_as points at the group's first to-do, never at one that points on.
ALTER TABLE work.todos ADD COLUMN same_as uuid REFERENCES work.todos (todo_id);
