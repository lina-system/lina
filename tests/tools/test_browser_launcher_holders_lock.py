"""The Windows holder lock (``tools/browser_launcher_holders.records_lock``) retries only lock contention, and only
for a bounded time: a lock leaked by a hung process fails the caller with a clear error instead of hanging it,
and any other ``msvcrt`` error surfaces at once."""

from __future__ import annotations

import errno

import pytest

from tools import browser_launcher_holders as holders


@pytest.mark.parametrize("code", sorted({errno.EACCES, errno.EDEADLK, getattr(errno, "EDEADLOCK", errno.EDEADLK)}))
def test_contention_is_retried_until_the_deadline_then_fails_naming_the_dir(code, tmp_path):
    busy = OSError(code, "locked by another process")
    assert holders.nt_lock_failure(busy, tmp_path, expired=False) is None
    failure = holders.nt_lock_failure(busy, tmp_path, expired=True)
    assert isinstance(failure, TimeoutError) and str(tmp_path) in str(failure)


@pytest.mark.parametrize("code", [errno.EBADF, errno.EINVAL, errno.EIO])
def test_any_other_lock_error_is_raised_at_once(code, tmp_path):
    broken = OSError(code, "not a contention")
    assert holders.nt_lock_failure(broken, tmp_path, expired=False) is broken

