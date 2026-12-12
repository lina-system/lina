-- ARCHITECTURE.md keeps the scheduler and the node registry in the shared core platform, not in a domain (lina#650):
-- their tables leave goals for public. A table moves with its rows, keys, indexes, sequences, triggers, grants and
-- row-level security policies, and the view goals.goal_stand follows it by reference. goals.decisions stays: it is the
-- goal plan's decision log, and the approval decisions are permissions.decisions (0209).
-- Rollback: ALTER TABLE public.<table> SET SCHEMA goals; for each of the four tables.

ALTER TABLE goals.nodes SET SCHEMA public;
ALTER TABLE goals.node_asks SET SCHEMA public;
ALTER TABLE goals.routines SET SCHEMA public;
ALTER TABLE goals.fires SET SCHEMA public;
