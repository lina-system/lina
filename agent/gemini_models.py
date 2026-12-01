"""Gemini model-family rules that hold on any chat-completions route (Google's OpenAI-compatible
surface or a gateway such as magpie), keyed on the model id alone."""

from __future__ import annotations

import re


def bare_gemini_model_id(model: str) -> str:
    """Strip Gemini's own provider prefix from an aggregator-style model id."""
    name = (model or "").strip()
    for prefix in ("google/", "gemini/"):
        if name.lower().startswith(prefix):
            return name[len(prefix):].strip() or name
    return name


def _gemini_version(model: str) -> tuple[int, int]:
    """(major, minor) of a Gemini model id: ``gemini-4-argon`` -> (4, 0), ``google/gemini-3.8-flash`` ->
    (3, 8); (0, 0) for non-Gemini and unversioned ids (``gemini-flash-latest``, ``gemini-exp-1206``)."""
    match = re.match(r"gemini-(\d+)(?:\.(\d+))?", bare_gemini_model_id(model).lower())
    return (int(match.group(1)), int(match.group(2) or 0)) if match else (0, 0)


def gemini_uses_thinking_level(model: str) -> bool:
    """Gemini 3 and every later generation steer thinking with the ``thinkingLevel`` enum (``thinkingBudget``
    is deprecated there), as do the ``gemini-*-latest`` aliases, which Google hot-swaps to the newest
    release of each variant. A version-number gate, not a ``gemini-3`` prefix, so a new generation
    (``gemini-4-argon``) isn't silently treated as legacy."""
    bare = bare_gemini_model_id(model).lower()
    return (bare.startswith("gemini-") and bare.endswith("-latest")) or _gemini_version(bare) >= (3, 0)


def gemini_sampling_deprecated(model: str) -> bool:
    """Gemini 3.6+ (Gemini 4 Argon included) ignores ``temperature``/``top_p``/``top_k`` and Google
    slated them for removal; older families (2.x, 3.0-3.5) keep them."""
    return _gemini_version(model) >= (3, 6)
