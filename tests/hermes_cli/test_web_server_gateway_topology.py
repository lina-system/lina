"""Tests for the /api/status profile + gateway topology readout.

Covers the loopback-only ``profiles`` / ``gateway_mode`` / ``gateways`` fields
added to ``/api/status``: profile enumeration, single vs multiplex vs multiple
gateway detection, and per-platform port resolution.
"""

from pathlib import Path


import hermes_cli.web_server_gateway as _web_server_gateway
from hermes_cli.web_server_gateway import _collect_profile_gateway_topology, _profile_platform_ports


# ---------------------------------------------------------------------------
# _profile_platform_ports
# ---------------------------------------------------------------------------

class TestProfilePlatformPorts:
    def test_no_runtime_platforms_returns_empty(self, tmp_path):
        assert _profile_platform_ports(tmp_path, None) == {}
        assert _profile_platform_ports(tmp_path, {"platforms": {}}) == {}


    def test_top_level_platforms_wins_over_gateway_block(self, tmp_path):
        (tmp_path / "config.yaml").write_text(
            "gateway:\n  platforms:\n    webhook:\n      port: 1111\n"
            "platforms:\n  webhook:\n    port: 2222\n",
            encoding="utf-8",
        )
        runtime = {"platforms": {"webhook": {"state": "connected"}}}
        assert _profile_platform_ports(tmp_path, runtime) == {"webhook": 2222}


    def test_dead_platform_states_excluded(self, tmp_path):
        runtime = {
            "platforms": {
                "webhook": {"state": "fatal"},
                "api_server": {"state": "disconnected"},
                "msgraph_webhook": {"state": "connected"},
            }
        }
        assert _profile_platform_ports(tmp_path, runtime) == {"msgraph_webhook": 8646}


# ---------------------------------------------------------------------------
# _collect_profile_gateway_topology
# ---------------------------------------------------------------------------

def _patch_topology(monkeypatch, homes, running, runtimes):
    """Patch the topology collector's collaborators.

    ``homes``: list of (name, Path); ``running``: set of profile names with a
    live gateway; ``runtimes``: {name: runtime dict}.
    """
    import hermes_cli.profiles as profiles_mod
    import gateway.status as status_mod

    monkeypatch.setattr(profiles_mod, "profiles_to_serve", lambda multiplex, **kw: homes)
    monkeypatch.setattr(
        profiles_mod, "_check_gateway_running",
        lambda home: next(n for n, h in homes if h == home) in running,
    )
    by_path = {home / "gateway_state.json": runtimes.get(name) for name, home in homes}
    monkeypatch.setattr(
        status_mod, "read_runtime_status", lambda path=None: by_path.get(path)
    )


