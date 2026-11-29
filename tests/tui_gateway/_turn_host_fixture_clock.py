"""Calendar used by the synthetic 20260101 sessions, independent of elapsed time."""

from datetime import UTC, datetime


def session_noon() -> datetime:
    from hermes_time import get_timezone

    return datetime(2026, 1, 1, 12, tzinfo=UTC).astimezone(get_timezone()).replace(
        year=2026, month=1, day=1, hour=12, minute=0,
    )


def install() -> None:
    import hermes_time

    hermes_time.now = session_noon
