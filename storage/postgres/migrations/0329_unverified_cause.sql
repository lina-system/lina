-- A later agent verdict replaces cause with its note. Only pending reviews still have the original reason.
ALTER TABLE goals.runs ADD COLUMN unverified_cause text;
UPDATE goals.runs SET unverified_cause = cause WHERE state = 'unverified';
