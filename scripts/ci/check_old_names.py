#!/usr/bin/env python3
"""Fail when a name that gave way to a name of ARCHITECTURE.md comes back.

    python3 scripts/ci/check_old_names.py [--root <checkout>]

The old names are the store names of storage/postgres/renames.tsv and the rules below: the work machine program, the
header, the routes and API fields, the settings key, the module paths, engines other than lina-agent-runtime, and the
engine program's names before lina-agent-runtime. The engine's stored tool name stays lina-engine and is no old name.
Migrations that already ran, the changelog, release notes, the frozen ARCHITECTURE and MANIFESTO and the map itself
keep the old names. A file that must name one (the one-time moves and their tests) is listed in ALLOWED with why.

The word "channel" is held the same way: in docs, API descriptions and comments it names only an outside messenger of
the `channels` domain. The check reads words, not meaning. A known misuse (CHANNEL_MISUSE) fails everywhere it reads;
any other use must match a form of CHANNEL_FORMS, or be in a file of the domain itself (CHANNEL_HOMES) or a listed
exception (CHANNEL_EXCEPTIONS). So it cannot see a misuse in a listed form ("a channel message" about a queue), a bare
"channel" about something else in one of the domain's files, a name in code, a code span or a code fence, or text in
a string literal. Comments are found with one regular expression per language, not a parser.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path
from typing import NamedTuple

MAP = "storage/postgres/renames.tsv"
MIGRATIONS = "storage/postgres/migrations/"
# The last migration written with the old names. A later one is checked.
LAST_OLD_MIGRATION = 208
STORE_KINDS = {"table", "view", "sequence", "function", "type"}


class Rule(NamedTuple):
    kind: str
    pattern: re.Pattern[str]
    use: str
    # Path prefixes the rule does not read.
    skip: tuple[str, ...] = ()


RULES = [
    Rule("engine package", re.compile(r'@oh-my-pi/(?:pi-(?:agent(?:-core)?|ai|catalog|coding-agent|natives|utils|wire)|omptype)\b|"name"\s*:\s*"omp"'),
         "use lina-agent-runtime and its @lina-agent-runtime workspace packages"),
    Rule("engine variable", re.compile(r"\b(?:PI_NATIVES_DIR|OMP_NATIVE_CARGO_PROFILE)\b"),
         "use LINA_AGENT_RUNTIME_NATIVES_DIR or LINA_AGENT_RUNTIME_NATIVE_CARGO_PROFILE"),
    Rule("engine state", re.compile(r'''(?:\bstate|XDG_STATE_HOME)(?:/|["']?,\s*["'])(?:omp|lina-engine)\b'''),
         "the engine stores state under state/lina-agent-runtime"),
    Rule("runtime package", re.compile(r'@lina-engine\b|"name"\s*:\s*"lina-engine"'),
         "the workspace is lina-agent-runtime and its packages are @lina-agent-runtime/*"),
    Rule("runtime variable", re.compile(r"\bLINA_ENGINE(?:_[A-Z]+)*\b"),
         "the variables are LINA_AGENT_RUNTIME and LINA_AGENT_RUNTIME_*"),
    Rule("runtime program", re.compile(r"\bdist/lina-engine\b|\blina-engine (?:lina|--version)\b|<lina-engine>"
                                       r"|\blina-engine-(?:\$|<|\d)|(?<![\w-])/lina-engine\b(?!/test)"),
         "the program is lina-agent-runtime; lina-engine stays only as the stored tool name"),
    Rule("program", re.compile(r"lina-runner|lina_runner|LINA_RUNNER|runner_tools|runner_suite|serve/runner|(?i:\brunner protocol\b)"),
         "the program is lina-node (docs/core/nodes.md)"),
    Rule("worker", re.compile(r"lina-worker|lina_worker|LINA_WORKER|LINA Worker(?= \(| machines?\b| programs?\b| /)"),
         "a machine and its program are a node, lina-node; a LINA worker is a run in one of a node's slots"),
    Rule("header", re.compile(r"(?i)x-hermes-session-token"), "the header is X-Lina-Token"),
    Rule("route", re.compile(r"/api/lina/runner\b|/runner/(join|poll|runs|large-files)\b|/work/items\b|/work/settings\b|/api/lina/devices\b"),
         "the routes are /api/lina/node, /goals/items, /settings and /api/lina/nodes"),
    Rule("field", re.compile(r"\b(no_machine|MachinesView|RecordMachine|byMachine)\b"),
         "the API names a node: no_node, NodesView, RecordNode, byNode"),
    Rule("file", re.compile(r"\b(?:board|desk|goals|push|settings|talk|work)-client\.yaml\b|\bapi/nodes\.yaml\b|\bapi/runner\.yaml\b|\bcore/runner\.md\b|\bcore/work\.md\b|\bcore/brain\.md\b|\bwork-machines\.md\b"),
         "the files are api/{talk,goals,world,permissions,platform}.yaml, api/platform-node.yaml, core/nodes.md, core/goals.md and core/pages.md"),
    Rule("settings key", re.compile(r"devices\??\.workers\b"), "the settings key is devices.nodes"),
    Rule("module", re.compile(r"\b(crate|lina_core)::(work|brain|refine|policy|ask|keep|roster)\b"),
         "the module is under its domain: talk, goals, memory, world or permissions", ("agent-runtime/",)),
    # cognition-engine and world-engine are module names (docs/development/modules.md), Moirai and Cradle their aliases.
    Rule("engine", re.compile(r"(?i)\b(context|memory|brain|refine|refiner|goal|work|policy|dream) engine\b"
                              r"|(?i:\b(lachesis|clotho|atropos)\b)"),
         "the one runner is lina-agent-runtime and the engine modules are cognition-engine and world-engine; "
         "name the domain or the module", ("agent-runtime/",)),
    Rule("placeholder", re.compile(r"HERMES_SKILL_DIR|HERMES_SESSION_ID"),
         "a skill's placeholders are ${LINA_SKILL_DIR} and ${LINA_SESSION_ID}"),
    Rule("home", re.compile(r"\bHERMES_[A-Z]|\$\{?hermes_home\b|~/\.hermes\b|(?<![\w.])\.hermes/"),
         "the home is LINA_HOME (~/.lina)", ("agent-runtime/",)),
    Rule("agent folder", re.compile(r"\bprofiles/<|\bprofiles/\{|join\(\"profiles\"\)|\bprofile_roots\b|LINA_HOME/profiles\b"),
         "an agent's state is in LINA_HOME/agents/<agent>", ("agent-runtime/",)),
    Rule("events source", re.compile(r"VALUES \('work',|\bsource = 'work'|source === \"work\"|source: \"work\"|\"source\": \"work\""),
         "the goals domain's events carry source 'goals'"),
    Rule("tool field", re.compile(r"\b(invalid_runner|unknown_runner|NoRunner|MachineRunner)\b|machine-runner|of this runner\b|no runner of this name"),
         "a node's coding tool is a tool: the field tool, the list tools, invalid_tool and unknown_tool"),
    Rule("tier", re.compile(r"\btier-[23]\b"),
         "say proxy judgment for tier 2 and the approval floor for tier 3",
         ("agent-runtime/",)),
]
CHANNEL_USE = ("\"channel\" names only an outside messenger of the channels domain (docs/core/channels.md); name the thing "
               "itself, or say which messenger or \"outside channel\"")
# What the channels domain holds of a channel: "channel messages", "channel readers".
_HELD = (r"(?:accounts?|domain|exclusions?|exports?|extract\w*|handling|imports?|intake|items?|lines?|messages?|notices?"
         r"|pass(?:es)?|readers?|rooms?|rows?|search|sources?|stores?|tables?|text)\b")
# Other things the word gets used for. These fail in the domain's own files too. A word that is also a verb counts only
# before the singular: "update channels" may be an instruction.
CHANNEL_MISUSE = re.compile(
    r"(?i)\b(?:(?:notification|delivery|steering|side|event|control|data|ipc|frame|mpsc|oneshot|colou?r|alpha|rgb|audio)"
    r"[\s-]+channels?|(?:notice|push|release|update|note|steer|broadcast|watch)[\s-]+channel)\b(?![\s-]+" + _HELD + ")"
    r"|\bchannel[\s-]+(?:bridges?|release|presentation)\b"
)
# What the word may stand in outside the domain's files: what the domain holds, or which messenger is meant.
CHANNEL_FORMS = re.compile(
    r"(?i)\bchannels?[\s-]+" + _HELD +
    r"|\b(?:outside|external|public|connected|messenger|chat|discord|slack|telegram|kakaotalk|mail)[\s-]+channels?\b"
    r"|\bconversations?\s+or\s+(?:an?\s+)?channels?\b|\bhold\s+on\s+(?:its|the|a|that)\s+channel\b"
    r"|\bchannels?\s+(?:is|are|was|were)\s+held\b"
)
CHANNEL_WORD = re.compile(r"(?i)[\w./:<>{}$-]*channel[\w./:<>{}-]*")
# A name in code: a path, a file, a flag, a field, a type.
CHANNEL_NAME = re.compile(r"[_<{$]|::|^-|^/|\w\.\w|/.*/|[a-z]Channel|Channels?[A-Z]")
# The domain's own files, where the bare word is the messenger: a path that names it, and the readers of each messenger.
CHANNEL_HOMES = re.compile(r"(?i)channel|^core/src/memory/readers\b")
# Path prefixes that use the word otherwise on purpose, and why.
CHANNEL_EXCEPTIONS = {
    "agent-runtime/": "a forked tree with terms of its own: stream, IPC, event-bus, colour and model-output channels",
    "apps/web/tests/chat-layout.spec.ts": "the channels of a CSS colour",
    "toolbox/skills/recall/SKILL.md": "the chat and issue channels of whichever team the skill is used in",
}
# The last migration written before this rule. An applied migration never changes; a later one is checked.
LAST_MIGRATION_BEFORE_CHANNEL = 379

_C = r"//[^\n]*|/\*.*?\*/"
_LINE_STRINGS = r""""(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'"""
# Per language, strings (skipped) and comments (the group). The first to start wins, so neither is read inside the other.
_RUST = re.compile(r"""b?r(#*)".*?"\1|"(?:\\.|[^"\\])*"|'(?:\\.[^'\n]*|[^'\\\n])'|(?P<comment>""" + _C + ")", re.S)
_SCRIPT = re.compile(_LINE_STRINGS + r"|`(?:\\.|[^`\\])*`|(?P<comment>" + _C + ")", re.S)
_CODE = re.compile(_LINE_STRINGS + r"|(?P<comment>" + _C + ")", re.S)
_HASH = re.compile(_LINE_STRINGS + r"|(?P<comment>(?:(?<=\s)|^)#[^\n]*)", re.S | re.M)
_PYTHON = re.compile(r'(?P<comment>^[ \t]*[rR]?""".*?"""|#[^\n]*)|""".*?"""|\'\'\'.*?\'\'\'|' + _LINE_STRINGS, re.S | re.M)
_SQL = re.compile(r"'[^']*'|(?P<comment>--[^\n]*|/\*.*?\*/)", re.S)
_MARKUP = re.compile(r"(?P<comment><!--.*?-->)", re.S)
COMMENTS = {
    ".rs": _RUST, ".py": _PYTHON, ".sql": _SQL,
    **dict.fromkeys((".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs"), _SCRIPT),
    **dict.fromkeys((".swift", ".kt", ".kts", ".css", ".c", ".h", ".m"), _CODE),
    **dict.fromkeys((".sh", ".yml", ".yaml", ".toml", ".service", ".conf", "Dockerfile", "Makefile"), _HASH),
    **dict.fromkeys((".html", ".svg", ".xml", ".plist"), _MARKUP),
}
API = "contracts/openapi/"
# A description in an API file: quoted, inside a flow mapping, or the rest of the line and the deeper lines under it.
# A mapping or a list there is the schema of a property with that name, not text.
API_TEXT = re.compile(
    r"""(?:(?P<indent>^[ \t]*)(?P<dash>-[ ])?)?\b(?:description|summary|title):[ \t]*(?![ \t{\[]|\n[ \t]*[\w$"'-]+:\s)"""
    r"""(?P<text>'(?:[^']|'')*'|"(?:\\.|[^"\\])*"|"""
    r"""(?(indent)[^\n]*(?:\n(?:(?P=indent)(?(dash)[ ]{2})[ \t]+[^\n]*|[ \t]*(?=\n)))*|[^,}\n]*))""",
    re.M,
)
# The marks at the start of a comment's lines. They become spaces, so a phrase that wraps still reads as one.
LEADER = re.compile(r"(?m)^[ \t]*(?://[/!]?|/\*+!?|\*+(?!/)|#+|--|>)")

