"""Model routes LINA removed. magpie is the only one, so a config that still names a removed provider,
api_mode or config key fails at start with one line instead of quietly falling through to chat completions."""

from __future__ import annotations

from typing import Any, Optional

from hermes_cli.auth_constants import AuthError

# Removed provider id -> the aliases it answered to.
REMOVED_PROVIDERS: dict[str, tuple[str, ...]] = {
    "openai-codex": ("codex", "openai_codex", "chatgpt", "chatgpt-codex"),
    "anthropic": ("claude", "claude-oauth", "claude-code"),
    "bedrock": ("aws", "aws-bedrock", "amazon-bedrock", "amazon"),
    "vertex": ("google-vertex", "vertex-ai", "gcp-vertex", "vertexai"),
    "azure-foundry": ("azure", "azure-ai-foundry", "azure-ai"),
    "copilot-acp": ("github-copilot-acp", "copilot-acp-agent"),
    "lmstudio": ("lm-studio", "lm_studio"),
    "ollama": (),
    "llamacpp": ("llama.cpp", "llama-cpp"),
    "opencode-free": ("free", "opencode_free"),
}
_REMOVED_PROVIDER_NAMES = frozenset(REMOVED_PROVIDERS).union(*REMOVED_PROVIDERS.values())

# Removed transports, with the spellings config accepted for them.
REMOVED_API_MODES = frozenset({
    "codex_responses", "responses", "openai_responses", "openai-responses",
    "codex_app_server",
    "anthropic_messages", "anthropic", "anthropic-messages", "messages",
    "bedrock_converse", "bedrock", "bedrock-converse",
})

REMOVED_MODEL_KEYS = ("openai_runtime",)


def _key(value: Any) -> str:
    return str(value or "").strip().lower()


def removed_route_message(*, provider: Any = None, api_mode: Any = None, model_cfg: Optional[dict] = None) -> str:
    """The one-line error for a removed provider name, api_mode (the argument or ``model.api_mode``) or
    ``model.*`` key, else ``""``."""
    cfg = model_cfg if isinstance(model_cfg, dict) else {}
    modes = [mode for mode in (_key(api_mode), _key(cfg.get("api_mode"))) if mode in REMOVED_API_MODES]
    keys = [key for key in REMOVED_MODEL_KEYS if key in cfg]
    if _key(provider) in _REMOVED_PROVIDER_NAMES:
        what = f"Provider '{_key(provider)}'"
    elif modes:
        what = f"api_mode '{modes[0]}'"
    elif keys:
        what = f"Config key model.{keys[0]}"
    else:
        return ""
    return (f"{what} was removed: LINA reaches models only through magpie. In config.yaml set "
            "model.provider: magpie and model.default to a model id from magpie's /v1/models.")


def raise_if_removed(*, provider: Any = None, api_mode: Any = None, model_cfg: Optional[dict] = None) -> None:
    if message := removed_route_message(provider=provider, api_mode=api_mode, model_cfg=model_cfg):
        raise AuthError(message, provider=_key(provider), code="invalid_provider")
