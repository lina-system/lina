#!/usr/bin/env python3
"""Fail when the core's own model call could carry tools or run a loop (lina#113).

    python3 scripts/ci/check_core_calls.py [--root <checkout>]

The core makes one-shot model calls without tools: one request, one reply, no earlier answer sent back. Work that
needs tools or several turns runs on the engine (docs/core/engine.md). The core reaches a chat model through one
gate, `Magpie::complete` in core/src/platform/models/model/magpie.rs, and its refiners through `refine::ask`.

- endpoint: no file outside core/src/platform/models/model/ names a chat endpoint.
- tools: no file under core/src/platform/models/model/ names a tool field or an assistant or tool message.
- loop: no call of the gate sits in a loop of its own function (`loop`, `while`, `for`, or an iterator's closure),
  where a reply could go back in as the next request. The two reviewers can retry the same immutable request once.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from typing import NamedTuple

SRC = "core/src"
MODEL = f"{SRC}/platform/models/model/"
ENDPOINT = re.compile(r"chat/completions|/v1/messages|/responses\b")
TOOL_LITERALS = {"tools", "tool_choice", "functions", "function_call", "parallel_tool_calls", "assistant", "tool"}
GATE = re.compile(r"(?P<chat>\.\s*complete\s*\()|\bMagpie\s*::\s*complete\s*\(|"
                  r"\brefine\s*::\s*ask(?:_night)?\s*\(|(?<!fn )\bask_night\s*\(")
LOOP = re.compile(r"\b(?:loop|while|for)\b")
HEADER_TOKEN = re.compile(r"\w+|::|->|\S")
TYPE_PREFIX = re.compile(r"\s*(?:[&*]|'\w+|(?:mut|const|dyn)\b)")
CLOSURE_LOOP = re.compile(r"\.\s*(?:map|for_each|then|filter_map|flat_map|fold|try_for_each|try_fold)\s*\(")
FN = re.compile(r"\bfn\s+(\w+)")
REVIEWERS = {(f"{SRC}/application/evaluation/voice.rs", "ask"), (f"{SRC}/application/evaluation/grade.rs", "review")}


class Finding(NamedTuple):
    path: str
    line: int
    rule: str
    text: str


def blank(code: str, strings: bool = True) -> str:
    """The code with comments, and with `strings` the insides of string and char literals, turned to spaces."""
    out = list(code)
    i, n = 0, len(code)

    def clear(a: int, b: int) -> None:
        for k in range(a, b):
            if out[k] != "\n":
                out[k] = " "

    while i < n:
        if code.startswith("//", i):
            end = code.find("\n", i)
            end = n if end < 0 else end
            clear(i, end)
            i = end
        elif code.startswith("/*", i):
            end = code.find("*/", i + 2)
            end = n if end < 0 else end + 2
            clear(i, end)
            i = end
        elif (raw := re.match(r'r(#*)"', code[i:i + 20])) and not (i and (code[i - 1].isalnum() or code[i - 1] == "_")):
            close = '"' + raw.group(1)
            start = i + len(raw.group(0))
            end = code.find(close, start)
            end = n if end < 0 else end
            if strings:
                clear(start, end)
            i = end + len(close)
        elif code[i] == '"':
            j = i + 1
            while j < n and code[j] != '"':
                j += 2 if code[j] == "\\" else 1
            if strings:
                clear(i + 1, min(j, n))
            i = j + 1
        elif char := re.match(r"'(?:\\.[^']*|[^\\'])'", code[i:i + 12]):
            if strings:
                clear(i + 1, i + len(char.group(0)) - 1)
            i += len(char.group(0))
        else:
            i += 1
    return "".join(out)


def closing(code: str, start: int) -> int:
    """The index of the bracket that closes the one at `start`."""
    pairs = {"{": "}", "(": ")", "[": "]"}
    stack = []
    for k in range(start, len(code)):
        if code[k] in pairs:
            stack.append(pairs[code[k]])
        elif stack and code[k] == stack[-1]:
            stack.pop()
            if not stack:
                return k
    return len(code)


def loop_body(code: str, loop: re.Match[str]) -> int:
    pattern_end = "in" if loop.group() == "for" else None
    needs_value = loop.group() == "while"
    pending_blocks = 0
    type_depth = 0
    in_cast = False
    previous = ""
    pos = loop.end()
    while token := HEADER_TOKEN.search(code, pos):
        part = token.group()
        pos = token.end()
        if part in ";})]":
            break
        if part == "<" and (type_depth or in_cast or previous == "::"):
            type_depth += 1
        if part == "as":
            while prefix := TYPE_PREFIX.match(code, pos):
                pos = prefix.end()
            in_cast = True
        elif part != "::" and not part.isidentifier():
            in_cast = False
        previous = part
        if part == "{" and not type_depth and pattern_end is None and not needs_value:
            if not pending_blocks:
                return token.start()
            pending_blocks -= 1
        if part in "([{":
            pos = closing(code, token.start()) + 1
            needs_value = False
        elif type_depth:
            if part == ">":
                type_depth -= 1
            needs_value = False
        elif pattern_end:
            if part == pattern_end:
                pattern_end = None
                needs_value = True
        elif part == "let":
            pattern_end = "="
        elif part in ("if", "match"):
            pending_blocks += 1
            needs_value = True
        else:
            needs_value = part in "=!&|+-*/%^<>:" or part in ("else", "unsafe", "async", "move", "const", "loop")
    return len(code)


def loop_ranges(code: str) -> list[tuple[int, int]]:
    ranges = []
    for match in LOOP.finditer(code):
        if match.group(0) == "for":
            # `impl Trait for Type` and `for<'a>` are no loops.
            statement = code[max(code.rfind(";", 0, match.start()), code.rfind("}", 0, match.start()),
                                 code.rfind("{", 0, match.start())) + 1:match.start()]
            if statement.lstrip().startswith(("impl", "unsafe impl")) or code[match.end():].lstrip().startswith("<"):
                continue
        brace = loop_body(code, match)
        if brace < len(code):
            # A while condition runs on each pass. A for loop evaluates its iterator only once.
            start = match.start() if match.group() == "while" else brace
            ranges.append((start, closing(code, brace)))
    for match in CLOSURE_LOOP.finditer(code):
        paren = match.end() - 1
        ranges.append((paren, closing(code, paren)))
    return ranges


def function_at(code: str, at: int) -> str:
    name = ""
    for match in FN.finditer(code, 0, at):
        brace = code.find("{", match.end())
        semicolon = code.find(";", match.end())
        if brace < 0 or (0 <= semicolon < brace):
            continue
        if brace <= at <= closing(code, brace):
            name = match.group(1)
    return name


def magpie_signature(code: str, start: int) -> bool:
    i = start + 1
    while i < len(code) and code[i] != ")":
        if code[i] == ",":
            return code[i + 1:].lstrip().startswith(")")
        if code[i] in "({[":
            i = closing(code, i)
        i += 1
    return True


def fixed_retry(code: str, call: re.Match[str], start: int, end: int) -> bool:
    if not re.search(r"\bfor\s+_\s+in\s+0\s*\.\.\s*2\s*$", code[:start]):
        return False
    arg = code[call.end():closing(code, call.end() - 1)].rstrip().removesuffix(",").strip()
    if not arg.isidentifier():
        return False
    return len(re.findall(rf"\b{arg}\b", code[start:end])) == 1


def line_of(code: str, at: int) -> int:
    return code.count("\n", 0, at) + 1


def check_file(rel: str, text: str) -> list[Finding]:
    code, uncommented = blank(text), blank(text, strings=False)
    lines = text.splitlines()
    found = []
    if not rel.startswith(MODEL):
        for match in ENDPOINT.finditer(uncommented):
            at = line_of(text, match.start())
            found.append(Finding(rel, at, "endpoint", lines[at - 1].strip()))
    else:
        for match in re.finditer(r'"([a-z_]+)"', uncommented):
            if match.group(1) in TOOL_LITERALS:
                at = line_of(text, match.start())
                found.append(Finding(rel, at, "tools", lines[at - 1].strip()))
    ranges = loop_ranges(code)
    for match in GATE.finditer(code):
        loops = [(a, b) for a, b in ranges if a < match.start() < b]
        if not loops:
            continue
        if match["chat"] and not magpie_signature(code, match.end() - 1):
            continue
        function = function_at(code, match.start())
        if (match["chat"] and (rel, function) in REVIEWERS and len(loops) == 1
                and fixed_retry(code, match, *loops[0])):
            continue
        at = line_of(code, match.start())
        found.append(Finding(rel, at, "loop", f"fn {function}: {lines[at - 1].strip()}"))
    return found


WHY = {
    "endpoint": "a chat model is reached only through Magpie::complete in core/src/platform/models/model/magpie.rs",
    "tools": "a request of the core carries one system and one user text: no tools, no earlier answer",
    "loop": "a model call of the core is one request, never one of a loop that may send a reply back; "
            "work that needs several turns runs on the engine (docs/core/engine.md)",
}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    root = parser.parse_args().root
    src = root / SRC
    if not (src / "lib.rs").is_file():
        print(f"{SRC}/lib.rs is not there: this check reads the core's sources", file=sys.stderr)
        return 1
    found = []
    for path in sorted(src.rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        found += check_file(rel, path.read_text(encoding="utf-8"))
    for finding in found:
        print(f"{finding.path}:{finding.line}: {finding.rule}: {finding.text}", file=sys.stderr)
    for rule in sorted({finding.rule for finding in found}):
        print(f"{rule}: {WHY[rule]}", file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