# Code in prose: a fence to its closing marks or the end, then a span inside one paragraph, and the target of a link.
FENCE = re.compile(r"^[ \t]*(?:(?:[-*+]|\d+[.)])[ \t]+)?(?P<marks>`{3,}(?=[^`\n]*$)|~{3,})[^\n]*(?:\n.*?^[ \t]*(?P=marks)[`~]*[ \t]*$|.*\Z)", re.M | re.S)
SPAN = re.compile(r"(?<!`)(?P<marks>`+)(?!`)(?:(?!\n[ \t]*\n).)+?(?<!`)(?P=marks)(?!`)|(?<=\])\([^()\s]*\)", re.S)

STORE_USE = "the store name is the one in the third column of " + MAP

# Paths no rule reads.
SKIPPED = re.compile(
    r"^(CHANGELOG\.md|.*/CHANGELOG\.md|changelog\.d/.*|docs/releases/.*|LICENSES/.*"
    r"|(?:docs/)?(?:ARCHITECTURE|MANIFESTO)(?:\.ko)?\.md"
    r"|.*\.lock|.*lock\.json|.*\.generated\.ts|storage/postgres/renames\.tsv"
    r"|scripts/ci/check_old_names\.py|tests/ci/test_check_old_names\.py)$"
)

# A file that names an old name on purpose: the kinds it may hold, and why.
ALLOWED = {
    # The rename script matches the old strings. Upgrades and their tests need the old path.
    "scripts/rename-engine.mjs": {
        "engine package", "engine variable", "engine state", "runtime package", "runtime variable", "runtime program",
    },
    "agent-runtime/lina/state.ts": {"engine state"},
    "agent-runtime/lina/test/state.test.ts": {"engine state", "runtime variable"},
    "agent-runtime/lina/test/legacy-natives.test.ts": {"engine variable", "runtime variable"},
    "docs/core/engine.md": {"engine state", "runtime variable"},
    # Launchers also pass the runtime's variables under their names before the rename, and the runtime reads them.
    "core/src/adapters/wire/pump.rs": {"runtime variable"},
    "core/src/permissions/policy.rs": {"runtime variable"},
    "core/src/platform/assets/skills.rs": {"runtime variable"},
    "core/tests/engine_local/wire.rs": {"runtime variable"},
    "services/browser/src/agent.ts": {"runtime variable"},
    "services/browser/test/agent.test.ts": {"runtime variable"},
    "agent-runtime/packages/utils/src/env.ts": {"runtime variable"},
    "agent-runtime/packages/utils/src/dirs.ts": {"runtime variable"},
    "agent-runtime/packages/natives/native/loader-state.js": {"runtime variable"},
    "docs/core/permissions.md": {"runtime variable"},
    # The module map says which names from before the rename stay, and names the document aliases of the modules.
    "docs/development/modules.md": {"engine state", "runtime variable"},
    # These notices and recorded token and session inputs retain the original text.
    "agent-runtime/packages/coding-agent/THIRD-PARTY-NOTICES.txt": {"engine package"},
    "agent-runtime/packages/natives/THIRD-PARTY-NOTICES.txt": {"engine package"},
    "agent-runtime/crates/natives/src/utok/claude/testdata/fixtures.json": {"engine package"},
    "agent-runtime/packages/ai/test/fixtures/harmony-leak-corpus.json": {"engine package"},
    "agent-runtime/packages/coding-agent/test/fixtures/before-compaction.jsonl": {"engine package"},
    "agent-runtime/packages/coding-agent/test/fixtures/large-session.jsonl": {"engine package"},
    # The node program moves the folder and the marker the earlier program wrote.
    "services/node/src/main.rs": {"program"},
    "services/node/src/skills.rs": {"program"},
    "core/tests/node_suite.rs": {"program"},
    "docs/core/nodes.md": {"program"},
    # The core refuses the earlier header.
    "core/tests/goals_suite/cors.rs": {"header"},
    # `migrate` moves its ledger from the old schema, and the tests write stores and reports of before the move.
    "core/src/main.rs": {"store"},
    # Before it goes back to an older release, the restore script reads that release's store.
    "deploy/server/install.sh": {"store"},
    "scripts/release/check_upgrade.sh": {"store"},
    "core/tests/memory_suite/migrate.rs": {"store", "settings key", "events source"},
    "core/tests/memory_suite/data_report.rs": {"store", "events source"},
    # The core moves each agent's folder once, and the notes say where it was.
    "core/src/world/folders.rs": {"agent folder"},
    "core/src/adapters/serve.rs": {"agent folder"},
    "docs/core/README.md": {"agent folder"},
    # The migration renames the events' source, and its test seeds the old one.
    "storage/postgres/migrations/0212_events_source_goals.sql": {"events source"},
    # An applied migration names the node table where it was, and 0220 moves the platform tables to public.
    "storage/postgres/migrations/0213_todo_default.sql": {"store"},
    "storage/postgres/migrations/0220_platform_tables.sql": {"store"},
    # These migrations and the upgrade fixture use the summary tree before its move to memory.
    "storage/postgres/migrations/0248_search_forgotten_lines.sql": {"store"},
    "storage/postgres/migrations/0311_embeddings_2048.sql": {"store"},
    "storage/postgres/migrations/0312_search_width_cast.sql": {"store"},
    "storage/postgres/migrations/0321_forget_source.sql": {"store"},
    "storage/postgres/migrations/0336_summary_tree.sql": {"store"},
    "core/tests/memory_suite/summaries.rs": {"store"},
    # These applied migrations name the channel tables and functions in memory, and 0384 moves them to channels.
    "storage/postgres/migrations/0254_channel_confirmation.sql": {"store"},
    "storage/postgres/migrations/0281_withdrawn_decisions.sql": {"store"},
    "storage/postgres/migrations/0282_todo_evidence.sql": {"store"},
    "storage/postgres/migrations/0283_intake.sql": {"store"},
    "storage/postgres/migrations/0285_channel_search.sql": {"store"},
    "storage/postgres/migrations/0292_contested_facts.sql": {"store"},
    "storage/postgres/migrations/0305_routine_outputs.sql": {"store"},
    "storage/postgres/migrations/0308_owner_report.sql": {"store"},
    "storage/postgres/migrations/0347_memory_holder_isolation.sql": {"store"},
    "storage/postgres/migrations/0351_forget_quoted_results.sql": {"store"},
    "storage/postgres/migrations/0380_channel_messages_long.sql": {"store"},
    "storage/postgres/migrations/0384_channel_records.sql": {"store"},
    # These applied migrations name affection, friendships and tastes in world, and 0461 moves them to memory.
    "storage/postgres/migrations/0345_world_friendships.sql": {"store"},
    "storage/postgres/migrations/0346_world_tastes.sql": {"store"},
    "storage/postgres/migrations/0358_world_bonds.sql": {"store"},
    "storage/postgres/migrations/0359_style_lines.sql": {"store"},
    "storage/postgres/migrations/0370_memory_inner_notes.sql": {"store"},
    "storage/postgres/migrations/0376_memory_inner_deriver.sql": {"store"},
    "storage/postgres/migrations/0418_world_held_moods.sql": {"store"},
    "storage/postgres/migrations/0419_world_unanswered_first_message.sql": {"store"},
    "storage/postgres/migrations/0420_world_bonds_outlive_their_source.sql": {"store"},
    "storage/postgres/migrations/0423_visit_reasons.sql": {"store"},
    "storage/postgres/migrations/0424_keep_settled_tastes.sql": {"store"},
    "storage/postgres/migrations/0425_taste_turns.sql": {"store"},
    "storage/postgres/migrations/0427_world_switch.sql": {"store"},
    "storage/postgres/migrations/0449_memory_inner_notes_outlive_their_source.sql": {"store"},
    "storage/postgres/migrations/0451_world_misreading_and_counted_silence.sql": {"store"},
    "storage/postgres/migrations/0453_memory_exclusions.sql": {"store"},
    "storage/postgres/migrations/0461_cognition_owns_affection.sql": {"store"},
    "core/tests/fixtures/affection_before_0461.sql": {"store"},
    "core/tests/memory_suite/affection_moves.rs": {"store"},
    # Dated research records say where these tables were when they were read.
    "docs/research/2166-long-term-behaviour.md": {"store"},
    "docs/research/2166-seed-and-rubric.md": {"store"},
    "docs/research/2188-worker-task-context.md": {"store"},
    # The upgrade notes name what an installed server still holds and what its clients still send.
    "docs/operations/upgrade-domain-names.md": {
        "program", "settings key", "header", "route", "agent folder", "events source", "tool field", "placeholder", "home",
    },
}


