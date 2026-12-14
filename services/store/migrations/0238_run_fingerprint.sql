ALTER TABLE goals.runs
    ADD COLUMN fingerprint jsonb,
    ADD COLUMN failure_kind text CHECK (failure_kind IN
        ('authentication', 'permission', 'stalled', 'missing_binary', 'lost', 'other', 'limit'));
