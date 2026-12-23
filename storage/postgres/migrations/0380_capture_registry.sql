-- The capture domain's source registry, originals with shared payloads, and append-only coverage (lina#1966).
-- Every row belongs to one holder. The core writes originals and coverage only through the two functions below, so
-- the grade, the content hashes and the last keep always come from the store.
-- Zero existing rows are read, removed or rewritten.
-- Rollback: DROP VIEW capture.counted_originals; DROP FUNCTION capture.record_coverage(uuid, timestamptz, timestamptz,
--   text, text, timestamptz, timestamptz, bigint), capture.keep_original(uuid, text, text, text, text, jsonb,
--   timestamptz, timestamptz, timestamptz); DROP TABLE capture.coverage, capture.originals, capture.payloads,
--   capture.sources; DROP FUNCTION capture.forbid_change(); DROP SCHEMA capture;

CREATE SCHEMA capture;
GRANT USAGE ON SCHEMA capture TO lina_app;

CREATE TABLE capture.sources (
    source_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (public.lina_valid_holder(holder)),
    -- The source instance of an original's reference.
    instance text NOT NULL CHECK (instance ~ '^[a-z0-9][a-z0-9._-]{0,63}$'),
    kind text NOT NULL CHECK (kind IN ('submission', 'periodic', 'stream')),
    -- What the source observes, such as screen, speech or typed_text. A new one needs no migration.
    observes text NOT NULL CHECK (observes ~ '^[a-z][a-z_]{0,39}$'),
    device text NOT NULL CHECK (btrim(device) <> ''),
    description text NOT NULL CHECK (btrim(description) <> ''),
    -- A device cannot prove who said or wrote something, so everything it collects is external (docs/core/capture.md).
    grade text NOT NULL DEFAULT 'external' CHECK (grade = 'external'),
    -- NULL keeps an original until the owner deletes it.
    raw_retention_days integer CHECK (raw_retention_days > 0),
    -- The name of the never-capture rule set that applies to this source (lina#1969 holds the rules).
    never_capture text NOT NULL DEFAULT 'default' CHECK (never_capture ~ '^[a-z][a-z0-9_-]{0,63}$'),
    -- Without a good read for this long a live source is stalled, and without a report it is not recorded.
    stall_after_seconds integer NOT NULL CHECK (stall_after_seconds > 0),
    enabled boolean NOT NULL,
    -- When the owner last switched it on. NULL when it has been on since it was registered, or never was.
    enabled_at timestamptz,
    -- The earliest time this source read. It outlives the originals, which expire.
    first_read_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (holder, instance),
    UNIQUE (source_id, holder)
);

-- Masked text kept once by its hash, whichever originals point at it.
CREATE TABLE capture.payloads (
    sha256 text PRIMARY KEY CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    text text NOT NULL
);

CREATE TABLE capture.originals (
    original_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    source_id uuid NOT NULL,
    holder text NOT NULL CHECK (public.lina_valid_holder(holder)),
    native_event_id text NOT NULL CHECK (btrim(native_event_id) <> ''),
    revision text NOT NULL CHECK (btrim(revision) <> ''),
    observed_at timestamptz NOT NULL,
    -- The end of an observation that covers a span, such as a summary.
    observed_until timestamptz CHECK (observed_until >= observed_at),
    received_at timestamptz NOT NULL,
    grade text NOT NULL CHECK (grade IN ('owner', 'agent', 'external')),
    payload_sha256 text NOT NULL REFERENCES capture.payloads (sha256),
    fields jsonb NOT NULL CHECK (jsonb_typeof(fields) = 'object'),
    -- Over the text and the fields, so a changed title is a change too.
    digest text NOT NULL CHECK (digest ~ '^[0-9a-f]{64}$'),
    FOREIGN KEY (source_id, holder) REFERENCES capture.sources (source_id, holder),
    UNIQUE (source_id, native_event_id, revision)
);
CREATE INDEX originals_observed ON capture.originals (source_id, observed_at);
CREATE INDEX originals_payload ON capture.originals (payload_sha256);

CREATE TABLE capture.coverage (
    coverage_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    source_id uuid NOT NULL,
    holder text NOT NULL CHECK (public.lina_valid_holder(holder)),
    from_at timestamptz NOT NULL,
    until_at timestamptz NOT NULL,
    switch text NOT NULL CHECK (switch IN ('on', 'off')),
    -- Why a switched-on source could not collect, such as grant_revoked or provider_blocked.
    blocked text CHECK (blocked ~ '^[a-z][a-z0-9_]{0,39}$'),
    last_read_at timestamptz CHECK (last_read_at <= until_at),
    last_keep_at timestamptz,
    oldest_pending_at timestamptz CHECK (oldest_pending_at <= until_at),
    dropped bigint NOT NULL CHECK (dropped >= 0),
    CHECK (from_at < until_at),
    FOREIGN KEY (source_id, holder) REFERENCES capture.sources (source_id, holder),
    UNIQUE (source_id, from_at, until_at)
);
CREATE INDEX coverage_until ON capture.coverage (source_id, until_at DESC, coverage_id DESC);

CREATE FUNCTION capture.forbid_change() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    RAISE EXCEPTION 'capture.% rows never change', TG_TABLE_NAME USING ERRCODE = 'check_violation';
END $$;
REVOKE ALL ON FUNCTION capture.forbid_change() FROM PUBLIC;

CREATE TRIGGER coverage_append_only BEFORE UPDATE OR DELETE ON capture.coverage
    FOR EACH ROW EXECUTE FUNCTION capture.forbid_change();
CREATE TRIGGER coverage_stays BEFORE TRUNCATE ON capture.coverage
    FOR EACH STATEMENT EXECUTE FUNCTION capture.forbid_change();
-- Retention and forgetting delete originals (lina#1967, lina#1973). Nothing rewrites one.
CREATE TRIGGER originals_immutable BEFORE UPDATE ON capture.originals
    FOR EACH ROW EXECUTE FUNCTION capture.forbid_change();

REVOKE ALL ON capture.sources, capture.payloads, capture.originals, capture.coverage FROM PUBLIC, lina_app;
GRANT SELECT ON capture.sources, capture.payloads, capture.originals, capture.coverage TO lina_app;
GRANT INSERT (instance, kind, observes, device, description, raw_retention_days, never_capture, stall_after_seconds,
    enabled) ON capture.sources TO lina_app;
GRANT UPDATE (enabled, enabled_at) ON capture.sources TO lina_app;

CREATE POLICY lina_capture_rows ON capture.sources TO lina_app USING (true) WITH CHECK (true);
CREATE POLICY lina_capture_rows ON capture.originals FOR SELECT TO lina_app USING (true);
CREATE POLICY lina_capture_rows ON capture.coverage FOR SELECT TO lina_app USING (true);
SELECT public.lina_apply_holder_rls('capture.sources'::regclass);
SELECT public.lina_apply_holder_rls('capture.originals'::regclass);
SELECT public.lina_apply_holder_rls('capture.coverage'::regclass);

-- A payload two holders share is readable only through an original the reader can see.
ALTER TABLE capture.payloads ENABLE ROW LEVEL SECURITY;
ALTER TABLE capture.payloads FORCE ROW LEVEL SECURITY;
CREATE POLICY lina_capture_payload ON capture.payloads FOR SELECT TO lina_app
    USING (EXISTS (SELECT 1 FROM capture.originals AS o WHERE o.payload_sha256 = sha256));

-- Keeps one masked observation and returns the original's reference. Outcomes: kept, repeated (this revision is already
-- kept), conflict (this revision is kept with other content), cut (LINA's own screen reading covers it), off, missing
-- and wrong_kind.
CREATE FUNCTION capture.keep_original(
    p_source_id uuid,
    p_kind text,
    p_native_event_id text,
    p_revision text,
    p_text text,
    p_fields jsonb,
    p_observed_at timestamptz,
    p_observed_until timestamptz,
    p_received_at timestamptz,
    OUT outcome text,
    OUT original capture.originals
)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_source capture.sources%ROWTYPE;
    v_payload text := encode(sha256(convert_to(p_text, 'UTF8')), 'hex');
    v_digest text := encode(sha256(convert_to(jsonb_build_array(p_text, p_fields)::text, 'UTF8')), 'hex');
    -- A source without revisions names each one by its content, so an edit is a new original.
    v_revision text := coalesce(p_revision, left(v_digest, 16));
BEGIN
    SELECT * INTO v_source FROM capture.sources AS s
    WHERE s.source_id = p_source_id AND s.holder = public.lina_current_person()
    FOR UPDATE;
    IF NOT FOUND THEN
        outcome := 'missing';
        RETURN;
    END IF;
    IF v_source.kind <> p_kind THEN
        outcome := 'wrong_kind';
        RETURN;
    END IF;
    SELECT * INTO original FROM capture.originals AS o
    WHERE o.source_id = p_source_id AND o.native_event_id = p_native_event_id AND o.revision = v_revision;
    IF FOUND THEN
        outcome := CASE WHEN original.digest = v_digest THEN 'repeated' ELSE 'conflict' END;
        RETURN;
    END IF;
    IF NOT v_source.enabled THEN
        outcome := 'off';
        RETURN;
    END IF;
    IF v_source.observes = 'screen_summary' AND EXISTS (
        SELECT 1 FROM capture.sources AS own
        WHERE own.holder = v_source.holder AND own.observes = 'screen'
          AND own.first_read_at < coalesce(p_observed_until, p_observed_at)
    ) THEN
        outcome := 'cut';
        RETURN;
    END IF;
    INSERT INTO capture.payloads (sha256, text) VALUES (v_payload, p_text) ON CONFLICT DO NOTHING;
    INSERT INTO capture.originals AS o (source_id, holder, native_event_id, revision, observed_at, observed_until,
        received_at, grade, payload_sha256, fields, digest)
    VALUES (p_source_id, v_source.holder, p_native_event_id, v_revision, p_observed_at, p_observed_until,
        p_received_at, v_source.grade, v_payload, p_fields, v_digest)
    RETURNING o.* INTO original;
    UPDATE capture.sources AS s SET first_read_at = p_observed_at
    WHERE s.source_id = p_source_id AND (s.first_read_at IS NULL OR s.first_read_at > p_observed_at);
    outcome := 'kept';
END $$;
REVOKE ALL ON FUNCTION capture.keep_original(uuid, text, text, text, text, jsonb, timestamptz, timestamptz, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION capture.keep_original(uuid, text, text, text, text, jsonb, timestamptz, timestamptz, timestamptz) TO lina_app;

-- Appends one interval a source reports. The last read carries over from earlier intervals and the last keep comes
-- from the originals. Outcomes: recorded, repeated, conflict (the interval is recorded with other facts) and missing.
CREATE FUNCTION capture.record_coverage(
    p_source_id uuid,
    p_from_at timestamptz,
    p_until_at timestamptz,
    p_switch text,
    p_blocked text,
    p_last_read_at timestamptz,
    p_oldest_pending_at timestamptz,
    p_dropped bigint
) RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_holder text := public.lina_current_person();
    v_same capture.coverage%ROWTYPE;
    v_read timestamptz;
    v_keep timestamptz;
BEGIN
    PERFORM 1 FROM capture.sources AS s WHERE s.source_id = p_source_id AND s.holder = v_holder FOR UPDATE;
    IF NOT FOUND THEN
        RETURN 'missing';
    END IF;
    SELECT * INTO v_same FROM capture.coverage AS c
    WHERE c.source_id = p_source_id AND c.from_at = p_from_at AND c.until_at = p_until_at;
    IF FOUND THEN
        RETURN CASE WHEN v_same.switch = p_switch AND v_same.blocked IS NOT DISTINCT FROM p_blocked
            AND (p_last_read_at IS NULL OR p_last_read_at <= v_same.last_read_at)
            AND v_same.oldest_pending_at IS NOT DISTINCT FROM p_oldest_pending_at
            AND v_same.dropped = p_dropped THEN 'repeated' ELSE 'conflict' END;
    END IF;
    SELECT greatest(p_last_read_at, max(c.last_read_at)), max(c.last_keep_at) INTO v_read, v_keep
    FROM capture.coverage AS c WHERE c.source_id = p_source_id AND c.until_at <= p_until_at;
    SELECT greatest(v_keep, max(o.received_at)) INTO v_keep
    FROM capture.originals AS o WHERE o.source_id = p_source_id AND o.observed_at < p_until_at;
    INSERT INTO capture.coverage (source_id, holder, from_at, until_at, switch, blocked, last_read_at, last_keep_at,
        oldest_pending_at, dropped)
    VALUES (p_source_id, v_holder, p_from_at, p_until_at, p_switch, p_blocked, v_read, v_keep,
        p_oldest_pending_at, p_dropped);
    UPDATE capture.sources AS s SET first_read_at = p_last_read_at
    WHERE s.source_id = p_source_id AND p_last_read_at IS NOT NULL
      AND (s.first_read_at IS NULL OR s.first_read_at > p_last_read_at);
    RETURN 'recorded';
END $$;
REVOKE ALL ON FUNCTION capture.record_coverage(uuid, timestamptz, timestamptz, text, text, timestamptz, timestamptz, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION capture.record_coverage(uuid, timestamptz, timestamptz, text, text, timestamptz, timestamptz, bigint) TO lina_app;

-- The originals to count. An outside summary kept before LINA's own read of the same screen arrived drops out here, so
-- the order of arrival never counts one screen twice.
CREATE VIEW capture.counted_originals WITH (security_invoker = true) AS
SELECT o.original_id, o.source_id, o.holder, o.native_event_id, o.revision, o.observed_at, o.observed_until,
    o.received_at, o.grade, o.payload_sha256, o.fields
FROM capture.originals AS o
JOIN capture.sources AS s ON s.source_id = o.source_id
WHERE s.observes <> 'screen_summary' OR NOT EXISTS (
    SELECT 1 FROM capture.sources AS own
    WHERE own.holder = o.holder AND own.observes = 'screen'
      AND own.first_read_at < coalesce(o.observed_until, o.observed_at)
);
REVOKE ALL ON capture.counted_originals FROM PUBLIC, lina_app;
GRANT SELECT ON capture.counted_originals TO lina_app;