def store_rule(root: Path) -> Rule | None:
    """The old store names of the map, as one pattern."""
    names = set()
    for line in (root / MAP).read_text(encoding="utf-8").splitlines():
        fields = line.split("\t")
        if len(fields) >= 3 and fields[0] in STORE_KINDS and fields[1] != fields[2]:
            names.add(re.escape(fields[1].split("(")[0]))
    if not names:
        return None
    return Rule("store", re.compile(r"(?<![\w.])(" + "|".join(sorted(names)) + r")\b"), STORE_USE)


def skipped(path: str) -> bool:
    if path != "agent-runtime/bun.lock" and SKIPPED.match(path):
        return True
    if path.startswith(MIGRATIONS):
        number = path[len(MIGRATIONS):][:4]
        return number.isdigit() and int(number) <= LAST_OLD_MIGRATION
    return False


def prose(path: str, text: str) -> list[tuple[int, str]]:
    """The offset and text of what a reader reads in *path*: a doc whole, else its comments and API descriptions."""
    if path.endswith((".md", ".mdx")):
        return [(0, text)]
    name = path.rsplit("/", 1)[-1]
    pattern = COMMENTS.get(name[name.rfind("."):] if "." in name else name)
    if not pattern:
        return []
    parts = [(m.start("comment"), m.group("comment")) for m in pattern.finditer(text) if m.group("comment")]
    if path.startswith(API):
        parts += [(m.start("text"), m.group("text")) for m in API_TEXT.finditer(text)]
    # Line comments that follow each other are one text.
    joined: list[tuple[int, str]] = []
    for start, part in sorted(parts):
        if joined:
            end = joined[-1][0] + len(joined[-1][1])
            if start >= end and not text[end:start].strip() and text.count("\n", end, start) == 1:
                joined[-1] = (joined[-1][0], joined[-1][1] + text[end:start] + part)
                continue
        joined.append((start, part))
    return joined


