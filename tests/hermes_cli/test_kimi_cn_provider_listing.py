"""kimi-coding-cn keeps its own provider identity (distinct from kimi-coding)."""

import os
from unittest.mock import patch

from hermes_cli.model_switch import switch_model
from hermes_cli.providers import resolve_provider_full


# -- Only KIMI_CN_API_KEY set ------------------------------------------------


# -- Only KIMI_API_KEY set ---------------------------------------------------


# -- Both keys set -----------------------------------------------------------



# -- Both aliases deduped correctly ------------------------------------------



@patch.dict(os.environ, {
    "KIMI_API_KEY": "sk-intl-fake",
    "KIMI_CN_API_KEY": "sk-cn-fake",
}, clear=False)
def test_resolve_provider_full_preserves_kimi_cn_provider_identity():
    """Explicit kimi-coding-cn must not collapse to shared models.dev alias.

    Regression: resolve_provider_full('kimi-coding-cn') used normalize_provider(),
    which mapped both kimi-coding and kimi-coding-cn to the models.dev alias
    'kimi-for-coding'. That silently rewired CN users to the international
    endpoint and KIMI_API_KEY.
    """
    pdef = resolve_provider_full("kimi-coding-cn", None, None)
    assert pdef is not None
    assert pdef.id == "kimi-coding-cn"
    assert pdef.base_url == "https://api.moonshot.cn/v1"
    assert pdef.api_key_env_vars == ("KIMI_CN_API_KEY",)


