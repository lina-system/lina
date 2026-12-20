-- The change events of the goals domain carry the domain's name as their source: `goals`, not `work` (lina#644). The
-- goals, tasks, runs, to-dos, machines, routines, notices and pairings the core appended before this migration are
-- renamed, so the events socket and the push sweep read the old rows as they read the new ones. No CHECK constraint
-- or index of public.events names the source. The cursor is `seq`, which the update leaves alone.
-- Rollback: UPDATE public.events SET source = 'work' WHERE source = 'goals';

UPDATE public.events SET source = 'goals' WHERE source = 'work';
