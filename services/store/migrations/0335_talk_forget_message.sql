-- Keep the authorization checks, grants and atomic withdrawal of dependent records together.
ALTER FUNCTION memory.forget_message(text, bigint, text) SET SCHEMA talk;
-- Rollback: ALTER FUNCTION talk.forget_message(text, bigint, text) SET SCHEMA memory;
