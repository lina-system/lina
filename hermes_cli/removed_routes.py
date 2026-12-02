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
    # #1284: every provider account but magpie. ``nous`` stays only as an identity, never a model route.
    "nous": ("nous-portal", "nousresearch"),
    "openrouter": ("or", "open-router"),
    "qwen-oauth": ("qwen-portal", "qwen-cli"),
    "gemini": ("google", "google-gemini", "google-ai-studio"),
    "zai": ("glm", "z-ai", "z.ai", "zhipu"),
    "kimi-coding": ("kimi", "kimi-for-coding", "moonshot"),
    "kimi-coding-cn": ("kimi-cn", "moonshot-cn"),
    "stepfun": ("step", "stepfun-coding-plan"),
    "arcee": ("arcee-ai", "arceeai"),
    "gmi": ("gmi-cloud", "gmicloud"),
    "actual": ("actual-computer", "actualcomputer", "aci"),
    "minimax": (),
    "minimax-cn": ("minimax-china", "minimax_cn"),
    "alibaba": ("dashscope", "aliyun", "qwen", "alibaba-cloud"),
    "alibaba-coding-plan": ("alibaba_coding", "alibaba-coding", "alibaba_coding_plan"),
    "deepseek": ("deep-seek",),
    "xai": ("x-ai", "x.ai", "grok"),
    "nvidia": ("nim", "nvidia-nim", "build-nvidia", "nemotron"),
    "ai-gateway": ("aigateway", "vercel", "vercel-ai-gateway"),
    "opencode-zen": ("opencode", "zen"),
    "opencode-go": ("go", "opencode-go-sub"),
    "kilocode": ("kilo", "kilo-code", "kilo-gateway"),
    "huggingface": ("hf", "hugging-face", "huggingface-hub"),
    "xiaomi": ("mimo", "xiaomi-mimo"),
    "tencent-tokenhub": ("tencent", "tokenhub", "tencent-cloud", "tencentmaas"),
    "ollama-cloud": ("ollama_cloud",),
    "commandcode": (),
    "fireworks": ("fireworks-ai", "fw"),
    "upstage": ("solar",),
    "nebius-token-factory": ("nebius", "nebius-tokenfactory", "nebius-tf", "token-factory", "tokenfactory"),
    "novita": ("novita-ai", "novitaai"),
    "deepinfra": (),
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


def is_removed_provider(provider: Any) -> bool:
    return _key(provider) in _REMOVED_PROVIDER_NAMES


def removed_route_message(*, provider: Any = None, api_mode: Any = None, model_cfg: Optional[dict] = None) -> str:
    """The one-line error for a removed provider name, api_mode (the argument or ``model.api_mode``) or
    ``model.*`` key, else ``""``."""
    cfg = model_cfg if isinstance(model_cfg, dict) else {}
    modes = [mode for mode in (_key(api_mode), _key(cfg.get("api_mode"))) if mode in REMOVED_API_MODES]
    keys = [key for key in REMOVED_MODEL_KEYS if key in cfg]
    if is_removed_provider(provider):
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
