"""The lexical exchange worker uses the profile bound at request time."""

import subprocess
import sys

from hermes_constants import get_hermes_home, reset_hermes_home_override, set_hermes_home_override
from plugins.memory.lina import store_reader


def test_exchange_writes_request_under_calling_profile(tmp_path, monkeypatch):
    profiles_seen = []
    request = store_reader.Request(agent_id="synthetic", query="needle", sources=["agent"], limit=1,
                                   authors=None, speakers=None, disabled_sources=[], session_id=None)
    popen = subprocess.Popen

    def start(args, **kwargs):
        proc = popen([sys.executable, "-uc", "import sys\nfor line in sys.stdin: print('[]')"], **kwargs)
        write = proc.stdin.write

        def write_request(payload):
            profiles_seen.append(get_hermes_home())
            return write(payload)

        monkeypatch.setattr(proc.stdin, "write", write_request)
        return proc

    monkeypatch.setattr(subprocess, "Popen", start)
    client = store_reader._Client()
    profiles = [tmp_path / "first", tmp_path / "second"]
    try:
        for profile in profiles:
            token = set_hermes_home_override(profile)
            try:
                assert client.request(request, "synthetic", binary=sys.executable) == []
            finally:
                reset_hermes_home_override(token)
    finally:
        client.close()
    assert profiles_seen == profiles
