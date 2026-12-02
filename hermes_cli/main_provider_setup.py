"""``hermes model`` helpers: the API-key and reasoning-effort prompts, and the auxiliary task list.

Split out of ``hermes_cli/main.py``. Names that still live in main are imported lazily at call time.
"""

import contextlib

from typing import Optional
from hermes_cli.model_setup_flows_common import _ask, _radiolist, _say


# (task_key, display_name, short_description)
_AUX_TASKS: list[tuple[str, str, str]] = [
    ("vision", "Vision", "image/screenshot analysis"),
    ("compression", "Compression", "context summarization"),
    ("approval", "Approval", "smart command approval"),
    ("mcp", "MCP", "MCP tool reasoning"),
    ("title_generation", "Title generation", "session titles"),
    ("review", "Review", "/review reviewer subagent"),
    ("memory_query_rewrite", "Memory query rewrite", "memory retrieval queries"),
    ("tts_audio_tags", "TTS audio tags", "Gemini TTS tag insertion"),
    ("voice_chat", "Voice chat", "spoken voice-mode replies"),
    ("skills_hub", "Skills hub", "skills search/install"),
    ("triage_specifier", "Triage specifier", "kanban spec fleshing"),
    ("kanban_decomposer", "Kanban decomposer", "task decomposition"),
    ("profile_describer", "Profile describer", "auto profile descriptions"),
    ("curator", "Curator", "skill-usage review pass"),
    ("board_lines", "Board lines", "board card titles and status lines")]


def _all_aux_tasks() -> list[tuple[str, str, str]]:
    """Built-in aux tasks (in order) followed by plugin-registered ones
    (:meth:`hermes_cli.plugins.PluginContext.register_auxiliary_task`)."""
    tasks = list(_AUX_TASKS)
    # Plugin discovery failure must not break the aux task list.
    with contextlib.suppress(Exception):
        from hermes_cli.plugins import get_plugin_auxiliary_tasks
        for entry in get_plugin_auxiliary_tasks():
            tasks.append((entry["key"], entry["display_name"], entry["description"]))
    return tasks


_CANCELLED = object()


def _ask_index(prompt: str, count: int, *, echo_cancel: bool):
    """Numbered-menu input loop: 0-based index in ``range(count)``, ``None`` on blank,
    ``_CANCELLED`` on Ctrl-C/EOF (*echo_cancel* prints a blank line first)."""
    while True:
        try:
            val = input(prompt).strip()
            if not val:
                return None
            idx = int(val) - 1
            if 0 <= idx < count:
                return idx
            print(f"Please enter 1-{count}")
        except ValueError:
            print("Please enter a number")
        except (KeyboardInterrupt, EOFError):
            if echo_cancel:
                print()
            return _CANCELLED


# (mode value, label, description, accepted answers); "" = auto-detect
_CUSTOM_API_MODES = (
    ("", "Auto-detect", "Use Hermes URL heuristics; best for standard OpenAI-compatible endpoints.",
     ("1", "auto", "detect", "auto-detect")),
    ("chat_completions", "Chat Completions", "Use /chat/completions for standard OpenAI-compatible servers.",
     ("2", "chat", "chat_completions", "completions")))
_CUSTOM_API_MODE_ANSWERS = {answer: value for value, _, _, answers in _CUSTOM_API_MODES for answer in answers}


def _prompt_custom_api_mode_selection(base_url: str, current_api_mode: str = "") -> Optional[str]:
    """Prompt for a custom provider API mode: an explicit mode string, or None for auto-detect."""
    from hermes_cli.runtime_provider import _detect_api_mode_for_url
    detected_mode = _detect_api_mode_for_url(base_url)
    default_mode = str(current_api_mode or "").strip().lower() or detected_mode or ""

    _say("", "Select API compatibility mode:")
    for idx, (value, label, description, _answers) in enumerate(_CUSTOM_API_MODES, 1):
        markers = [m for m, hit in (("detected", value == detected_mode), ("current", value == default_mode)) if hit]
        suffix = f" [{' / '.join(markers)}]" if markers else ""
        _say(f"  {idx}. {label}{suffix}", f"     {description}")

    try:
        raw = input("Choice [1-3, Enter to keep current/detected]: ").strip().lower()
    except (KeyboardInterrupt, EOFError):
        print("\nCancelled.")
        raise

    if not raw:
        return default_mode or None
    if raw in _CUSTOM_API_MODE_ANSWERS:
        return _CUSTOM_API_MODE_ANSWERS[raw] or None
    print(f"Invalid API mode choice: {raw}. Falling back to auto-detect.")
    return None