def channel_misuses(path: str, text: str) -> list[tuple[int, str]]:
    """The line and words of each "channel" in *path*'s prose that no form, home or exception covers."""
    if path.startswith(tuple(CHANNEL_EXCEPTIONS)):
        return []
    if path.startswith(MIGRATIONS):
        number = path[len(MIGRATIONS):][:4]
        if number.isdigit() and int(number) <= LAST_MIGRATION_BEFORE_CHANNEL:
            return []
    home = CHANNEL_HOMES.search(path)
    found = {}
    for offset, part in prose(path, text):
        # Same length, so an offset still finds its line.
        part = LEADER.sub(lambda m: " " * len(m.group()), part)
        for code in (FENCE, SPAN):
            part = code.sub(lambda m: re.sub(r"[^\n]", "\0", m.group()), part)
        misuses = [m.span() for m in CHANNEL_MISUSE.finditer(part)]
        forms = [m.span() for m in CHANNEL_FORMS.finditer(part)]
        for word in CHANNEL_WORD.finditer(part):
            at = word.start() + word.group().lower().index("channel")
            misuse = next((span for span in misuses if span[0] <= at < span[1]), None)
            if not misuse and (home or CHANNEL_NAME.search(word.group().rstrip(".:"))
                               or any(start <= at < end for start, end in forms)):
                continue
            start, end = misuse or word.span()
            found[text.count("\n", 0, offset + at) + 1, " ".join(part[start:end].split())] = None
    return sorted(found)


