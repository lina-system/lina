-- Every pass of a channel source is recorded, and a failed pass or a day without one is a notice (lina#1876). The core
-- records passes, not messages: a quiet channel has passes with nothing new and gives no notice.

-- One row per channel and machine: its last good pass and its last failed one. told: the fault that began after the
-- last good pass was told (a good pass sets it false again). held_at: when the channel itself refused a pass (sign-in
-- or grant refused, a challenge, signed out, a limit beyond the wait it states); null is not held. A held row takes no
-- further pass until the person lifts the hold, so the reader does not keep knocking on a door that was shut to it.
-- lifted: the stored failed pass is a refusal the person lifted. It stays as the mark a replay of it is older than, and
-- the next failed pass after it is a new fault.
CREATE TABLE channel.passes (
    channel text NOT NULL CHECK (length(channel) > 0),
    machine text NOT NULL CHECK (length(machine) > 0),
    good_at timestamptz,
    good_messages integer CHECK (good_messages >= 0),
    failed_at timestamptz,
    failed_code text,
    told boolean NOT NULL DEFAULT false,
    held_at timestamptz,
    lifted boolean NOT NULL DEFAULT false,
    PRIMARY KEY (channel, machine),
    CHECK ((good_at IS NULL) = (good_messages IS NULL)),
    CHECK ((failed_at IS NULL) = (failed_code IS NULL))
);

-- One row per channel whose silence was told: since is the start of that silence (its last good pass, or when it was
-- switched on). A silence with another start is a new one.
CREATE TABLE channel.silences (
    channel text PRIMARY KEY,
    since timestamptz NOT NULL
);

ALTER TABLE work.notices DROP CONSTRAINT notices_kind_check;
ALTER TABLE work.notices ADD CONSTRAINT notices_kind_check
    CHECK (kind IN ('word', 'secret_write', 'tool_failing', 'channel_failing', 'channel_silent'));

-- The notices owed for the channels that are switched on (the newest settings revision holds true under
-- channels.<name>), marked as told in the same call, so a second call returns none of them. A switched-off channel
-- returns nothing and marks nothing: its fault is told when it is switched on while the fault lasts. The silence of a
-- channel starts at its last good pass on any machine, or when it was switched on, whichever is later. A channel with
-- a held row has no silence notice: the hold already told the person.
CREATE FUNCTION channel.notices_due(now timestamptz) RETURNS TABLE (kind text, data jsonb)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    RETURN QUERY
    WITH settings AS (SELECT s.settings FROM work.settings AS s ORDER BY s.rev DESC LIMIT 1),
    on_channels AS (
        SELECT c.key AS channel FROM settings, jsonb_each(coalesce(settings.settings -> 'channels', '{}')) AS c
        WHERE c.value = 'true'::jsonb
    ),
    marked AS (
        UPDATE channel.passes AS p SET told = true
        FROM on_channels AS o
        WHERE p.channel = o.channel AND NOT p.told AND p.failed_at > coalesce(p.good_at, '-infinity')
        RETURNING p.channel, p.machine, p.failed_code, p.held_at IS NOT NULL AS held
    )
    SELECT 'channel_failing'::text,
        jsonb_build_object('channel', m.channel, 'machine', m.machine, 'code', m.failed_code, 'held', m.held)
    FROM marked AS m;

    RETURN QUERY
    WITH on_channels AS (
        SELECT c.key AS channel
        FROM (SELECT s.settings FROM work.settings AS s ORDER BY s.rev DESC LIMIT 1) AS newest,
            jsonb_each(coalesce(newest.settings -> 'channels', '{}')) AS c
        WHERE c.value = 'true'::jsonb
    ),
    silent AS (
        SELECT o.channel,
            greatest((SELECT max(p.good_at) FROM channel.passes AS p WHERE p.channel = o.channel),
                (SELECT min(r.at) FROM work.settings AS r
                 WHERE r.rev > coalesce((SELECT max(q.rev) FROM work.settings AS q
                                         WHERE q.settings -> 'channels' -> o.channel IS DISTINCT FROM 'true'::jsonb),
                                        0))) AS since
        FROM on_channels AS o
        WHERE NOT EXISTS (SELECT 1 FROM channel.passes AS h WHERE h.channel = o.channel AND h.held_at IS NOT NULL)
    ),
    due AS (
        SELECT s.channel, s.since FROM silent AS s
        WHERE s.since < notices_due.now - interval '1 day'
            AND (SELECT sil.since FROM channel.silences AS sil WHERE sil.channel = s.channel)
                IS DISTINCT FROM s.since
    ),
    told AS (
        INSERT INTO channel.silences AS sil (channel, since) SELECT d.channel, d.since FROM due AS d
        ON CONFLICT (channel) DO UPDATE SET since = EXCLUDED.since
        RETURNING sil.channel, sil.since
    )
    SELECT 'channel_silent'::text,
        jsonb_build_object('channel', t.channel, 'since', extract(epoch FROM t.since)::bigint)
    FROM told AS t;
END $$;

REVOKE ALL ON FUNCTION channel.notices_due(timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION channel.notices_due(timestamptz) TO lina_app;