class TestCollectProfileGatewayTopology:
    def test_running_standalone_profile_is_in_topology(self, tmp_path, monkeypatch):
        from hermes_cli import profiles

        root = tmp_path / ".hermes"
        solo = root / "profiles" / "solo"
        solo.mkdir(parents=True)
        (solo / "config.yaml").write_text("gateway:\n  standalone: true\n")
        monkeypatch.setattr(Path, "home", lambda: tmp_path)
        monkeypatch.setenv("HERMES_HOME", str(root))
        monkeypatch.setattr(profiles, "_check_gateway_running", lambda home: home == solo)
        topo = _collect_profile_gateway_topology()
        assert "solo" in topo["profiles"]
        assert [g["profile"] for g in topo["gateways"]] == ["solo"]

    def test_no_gateways_running(self, tmp_path, monkeypatch):
        homes = [("default", tmp_path / "d"), ("coder", tmp_path / "c")]
        _patch_topology(monkeypatch, homes, running=set(), runtimes={})
        topo = _collect_profile_gateway_topology()
        assert topo["profiles"] == ["default", "coder"]
        assert topo["gateway_mode"] == "none"
        assert topo["gateways"] == []
        assert topo["profile_platforms"] == {}

    def test_collects_per_profile_platform_maps(self, tmp_path, monkeypatch):
        # Independent per-profile gateways (gateway_mode == "multiple") each
        # write their own gateway_state.json; the collector surfaces every
        # LIVE profile's raw platform map for the /api/status merge (OOF-3).
        # Entries must carry the current live process's writer identity.
        homes = [("default", tmp_path / "d"), ("coder", tmp_path / "c")]
        runtimes = {
            "default": {
                "platforms": {
                    "telegram": {
                        "state": "connected",
                        "writer_pid": 100,
                        "writer_start_time": 111,
                    }
                }
            },
            "coder": {
                "platforms": {
                    "discord": {
                        "state": "fatal",
                        "error_code": "duplicate_credential",
                        "writer_pid": 200,
                        "writer_start_time": 222,
                    }
                }
            },
        }
        _patch_topology(
            monkeypatch, homes, running={"default", "coder"}, runtimes=runtimes
        )
        identities = {tmp_path / "d": (100, 111), tmp_path / "c": (200, 222)}
        monkeypatch.setattr(
            _web_server_gateway,
            "_profile_gateway_writer_identity",
            lambda home, runtime: identities.get(home),
        )
        topo = _collect_profile_gateway_topology()
        assert topo["gateway_mode"] == "multiple"
        assert topo["profile_platforms"] == {
            "default": {
                "telegram": {
                    "state": "connected",
                    "writer_pid": 100,
                    "writer_start_time": 111,
                }
            },
            "coder": {
                "discord": {
                    "state": "fatal",
                    "error_code": "duplicate_credential",
                    "writer_pid": 200,
                    "writer_start_time": 222,
                }
            },
        }

    def test_stale_platform_entries_are_not_aggregated(self, tmp_path, monkeypatch):
        # Gateway startup preserves plain platform entries across restarts;
        # if the operator removed/disabled the platform and restarted, its
        # old fatal entry must not keep degrading fleet health.  Ownership
        # is exact (pid, start_time) equality with the live process — an
        # entry written by the PREVIOUS process moments before a fast
        # restart, a legacy entry with no writer identity, and a recycled
        # PID with a different start-time fingerprint are all excluded.
        homes = [("default", tmp_path / "d"), ("coder", tmp_path / "c")]
        runtimes = {
            "coder": {
                "platforms": {
                    # Near-boundary: written by the PRIOR process (pid 199)
                    # immediately before a fast restart. A wall-clock
                    # freshness window would admit this; identity must not.
                    "telegram": {
                        "state": "fatal",
                        "error_code": "duplicate_credential",
                        "updated_at": "2026-08-05T10:00:00.900000+00:00",
                        "writer_pid": 199,
                        "writer_start_time": 110,
                    },
                    # Legacy entry, no writer identity — fail closed.
                    "discord": {"state": "fatal"},
                    # Same PID recycled, different start-time fingerprint —
                    # a different process, not the live writer.
                    "slack": {
                        "state": "fatal",
                        "writer_pid": 200,
                        "writer_start_time": 110,
                    },
                    # Written by the current process — kept.
                    "signal": {
                        "state": "fatal",
                        "error_code": "duplicate_credential",
                        "writer_pid": 200,
                        "writer_start_time": 222,
                    },
                }
            },
        }
        _patch_topology(
            monkeypatch, homes, running={"coder"}, runtimes=runtimes
        )
        monkeypatch.setattr(
            _web_server_gateway,
            "_profile_gateway_writer_identity",
            lambda home, runtime: (200, 222),
        )
        topo = _collect_profile_gateway_topology()
        assert set(topo["profile_platforms"].get("coder", {})) == {"signal"}

    def test_a_stale_platform_entry_reports_no_port(self, tmp_path, monkeypatch):
        # The live case: a Feishu entry left "connected" by a gateway process from a week earlier
        # (the platform has since been removed) put its port into ``gateways[].ports`` beside the
        # ports the live gateway really binds. Ports follow the same writer-identity ownership as
        # the platform map: a port the current process does not bind is not reported.
        homes = [("default", tmp_path / "d")]
        runtimes = {
            "default": {
                "platforms": {
                    "api_server": {"state": "connected", "writer_pid": 200, "writer_start_time": 222},
                    "feishu": {"state": "connected", "writer_pid": 34105, "writer_start_time": 178945520374},
                }
            },
        }
        _patch_topology(monkeypatch, homes, running={"default"}, runtimes=runtimes)
        monkeypatch.setattr(
            _web_server_gateway,
            "_profile_gateway_writer_identity",
            lambda home, runtime: (200, 222),
        )
        topo = _collect_profile_gateway_topology()
        assert set(topo["gateways"][0]["ports"]) == {"api_server"}

    def test_no_live_process_means_no_aggregation(self, tmp_path, monkeypatch):
        # When the record's PID doesn't validate against a live gateway
        # process, nothing in it is current — the whole map is excluded.
        homes = [("coder", tmp_path / "c")]
        runtimes = {
            "coder": {
                "platforms": {
                    "telegram": {
                        "state": "fatal",
                        "writer_pid": 200,
                        "writer_start_time": 222,
                    }
                }
            },
        }
        _patch_topology(monkeypatch, homes, running={"coder"}, runtimes=runtimes)
        monkeypatch.setattr(
            _web_server_gateway,
            "_profile_gateway_writer_identity",
            lambda home, runtime: None,
        )
        topo = _collect_profile_gateway_topology()
        assert topo["profile_platforms"] == {}



    def test_enumeration_failure_degrades_gracefully(self, monkeypatch):
        import hermes_cli.profiles as profiles_mod

        def _boom(multiplex):
            raise RuntimeError("no profiles root")

        monkeypatch.setattr(profiles_mod, "profiles_to_serve", _boom)
        topo = _collect_profile_gateway_topology()
        assert topo == {
            "profiles": [],
            "gateway_mode": "unknown",
            "gateways": [],
            "profile_platforms": {},
        }


# ---------------------------------------------------------------------------
# /api/status wiring
# ---------------------------------------------------------------------------


