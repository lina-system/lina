"""Name a callable API key's credential source without calling it.

A callable ``api_key`` mints a bearer on first use (a custom provider's ``key_cmd``). Display
paths (``/config``, the agent's key banner) must say which kind it is, but calling it would mint a
token just to mask it. A key provider declares its source in an attribute; display reads it through
one source-to-label table. An untagged callable gets a neutral label, never another vendor's name.
"""

from __future__ import annotations

from typing import Any, Optional

KEY_CMD = "key-cmd"

# Attribute read with getattr only: reading it never invokes the callable.
SOURCE_ATTR = "hermes_credential_source"

# Credential source -> i18n key. Both display surfaces resolve labels here.
SOURCE_LABEL_KEYS = {
    KEY_CMD: "cli.config.key_cmd_token",
}
UNKNOWN_LABEL_KEY = "cli.config.token_provider"


def credential_source(key: Any) -> Optional[str]:
    """The source tag of a callable key, or None (string keys and untagged callables)."""
    if isinstance(key, str) or not callable(key):
        return None
    source = getattr(key, SOURCE_ATTR, None)
    return source if isinstance(source, str) else None


def credential_label(key: Any) -> Optional[str]:
    """Translated label for a callable key's source (neutral when untagged); None for a non-callable."""
    if isinstance(key, str) or not callable(key):
        return None
    from agent.i18n import t

    return t(SOURCE_LABEL_KEYS.get(credential_source(key) or "", UNKNOWN_LABEL_KEY))
