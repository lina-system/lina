"""Normalize local bridge batches before persistence and per-tool execution."""

from copy import deepcopy
import json

from agent.message_sanitization import coalesce_tool_call_id, deterministic_call_id, uniquify_tool_call_ids
from agent.transports.types import ToolCall
from tools.connectors import is_connector_name
from tools.connectors.gateway.config import MAX_CALLS_PER_DISPATCH
from tools.tool_search_catalog import TOOL_CALL_NAME
from tools.tool_search_validation import normalize_tool_call_entries


def expand_local_tool_batches(tool_calls: list) -> list:
    """Give every local entry the ordinary agent execution and persistence path.

    Registry-only batch dispatch loses the live agent's inline tools, guardrails,
    and per-server concurrency policy. Split the *new* assistant turn instead,
    before it is persisted; never rewrite an earlier conversation message.
    Connector-only batches keep their existing dispatcher and wire shape.
    """
    expanded = []
    for call in tool_calls:
        if call.function.name != TOOL_CALL_NAME:
            expanded.append(call)
            continue
        try:
            args = call.function.arguments
            entries, error = normalize_tool_call_entries(json.loads(args) if isinstance(args, str) else args)
        except (TypeError, ValueError, AttributeError):
            entries, error = [], True
        if (error or not 1 < len(entries) <= MAX_CALLS_PER_DISPATCH
                or all(is_connector_name(entry["name"]) for entry in entries)):
            # Leave malformed/oversized requests intact for the dispatcher's error.
            expanded.append(call)
            continue
        parent_id = coalesce_tool_call_id(call)
        for index, entry in enumerate(entries):
            arguments = json.dumps({"calls": [entry]}, ensure_ascii=False)
            if index == 0:
                child = deepcopy(call)
                child.function.arguments = arguments
            else:
                # A new entry must not inherit the parent's Responses item id or
                # provider signature. IDs are deterministic for stable replay.
                child = ToolCall(
                    id=deterministic_call_id(TOOL_CALL_NAME, parent_id + arguments, index),
                    name=TOOL_CALL_NAME, arguments=arguments,
                )
            expanded.append(child)
    uniquify_tool_call_ids(expanded)
    return expanded

