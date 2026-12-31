"""scripts/ci/check_old_names.py: a name that gave way to a name of ARCHITECTURE.md fails when it comes back, and so does a misused "channel"."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

from scripts.ci import check_old_names

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "ci" / "check_old_names.py"


def _env() -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    return env


def _git(repo: Path, *args: str) -> None:
    proc = subprocess.run(
        ["git", *args], cwd=repo, env=_env(), capture_output=True, text=True, encoding="utf-8",
        stdin=subprocess.DEVNULL, timeout=60, check=False,
    )
    assert proc.returncode == 0, (args, proc.stderr)


def _check(tmp_path: Path, files: dict[str, str]) -> subprocess.CompletedProcess[str]:
    root = tmp_path / "repo"
    root.mkdir()
    _git(root, "init", "-q", "-b", "main")
    for rel, text in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
        _git(root, "add", "--", rel)
    return subprocess.run(
        [sys.executable, str(SCRIPT), "--root", str(root)], cwd=root, env=_env(), capture_output=True, text=True,
        encoding="utf-8", timeout=60, check=False,
    )


@pytest.mark.parametrize(("page", "old"), [
    ("engine.md", "$LINA_AGENT_RUNTIME_HOME/state/omp"),
    ("permissions.md", "process.env.LINA_ENGINE_HOME"),
    ("README.md", "Skills live in `<home>/profiles/<agent>/skills`."),
])
def test_reintroduced_core_pages_have_no_legacy_exceptions(tmp_path: Path, page: str, old: str):
    path = f"docs/core/{page}"
    result = _check(tmp_path, {path: old})
    assert result.returncode == 1
    assert f"{path}:1: old " in result.stderr


def test_the_new_names_pass(tmp_path: Path):
    proc = _check(tmp_path, {
        "src/a.rs": 'const Q: &str = "SELECT name FROM public.nodes"; // lina-node polls /api/lina/node\n',
        "docs/a.md": "A LINA worker is a run in one of a node's slots. A web search engine is not ours.\n",
        "apps/a.ts": 'headers["X-Lina-Token"] = token; settings.devices?.nodes;\n',
        "src/tool.rs": 'r.tool = \'lina-engine\'; // the stored tool name; its program is dist/lina-agent-runtime\n',
        "docs/m.md": "Clotho, Lachesis and ATROPOS are the agent engines of Moirai. Pieria is the host, Icarus the runtime.\n"
                     "Atropos is the cognition engine (`cognition-engine`), and `psyche_lachesis` is a schema.\n",
        "agent-runtime/package.json": '{"name": "lina-agent-runtime"}\n',
        "src/run.ts": 'import { logger } from "@lina-agent-runtime/utils"; // LINA_AGENT_RUNTIME_HOME\n',
    })
    assert proc.returncode == 0, proc.stderr


@pytest.mark.parametrize(("line", "kind"), [
    ('const Q: &str = "SELECT name FROM work.machines";', "store"),
    ("SELECT name FROM goals.nodes", "store"),
    ("SELECT * FROM memory.channel_passes", "store"),
    ("SELECT work.machine_has(m, 'gpu')", "store"),
    ("Start lina-runner on the machine.", "program"),
    ("LINA Worker (`lina-node`) polls the core.", "worker"),
    ('headers["X-Hermes-Session-Token"] = token;', "header"),
    ('fetch("/api/lina/work/items")', "route"),
    ("if (run.no_machine) return;", "field"),
    ("See docs/api/work-client.yaml.", "file"),
    ("settings.devices?.workers ?? {}", "settings key"),
    ("use crate::work::RunId;", "module"),
    ("The memory engine keeps the pages.", "engine"),
    ("Atropos replaces the brain engine.", "engine"),
    ('import { Agent } from "@oh-my-pi/pi-agent-core";', "engine package"),
    ('import "@oh-my-pi/omptype";', "engine package"),
    ('"name": "omp"', "engine package"),
    ("process.env.PI_NATIVES_DIR", "engine variable"),
    ("OMP_NATIVE_CARGO_PROFILE: ci", "engine variable"),
    ("$LINA_AGENT_RUNTIME_HOME/state/omp", "engine state"),
    ('path.join(state, "omp")', "engine state"),
    ("$LINA_AGENT_RUNTIME_HOME/state/lina-engine", "engine state"),
    ('import { logger } from "@lina-engine/utils";', "runtime package"),
    ('{"name": "lina-engine"}', "runtime package"),
    ("process.env.LINA_ENGINE_HOME", "runtime variable"),
    ("LINA_ENGINE=$PWD/x cargo test", "runtime variable"),
    ("packages/coding-agent/dist/lina-engine --version", "runtime program"),
    ("lina-core serve --engine <lina-engine>", "runtime program"),
    ('name="lina-engine-$VERSION-macos-arm64"', "runtime program"),
    ("Copy ${HERMES_SKILL_DIR}/templates/notes.md.", "placeholder"),
    ("echo X=1 > $HERMES_HOME/.env", "home"),
    ("cat ~/.hermes/config.yaml", "home"),
    ('home.join("profiles").join(agent)', "agent folder"),
    ("Skills live in `<home>/profiles/<agent>/skills`.", "agent folder"),
    ("INSERT INTO public.events (source, kind, id) VALUES ('work', $1, $2)", "events source"),
    ('if (event.source === "work") refresh();', "events source"),
    ('Refusal::bad_request("invalid_runner", "x")', "tool field"),
    ("A tier-3 decision needs why.", "tier"),
    ("Notified by tier-2 `plan` decisions.", "tier"),
    ("What an agent's tier-3", "tier"),
    ("To-dos for tier-3 agent decisions.", "tier"),
    ("A `tier-3` decision needs why.", "tier"),
    ("Agent\u2019s tier-3 rests on it.", "tier"),
    ("Refuse a tier-3 entry without why.", "tier"),
    ("The tier-2 judgment reads the goal.", "tier"),
])
def test_an_old_name_fails_and_the_message_names_the_line(tmp_path: Path, line: str, kind: str):
    proc = _check(tmp_path, {"src/back.txt": f"fine\n{line}\n"})
    assert proc.returncode == 1, proc.stderr
    assert f"src/back.txt:2: old {kind} name" in proc.stderr


def test_tier_outside_goal_decisions_passes(tmp_path: Path):
    proc = _check(tmp_path, {"docs/a.md": "The tier-2 supplier ships parts.\nA tier-3 data centre.\n"})
    assert proc.returncode == 0, proc.stderr


def test_engine_lockfile_is_checked_and_notices_are_preserved(tmp_path: Path):
    old = '"@oh-my-pi/pi-ai": "catalog:"'
    proc = _check(tmp_path, {
        "agent-runtime/bun.lock": old,
        "LICENSES/ai-elements-NOTICE.txt": old,
        "agent-runtime/packages/natives/THIRD-PARTY-NOTICES.txt": old,
        "agent-runtime/package.json": '{"name":"lina-agent-runtime"}',
        "agent-runtime/src/run.ts": 'import "@lina-agent-runtime/ai";',
    })
    assert proc.returncode == 1
    assert "agent-runtime/bun.lock:1: old engine package name" in proc.stderr
    assert "agent-runtime/packages/natives/THIRD-PARTY-NOTICES.txt:1: old engine package name" in proc.stderr
    assert "2 old name(s)" in proc.stderr


def test_prompt_contract_can_check_every_historical_store_name():
    # The core prompt check loads the store rule only when its exported map is available.
    rows = (REPO / check_old_names.MAP).read_text(encoding="utf-8").splitlines()
    rule = check_old_names.store_rule(REPO)
    for row in rows:
        _, old, new = row.split("\t")
        assert rule.pattern.search(f"SELECT * FROM {old}"), old
        assert not rule.pattern.search(f"SELECT * FROM {new}"), new


def test_a_local_map_adds_names_without_replacing_history_or_banning_indexes(tmp_path: Path):
    proc = _check(tmp_path, {
        "storage/postgres/renames.tsv": (
            "function\twork.lookup(uuid, text)\tgoals.lookup\n"
            "index\twork.machines_pkey\tgoals.nodes_pkey\n"
        ),
        "src/a.sql": "SELECT work.lookup(id, name) FROM public.nodes;\nSELECT * FROM work.machines;\n"
                     "-- work.machines_pkey and work.machines_pkey_old\n",
    })
    assert proc.returncode == 1
    assert "src/a.sql:1: old store name 'work.lookup'" in proc.stderr
    assert "src/a.sql:2: old store name 'work.machines'" in proc.stderr
    assert "2 old name(s)" in proc.stderr


def test_only_the_sql_inventory_keeps_historical_store_names(tmp_path: Path):
    proc = _check(tmp_path, {
        "scripts/ci/domain_sql_names.txt": "world.tastes\nlina-runner\n",
        "core/tests/memory_suite/migrate.rs": 'sql("SELECT * FROM world.tastes");\n',
        "src/a.sql": "SELECT * FROM work.items;\nSELECT nextval('world.tastes_id_seq');\n",
    })
    assert proc.returncode == 1
    assert "domain_sql_names.txt:2: old program name" in proc.stderr
    assert "migrate.rs:1: old store name 'world.tastes'" in proc.stderr
    assert "src/a.sql:1: old store name 'work.items'" in proc.stderr
    assert "src/a.sql:2: old store name 'world.tastes_id_seq'" in proc.stderr
    assert "4 old name(s)" in proc.stderr


def test_what_already_ran_or_was_released_keeps_its_names(tmp_path: Path):
    old = "ALTER TABLE work.machines RENAME TO nodes; -- lina-runner\n"
    proc = _check(tmp_path, {
        "storage/postgres/migrations/0207_nodes.sql": old,
        "CHANGELOG.md": old,
        "changelog.d/627.md": old,
        "docs/releases/v0.0.1.md": old,
        "ARCHITECTURE.md": old,
        "docs/ARCHITECTURE.md": old,
        "docs/MANIFESTO.ko.md": old,
    })
    assert proc.returncode == 0, proc.stderr


def test_a_migration_written_after_the_move_is_checked(tmp_path: Path):
    proc = _check(tmp_path, {"storage/postgres/migrations/0209_next.sql": "ALTER TABLE work.machines ADD COLUMN note text;\n"})
    assert proc.returncode == 1
    assert "storage/postgres/migrations/0209_next.sql:1: old store name 'work.machines'" in proc.stderr


def test_the_names_that_replaced_the_old_ones_pass(tmp_path: Path):
    proc = _check(tmp_path, {
        "src/a.rs": 'home.join("agents").join(agent); VALUES (\'goals\', $1, $2); Refusal::bad_request("invalid_tool", "x")\n',
        "src/b.md": "Copy ${LINA_SKILL_DIR}/x. A proxy judgment, the approval floor. `$LINA_HOME/.env`. Tier 3 of the plan.\n",
        "agent-runtime/c.ts": "LLAMA_3_1_8B_HERMES_3 = 176; HERMES = 2; profiles/<name>\n",
    })
    assert proc.returncode == 0, proc.stderr


def test_a_listed_file_may_hold_only_the_kinds_it_is_listed_for(tmp_path: Path):
    moved = 'home.join(".lina-runner")\n'
    assert _check(tmp_path, {"services/node/src/main.rs": moved}).returncode == 0
    (tmp_path / "b").mkdir()
    proc = _check(tmp_path / "b", {"services/node/src/main.rs": moved + 'get("x-hermes-session-token")\n'})
    assert proc.returncode == 1
    assert "main.rs:2: old header name" in proc.stderr and "main.rs:1" not in proc.stderr


@pytest.mark.parametrize(("path", "text", "line", "words"), [
    ("docs/a.md", "# Push\n\nEvery notification channel obeys it.\n", 3, "notification channel"),
    ("docs/a.md", "Send it once through a permitted channel.\n", 1, "channel."),
    ("contracts/openapi/a.yaml", "get:\n  description: Rows for channel bridges.\n", 2, "channel bridges"),
    ("contracts/openapi/a.yaml", "get: {description: 'Rows for channel bridges.', x: 1}\n", 1, "channel bridges"),
    ("src/a.rs", "fn a() {}\n/// Kept until the release\n/// channel closes.\n", 3, "release channel"),
    ("src/a.ts", "const a = 1; /* the event channel */\n", 1, "event channel"),
    ("src/a.py", "a = 1  # the event channel\n", 1, "event channel"),
    ("storage/postgres/migrations/0380_a.sql", "-- The event channel.\n", 1, "event channel"),
    # A backtick in a fence hides nothing after it, nor does an open one past its paragraph.
    ("docs/a.md", "```sh\necho `date`\n```\n\nThe event channel.\n\n```sh\nls\n```\n", 5, "event channel"),
    ("docs/a.md", "An open ` mark.\n\nThe event channel and `code`.\n", 3, "event channel"),
    ("contracts/openapi/a.yaml", "- description: Events\n    of the channel\n  name: channel\n", 2, "channel"),
    # The domain's own files hold the bare word, not a known misuse.
    ("docs/core/channels.md", "The channel bridges read it.\n", 1, "channel bridges"),
])
def test_channel_for_something_else_fails(tmp_path: Path, path: str, text: str, line: int, words: str):
    proc = _check(tmp_path, {path: text})
    assert proc.returncode == 1, proc.stderr
    assert f"{path}:{line}: misused word {words!r}" in proc.stderr
    assert proc.stderr.count(": misused word ") == 1, proc.stderr


def test_channel_for_an_outside_messenger_passes(tmp_path: Path):
    proc = _check(tmp_path, {
        "docs/a.md": "A channel message from a Slack channel. The `channels` domain, `channels.passes` and "
                     "[it](core/channels.md) or [there](ci.md#the-word-channel). Delivery to public channels asks first.\n",
        "docs/core/channels.md": "Each channel has rooms.\n",
        "contracts/openapi/a.yaml": "  /channels/intake:\n    description: Intake of channel messages.\n    channel: {type: string}\n",
        "src/a.rs": "// Runs one pass of each channel reader.\n",
    })
    assert proc.returncode == 0, proc.stderr


def test_channel_in_code_is_not_prose(tmp_path: Path):
    proc = _check(tmp_path, {
        "src/a.rs": 'let (tx, rx) = oneshot::channel(); let url = "https://x/ // the event channel"; // ChannelReader\n',
        "src/a.ts": "const channel = `// the event channel`;\n",
    })
    assert proc.returncode == 0, proc.stderr


def test_channel_in_a_fence_or_an_api_schema_is_not_prose(tmp_path: Path):
    proc = _check(tmp_path, {
        "docs/a.md": "```rust\nlet channel = `x`;\n```\n\n- ~~~\n  the event channel\n  ~~~\n\n``a ` channel``\n",
        "contracts/openapi/a.yaml": "a: {title: {type: string, enum: [channel, mail]}}\n"
                                    "title:\n  type: object\n  properties:\n    channel: {type: string}\n",
    })
    assert proc.returncode == 0, proc.stderr


def test_a_listed_exception_may_use_channel_otherwise(tmp_path: Path):
    text = "The event channel.\n"
    proc = _check(tmp_path, {
        "agent-runtime/docs/a.md": text,
        "CHANGELOG.md": text,
        "docs/ARCHITECTURE.md": text,
        "storage/postgres/migrations/0379_a.sql": "-- " + text,
    })
    assert proc.returncode == 0, proc.stderr
