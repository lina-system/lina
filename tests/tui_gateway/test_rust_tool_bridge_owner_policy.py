"""In-memory policy tests for Rust tool bridge ownership."""

import pytest

from tui_gateway import rust_plan_input, server_requests
from tui_gateway.transport import Transport


def test_only_owner_dispatches_approval(monkeypatch: pytest.MonkeyPatch) -> None:
    owner, bystander = object(), object()
    resolved: list[dict[str, str] | None] = []

    def authorize_response(transport: Transport | None) -> bool:
        return transport is owner

    request = server_requests.ServerRequest(
        "synthetic",
        "approval",
        {},
        on_result=resolved.append,
        authorize_response=authorize_response,
    )
    monkeypatch.setattr(server_requests, "_open", {request.id: request})
    result = {"value": "synthetic-response"}
    response = {"id": request.id, "result": result}

    bystander_accepted = server_requests.resolve_response(response, bystander)
    assert resolved == []
    assert bystander_accepted is False

    assert server_requests.resolve_response(response, owner) is True
    assert resolved == [result]


def test_admission_rejects_schemas_including_terminal() -> None:
    allowed = {"type": "function", "function": {"name": "read_file"}}
    excluded = {"type": "function", "function": {"name": "terminal"}}

    assert rust_plan_input.admitted_tool_names([allowed]) == frozenset({"read_file"})
    assert rust_plan_input.admitted_tool_names([allowed, excluded]) == frozenset()