def _prompt_reasoning_effort_selection(efforts, current_effort="", *, default_label=""):
    """Prompt for a reasoning effort. Returns a level, 'none', "" (only with *default_label*: the
    "use the provider default" row), or None to keep current."""
    deduped = list(dict.fromkeys(str(effort).strip().lower() for effort in efforts if str(effort).strip()))
    canonical_order = ("minimal", "low", "medium", "high", "xhigh", "max", "ultra")
    ordered = [effort for effort in canonical_order if effort in deduped]
    ordered.extend(effort for effort in deduped if effort not in canonical_order)
    if not ordered:
        return None

    def _label(effort):
        return f"{effort}  ← currently in use" if effort == current_effort else effort

    disable_label = "Disable reasoning"
    skip_label = "Skip (keep current)"
    # (return value, label) for the rows after the ladder; "" = provider default (aux tasks only).
    tail: list[tuple[Optional[str], str]] = [("none", disable_label)]
    if default_label:
        tail.append(("", default_label + ("  ← currently in use" if current_effort == "" else "")))
    tail.append((None, skip_label))
    tail_values = [v for v, _ in tail]
    if current_effort == "none":
        default_idx = len(ordered) + tail_values.index("none")
    elif current_effort in ordered:
        default_idx = ordered.index(current_effort)
    elif default_label and current_effort == "":
        default_idx = len(ordered) + tail_values.index("")
    elif "medium" in ordered:
        default_idx = ordered.index("medium")
    else:
        default_idx = 0

    n = len(ordered)
    rows = [_label(effort) for effort in ordered] + [label for _, label in tail]
    idx = _radiolist("Select reasoning effort:", rows, default_idx)
    if idx is not None:
        if idx < 0:
            return None
        print()
    else:
        print("Select reasoning effort:")
        for i, row in enumerate(rows, 1):
            print(f"  {i}. {row}")
        print()
        idx = _ask_index(f"Choice [1-{len(rows)}] (default: keep current): ", len(rows), echo_cancel=False)
        if idx is None or idx is _CANCELLED:
            return None
    if idx < n:
        return ordered[idx]
    return tail_values[idx - n]


def _model_choice_save_count() -> int:
    """Snapshot taken by ``select_provider_and_model`` before a flow runs (see below)."""
    from hermes_cli.auth_model_picker import model_choice_save_count
    return model_choice_save_count()


def _offer_reasoning_after_pick(model_before: str, saves_before: int) -> None:
    """Post-flow effort step for ``select_provider_and_model``, like the chat ``/model`` picker:
    the flow persists through ``_save_model_choice``, so whenever it saved a pick (or
    ``model.default`` changed) offer the effort, including a re-pick of the current model.
    Cancel / "No change." never prompts."""
    from hermes_cli.config import load_config
    model_cfg = load_config().get("model")
    if not isinstance(model_cfg, dict):
        return
    model = str(model_cfg.get("default") or "").strip()
    if not model or (model == model_before and _model_choice_save_count() == saves_before):
        return
    _prompt_main_reasoning_effort()


def _prompt_main_reasoning_effort() -> None:
    """The effort step after a ``hermes model`` pick: offer the full ladder and persist
    ``agent.reasoning_effort``; "Skip" leaves the current value alone."""
    from hermes_cli.config import load_config, save_config
    from hermes_cli.setup import _current_reasoning_effort, _set_reasoning_effort
    from hermes_constants import VALID_REASONING_EFFORTS
    selected = _prompt_reasoning_effort_selection(
        list(VALID_REASONING_EFFORTS), current_effort=_current_reasoning_effort(load_config()))
    if selected is None:
        return
    cfg = load_config()
    _set_reasoning_effort(cfg, selected)
    save_config(cfg)
    print("Reasoning disabled for this model." if selected == "none" else f"Reasoning effort set to: {selected}")


def _prompt_api_key(pconfig, existing_key: str, provider_id: str = "") -> tuple:
    """API-key entry for ``hermes setup`` / ``hermes model``: first-time entry, or [K]eep / [R]eplace /
    [C]lear when a key exists (a malformed paste is recoverable without editing ``.env``).
    Returns ``(resolved_key, abort)``; ``abort=True`` means the caller must ``return`` at once."""
    from hermes_cli.config import save_env_value
    key_env = pconfig.api_key_env_vars[0] if pconfig.api_key_env_vars else ""

    def _prompt_new_key() -> str:
        return _ask(f"{key_env} (or Enter to cancel): ", secret=True, cancel_msg="") or ""

    if not existing_key:
        print(f"No {pconfig.name} API key configured.")
        if not key_env:
            return "", True
        # magpie answers its own machine without a key, so Enter means "no key", not cancel.
        new_key = _ask(f"{key_env} (Enter for none): ", secret=True, cancel_msg="Cancelled.")
        if new_key is None:
            return "", True
        if not new_key:
            _say("No API key.", "")
            return "", False
        save_env_value(key_env, new_key)
        _say("API key saved.", "")
        return new_key, False

    # Already configured — offer K / R / C
    from hermes_cli.env_loader import format_secret_source_suffix
    source_suffix = format_secret_source_suffix(key_env) if key_env else ""
    print(f"  {pconfig.name} API key: {existing_key[:8]}... ✓{source_suffix}")
    if not key_env:
        # Nothing we can rewrite; just acknowledge and move on.
        print()
        return existing_key, False
    menu = "  [K]eep / [R]eplace / [C]lear (default K): "
    choice = _ask(menu, raw=True, cancel_msg="", on_cancel="k").lower()

    if choice.startswith("r"):
        new_key = _prompt_new_key()
        if not new_key:
            _say("  No change.", "")
            return existing_key, False
        save_env_value(key_env, new_key)
        _say("  API key updated.", "")
        return new_key, False
    if choice.startswith("c"):
        save_env_value(key_env, "")
        print(f"  API key cleared.  Re-run `hermes setup` to configure {pconfig.name} again.")
        return "", True
    # Keep (default, or any other input)
    print()
    return existing_key, False
