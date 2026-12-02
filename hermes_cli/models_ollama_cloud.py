"""Ollama Cloud (ollama.com): the native ``/api/show`` thinking-capability probe its reasoning gate
reads."""

from __future__ import annotations

from typing import Optional


def ollama_model_supports_thinking(
    model: str,
    base_url: Optional[str],
    api_key: Optional[str] = None,
    timeout: float = 5.0,
) -> Optional[bool]:
    """Tri-state: True if an Ollama Cloud model advertises ``thinking`` in native
    ``/api/show`` ``capabilities`` (authoritative; OpenAI-compat ``/v1/models`` omits it), False
    when the probe succeeded without it, None when it failed (caller treats as "don't emit")."""
    import httpx

    server_url = (base_url or "").strip().rstrip("/")
    server_url = server_url.removesuffix("/v1")
    bare_model = _strip_ollama_cloud_suffix((model or "").strip())
    if not server_url or not bare_model:
        return None

    from agent.command_token_source import materialize_probe_api_key
    token = materialize_probe_api_key(api_key)
    try:
        with httpx.Client(timeout=timeout, headers={"Authorization": f"Bearer {token}"} if token else {}) as client:
            resp = client.post(f"{server_url}/api/show", json={"name": bare_model})
            if resp.status_code != 200:
                return None
            caps = resp.json().get("capabilities")
            if isinstance(caps, list):
                return "thinking" in caps
    except Exception:
        return None
    return None


def _strip_ollama_cloud_suffix(model_id: str) -> str:
    """Strip the ``:cloud`` / ``-cloud`` suffix from an Ollama Cloud id (``/api/show`` takes bare ids)."""
    for suffix in (":cloud", "-cloud"):
        if model_id.endswith(suffix):
            return model_id[: -len(suffix)]
    return model_id

