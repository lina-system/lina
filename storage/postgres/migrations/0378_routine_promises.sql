-- Durable promise metadata, preserved promised report times, external waits, own stop conditions,
-- and distinct end reasons on public.routines (lina#2215).
-- Existing recurring routines, monitors, and one-time follow-ups remain intact with zero data loss.
-- Rollback: remove or clear rows using state = 'ended' on kind IN ('routine', 'follow_up') or any
-- non-null end_reason/end_evidence/end_alternatives/end_report_uid/ended_at/stop_condition/
-- promised_report_at/promised_reported_at/occurrence_key/external_wait_reason, restore
-- routines_kind_shape from 0352_routines_monitor_followup.sql, drop routines_occurrence_key_idx
-- and routines_promised_report_due, and drop the added columns on public.routines.

ALTER TABLE public.routines
    ADD COLUMN occurrence_key text
        CHECK (occurrence_key IS NULL OR btrim(occurrence_key) <> ''),
    ADD COLUMN volunteered boolean NOT NULL DEFAULT false,
    ADD COLUMN promised_report_at timestamptz,
    ADD COLUMN promised_reported_at timestamptz,
    ADD COLUMN stop_condition text
        CHECK (stop_condition IS NULL OR btrim(stop_condition) <> ''),
    ADD COLUMN external_wait_reason text
        CHECK (external_wait_reason IS NULL OR btrim(external_wait_reason) <> ''),
    ADD COLUMN end_reason text
        CHECK (
            end_reason IS NULL
            OR end_reason IN (
                'user_stopped',
                'fulfilled',
                'unattainable',
                'stop_condition_met',
                'target_closed',
                'deadline_expired'
            )
        ),
    ADD COLUMN end_evidence text
        CHECK (end_evidence IS NULL OR btrim(end_evidence) <> ''),
    ADD COLUMN end_alternatives text[],
    ADD COLUMN end_report_uid text
        CHECK (end_report_uid IS NULL OR btrim(end_report_uid) <> ''),
    ADD COLUMN ended_at timestamptz,
    DROP CONSTRAINT routines_kind_shape,
    ADD CONSTRAINT routines_kind_shape CHECK (
        (promised_reported_at IS NULL OR promised_report_at IS NOT NULL)
        AND (state IN ('on', 'off', 'watching', 'waiting') OR external_wait_reason IS NULL)
        AND (
            end_reason IS DISTINCT FROM 'unattainable'
            OR (
                end_evidence IS NOT NULL
                AND end_alternatives IS NOT NULL
                AND array_length(end_alternatives, 1) >= 1
                AND array_position(end_alternatives, NULL) IS NULL
                AND NOT ('' = ANY(end_alternatives))
                AND end_report_uid IS NOT NULL
            )
        )
        AND (
            coalesce(end_reason = 'unattainable', false)
            OR (end_alternatives IS NULL AND end_report_uid IS NULL)
        )
        AND (
            end_reason IS DISTINCT FROM 'stop_condition_met'
            OR (kind = 'routine' AND stop_condition IS NOT NULL AND end_evidence IS NOT NULL)
        )
        AND (
            end_reason IS DISTINCT FROM 'deadline_expired'
            OR (kind = 'monitor' AND state IN ('ended', 'removed'))
        )
        AND (
            end_reason IS DISTINCT FROM 'target_closed'
            OR (kind = 'follow_up' AND state IN ('dropped', 'removed'))
        )
        AND CASE kind
            WHEN 'routine' THEN
                cron IS NOT NULL
                AND state IN ('on', 'off', 'ended', 'removed')
                AND monitor_reason IS NULL
                AND monitor_measure IS NULL
                AND monitor_direction IS NULL
                AND monitor_threshold IS NULL
                AND monitor_unit IS NULL
                AND monitor_deadline IS NULL
                AND monitor_crossed_at IS NULL
                AND monitor_crossed_value IS NULL
                AND follow_up_target_kind IS NULL
                AND follow_up_target_id IS NULL
                AND follow_up_decision IS NULL
                AND follow_up_target_closed_at IS NULL
                AND (
                    state <> 'ended'
                    OR (
                        end_reason IN ('user_stopped', 'fulfilled', 'unattainable', 'stop_condition_met')
                        AND ended_at IS NOT NULL
                    )
                )
                AND (
                    end_reason IS NULL
                    OR (
                        end_reason IN ('user_stopped', 'fulfilled', 'unattainable', 'stop_condition_met')
                        AND ended_at IS NOT NULL
                    )
                )
                AND (
                    state IN ('ended', 'removed')
                    OR (
                        end_reason IS NULL
                        AND ended_at IS NULL
                        AND end_evidence IS NULL
                        AND end_alternatives IS NULL
                        AND end_report_uid IS NULL
                    )
                )
            WHEN 'monitor' THEN
                job IS NULL
                AND cron IS NOT NULL
                AND stop_condition IS NULL
                AND state IN ('watching', 'crossed', 'ended', 'removed')
                AND monitor_reason IS NOT NULL AND btrim(monitor_reason) <> ''
                AND monitor_measure IS NOT NULL AND btrim(monitor_measure) <> ''
                AND monitor_direction IS NOT NULL
                AND monitor_threshold IS NOT NULL
                AND monitor_unit IS NOT NULL AND btrim(monitor_unit) <> ''
                AND monitor_deadline IS NOT NULL
                AND (state <> 'crossed' OR monitor_crossed_at IS NOT NULL)
                AND (state NOT IN ('watching', 'ended') OR monitor_crossed_at IS NULL)
                AND (monitor_crossed_at IS NULL) = (monitor_crossed_value IS NULL)
                AND follow_up_target_kind IS NULL
                AND follow_up_target_id IS NULL
                AND follow_up_decision IS NULL
                AND follow_up_target_closed_at IS NULL
                AND (
                    end_reason IS NULL
                    OR (
                        state IN ('ended', 'removed')
                        AND end_reason IN ('user_stopped', 'fulfilled', 'unattainable', 'deadline_expired')
                    )
                )
                AND (
                    state IN ('ended', 'removed')
                    OR (
                        end_reason IS NULL
                        AND ended_at IS NULL
                        AND end_evidence IS NULL
                        AND end_alternatives IS NULL
                        AND end_report_uid IS NULL
                    )
                )
            WHEN 'follow_up' THEN
                job IS NULL
                AND cron IS NULL
                AND check_script IS NULL
                AND promised_report_at IS NULL
                AND promised_reported_at IS NULL
                AND stop_condition IS NULL
                AND state IN ('waiting', 'fired', 'dropped', 'ended', 'removed')
                AND monitor_reason IS NULL
                AND monitor_measure IS NULL
                AND monitor_direction IS NULL
                AND monitor_threshold IS NULL
                AND monitor_unit IS NULL
                AND monitor_deadline IS NULL
                AND monitor_crossed_at IS NULL
                AND monitor_crossed_value IS NULL
                AND (follow_up_target_kind IS NULL) = (follow_up_target_id IS NULL)
                AND (state <> 'waiting' OR follow_up_decision IS NULL)
                AND (state <> 'fired' OR follow_up_decision = 'fired')
                AND (
                    state <> 'dropped'
                    OR (
                        follow_up_decision = 'target_closed'
                        AND (end_reason IS NULL OR end_reason = 'target_closed')
                    )
                )
                AND (
                    state <> 'ended'
                    OR (
                        follow_up_decision IS NULL
                        AND end_reason IN ('user_stopped', 'fulfilled', 'unattainable')
                        AND ended_at IS NOT NULL
                    )
                )
                AND (
                    state IN ('ended', 'dropped', 'removed')
                    OR (
                        end_reason IS NULL
                        AND ended_at IS NULL
                        AND end_evidence IS NULL
                        AND end_alternatives IS NULL
                        AND end_report_uid IS NULL
                    )
                )
                AND (follow_up_decision IS DISTINCT FROM 'fired' OR follow_up_target_closed_at IS NULL)
            ELSE false
        END
    );

CREATE UNIQUE INDEX routines_occurrence_key_idx
    ON public.routines (keeper, occurrence_key)
    WHERE occurrence_key IS NOT NULL AND state <> 'removed';

CREATE INDEX routines_promised_report_due
    ON public.routines (promised_report_at, routine_id)
    WHERE kind IN ('routine', 'monitor')
      AND state IN ('on', 'watching')
      AND promised_report_at IS NOT NULL
      AND promised_reported_at IS NULL;
