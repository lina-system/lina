"""The lexical exchange worker uses the profile bound at request time."""

import subprocess
import sys

from hermes_constants import get_hermes_home, reset_hermes_home_override, set_hermes_home_override
from plugins.memory.lina import store_reader


def test_exchange_writes_request_under_calling_profile(tmp_path, monkeypatch):
    client = store_reader._Client()
    profiles_seen = []
    request = store_reader.Request(agent_id="synthetic", query="needle", sources=["agent"], limit=1,
                                   authors=None, speakers=None, disabled_sources=[], session_id=None)
    with subprocess.Popen([sys.executable, "-c", "input(); print('[]')"], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, bufsize=0) as proc:
        monkeypatch.setattr(client, "_start", lambda dsn, binary: proc)
        write = proc.stdin.write

        def write_request(payload):
            profiles_seen.append(get_hermes_home())
            return write(payload)

        monkeypatch.setattr(proc.stdin, "write", write_request)
        profile = tmp_path / "calling-profile"
        token = set_hermes_home_override(profile)
        try:
            assert client.request(request, "synthetic") == []
        finally:
            reset_hermes_home_override(token)
    assert profiles_seen == [profile]