def check(root: Path) -> list[str]:
    tracked = [p for p in subprocess.run(
        ["git", "ls-files", "-z"], cwd=root, capture_output=True, text=True, encoding="utf-8", check=True
    ).stdout.split("\0") if p]
    rules = list(RULES)
    if (root / MAP).is_file():
        store = store_rule(root)
        if store:
            rules.append(store)
    errors = []
    for path in tracked:
        if skipped(path):
            continue
        file = root / path
        if file.is_symlink() or not file.is_file():
            continue
        try:
            text = file.read_text(encoding="utf-8")
        except (UnicodeDecodeError, OSError):
            continue
        allowed = ALLOWED.get(path, set())
        for number, line in enumerate(text.splitlines(), 1):
            for rule in rules:
                if rule.kind in allowed or path.startswith(rule.skip):
                    continue
                found = rule.pattern.search(line)
                if found:
                    errors.append(f"{path}:{number}: old {rule.kind} name {found.group(0)!r}: {rule.use}")
        errors += [f"{path}:{number}: misused word {words!r}: {CHANNEL_USE}" for number, words in channel_misuses(path, text)]
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    errors = check(parser.parse_args().root)
    for error in errors:
        print(error, file=sys.stderr)
    if errors:
        print(
            f"\n{len(errors)} old name(s) or misused word(s). Use the new name. A file that must hold an old one (a one-time move or its "
            "test) goes in ALLOWED of scripts/ci/check_old_names.py with the reason, and one that needs \"channel\" for "
            "something else in CHANNEL_EXCEPTIONS.",
            file=sys.stderr,
        )
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
