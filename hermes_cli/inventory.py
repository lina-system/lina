"""Provider/model inventory — shared substrate for the dashboard ``/api/model/options``, the TUI
``model.options``/``model.save_key`` RPC handlers, and the interactive picker."""

from __future__ import annotations

from dataclasses import dataclass, replace
from typing import Any, Optional


@dataclass(frozen=True)
class ConfigContext:
    """Disk-config snapshot (``load_picker_context()``); the TUI overlays live agent state via
    ``with_overrides()``."""

    current_provider: str
    current_model: str
    current_base_url: str
    user_providers: dict
    custom_providers: list

    def with_overrides(
        self, *, current_provider: Optional[str] = None, current_model: Optional[str] = None,
        current_base_url: Optional[str] = None,
    ) -> ConfigContext:
        """Copy with TRUTHY overrides applied: the TUI reads agent attributes that may be empty strings
        before an agent is spawned — empties must not clobber the disk-config values."""
        overrides = (("current_provider", current_provider), ("current_model", current_model),
                     ("current_base_url", current_base_url))
        kw = {k: v for k, v in overrides if v}
        return replace(self, **kw) if kw else self


def load_picker_context() -> ConfigContext:
    """Load the disk-config snapshot every consumer needs."""
    from hermes_cli.config import (
        coerce_provider_id, get_compatible_custom_providers, load_config, stringify_provider_map,
    )
    cfg = load_config()
    model_cfg = cfg.get("model", {})
    if isinstance(model_cfg, dict):
        # YAML parses unquoted scalars as int (`provider: 2070`); keep strings so picker/options
        # paths never call `.strip()` on an int.
        current_model = str(model_cfg.get("default", model_cfg.get("name", "")) or "")
        current_provider = coerce_provider_id(model_cfg.get("provider", ""))
        current_base_url = str(model_cfg.get("base_url", "") or "")
    else:  # config.model can be a bare string in older configs
        current_model, current_provider, current_base_url = (str(model_cfg) if model_cfg else ""), "", ""
    return ConfigContext(
        current_provider=current_provider, current_model=current_model, current_base_url=current_base_url,
        user_providers=stringify_provider_map(cfg.get("providers")),
        custom_providers=get_compatible_custom_providers(cfg),
    )


def _slug(row: dict) -> str:
    return str(row.get("slug") or "").strip().lower()


def _without_slug(rows: list[dict], slug: str) -> list[dict]:
    return [r for r in rows if _slug(r) != slug]


# ─── Public: payload builder ────────────────────────────────────────────


def build_models_payload(
    ctx: ConfigContext, *, explicit_only: bool = False, include_unconfigured: bool = False,
    picker_hints: bool = False, canonical_order: bool = False,
    capabilities: bool = False, featured: bool = False, force_fresh_nous_tier: bool = False,
    refresh: bool = False, probe_custom_providers: bool = True, probe_current_custom_provider: bool = False,
    for_picker: bool = False, max_models: int | None = None, non_blocking_catalogs: bool = False,
    fast_custom_probe: bool | None = None,
) -> dict:
    """Build the ``{providers, model, provider}`` shape every consumer needs. ``explicit_only`` keeps
    only providers the user explicitly configured — hides ambient/auto-seeded credentials from
    desktop chat pickers. ``non_blocking_catalogs``: provider catalogs come from the disk cache only — a degraded provider
    cannot stall the response (GUI picker opens). ``fast_custom_probe`` overrides the
    custom-endpoint discovery budget ``for_picker`` otherwise implies (1.5s vs 5s) — ``None`` keeps
    the coupling, ``False`` retains the full 5s budget (#103843)."""
    from hermes_cli.model_switch import list_authenticated_providers

    rows = list_authenticated_providers(
        current_provider=ctx.current_provider, current_base_url=ctx.current_base_url,
        current_model=ctx.current_model, user_providers=ctx.user_providers,
        custom_providers=ctx.custom_providers, force_fresh_nous_tier=force_fresh_nous_tier,
        max_models=max_models, refresh=refresh, probe_custom_providers=probe_custom_providers,
        probe_current_custom_provider=probe_current_custom_provider, for_picker=for_picker,
        non_blocking_catalogs=non_blocking_catalogs, fast_custom_probe=fast_custom_probe,
    )

    moa_row = _moa_provider_row(ctx.current_provider)
    if moa_row is not None:
        rows = [moa_row] + _without_slug(rows, "moa")

    if explicit_only:
        rows = _filter_explicit_provider_rows(rows, ctx)
        # If the current provider lost its credential, list_authenticated_providers() omits it; keep
        # that one row so the UI shows the saved selection + a re-auth affordance instead of appearing
        # to jump providers.
        rows = list(rows) + _append_unconfigured_rows(rows, ctx, current_only=True)

    # A local proxy serving a model also in an aggregator's catalog would show under both, and picking
    # the aggregator row silently breaks the call — aggregators only list models no specific provider has.
    _strip_aggregator_overlaps(rows)

    if include_unconfigured:
        rows = list(rows) + _without_slug(_append_unconfigured_rows(rows, ctx), "moa")
    if picker_hints:
        _apply_picker_hints(rows)
    if canonical_order:
        rows = _reorder_canonical(rows)
    if capabilities:
        _apply_capabilities(rows)
    if featured:
        _apply_featured(rows)
    _apply_custom_aliases(rows)
    from hermes_cli.models_validate import drop_unofferable_model_ids

    drop_unofferable_model_ids(rows)

    return {"providers": rows, "model": ctx.current_model, "provider": ctx.current_provider}


def _strip_aggregator_overlaps(rows: list[dict]) -> None:
    """Drop models from TRUE routing aggregators (OpenRouter, custom:* proxies) that a user-defined
    provider also serves. The is_user_defined guard matters: is_routing_aggregator() is True for every
    custom:* slug, so without it the dedup would empty a user's own custom row. Flat-namespace
    resellers (opencode-go/zen) serve every model first-party and keep shared names."""
    try:
        from hermes_cli.providers import is_routing_aggregator
    except Exception:
        return

    builtin_aggregators = {
        _slug(row) for row in rows
        if not row.get("is_user_defined") and is_routing_aggregator(_slug(row))
    }

    def _duplicates_builtin_aggregator(row: dict) -> bool:
        # A user row that IS the same upstream as a built-in aggregator (registered OpenRouter via
        # Settings → Providers, or a ``custom:openrouter`` slug) is that aggregator's twin, not a
        # rival: its catalog is a superset of the built-in row's, so counting it empties the
        # built-in row (openrouter → total=0 beside a live custom:openrouter row).
        row_slug = _slug(row)
        slug_suffix = (
            row_slug.split(":", 1)[1] if row_slug.startswith("custom:") else ""
        )
        if slug_suffix and slug_suffix in builtin_aggregators:
            return True
        from agent.model_metadata import _infer_provider_from_url

        inferred = _infer_provider_from_url(str(row.get("api_url") or ""))
        return inferred is not None and inferred in builtin_aggregators

    user_models: set[str] = set()
    for row in rows:
        if row.get("is_user_defined"):
            if builtin_aggregators and _duplicates_builtin_aggregator(row):
                continue  # the twin IS that aggregator; it must not retro-strip it
            user_models.update(m.lower() for m in (row.get("models") or []))
    if not user_models:
        return
    for row in rows:
        if row.get("is_user_defined") or not is_routing_aggregator(row.get("slug", "")):
            continue
        # Only strip overlaps from TRUE routing aggregators (OpenRouter, custom:* proxies). Flat-namespace
        # resellers (opencode-go / opencode-zen) serve every listed model as a first-party model, so their
        # rows must keep models that a user's proxy happens to share a name with — otherwise a subscription
        # provider's own catalog (minimax-m3, glm-5, deepseek-v4-flash, ...) is silently gutted in the
        # picker. (#47077)
        original = row.get("models") or []
        filtered = [m for m in original if m.lower() not in user_models]
        if len(filtered) < len(original):
            row["models"] = filtered
            row["total_models"] = len(filtered)


def build_model_options_payload(
    ctx: ConfigContext, *, explicit_only: bool = False, include_unconfigured: bool = False,
    refresh: bool = False,
) -> dict:
    """Shared API-server/dashboard/TUI payload. Normal open probes only the current custom provider so
    offline saved endpoints don't block the picker; explicit refresh probes all and busts the cache.

    A normal open (``refresh=False``) is a READ path: provider catalogs come from the disk cache
    only and stale/missing ones warm in the background, so a degraded provider (hanging endpoint,
    failed auth probe) delays neither the other providers' rows nor the response (#114215).

    ``fast_custom_probe=False`` keeps the live probe of the current custom endpoint on its full 5s
    discovery budget."""
    refresh = bool(refresh)
    payload = build_models_payload(
        ctx, explicit_only=bool(explicit_only), include_unconfigured=bool(include_unconfigured),
        picker_hints=True, canonical_order=True,
        capabilities=True, featured=True, for_picker=True, fast_custom_probe=False,
        refresh=refresh, probe_custom_providers=refresh, probe_current_custom_provider=not refresh,
        non_blocking_catalogs=not refresh,
    )
    _apply_usage(payload["providers"])
    return payload


def _apply_usage(rows: list[dict]) -> None:
    """Attach ``usage`` (subscription windows: % spent + reset) to signed-in rows that can report it,
    from the cache only, and ask for a background refresh, so the picker never waits on a usage API
    and a chip can warn before the wall instead of at it. A snapshot older than the staleness bound
    is not shown."""
    from agent.account_usage_cache import (
        cached_account_usage, has_account_usage, refresh_account_usage_async, snapshot_is_stale,
    )

    wanted: list[str] = []
    for row in rows:
        slug = str(row.get("slug") or "")
        if not slug or row.get("is_user_defined") or row.get("authenticated") is False:
            continue
        if not has_account_usage(slug):
            continue
        wanted.append(slug)
        snapshot = cached_account_usage(slug)
        windows = [
            {"label": w.label, "used_percent": float(w.used_percent),
             "resets_at": w.reset_at.isoformat() if w.reset_at else None,
             "scope": w.scope}
            for w in (snapshot.windows if snapshot else ()) if w.used_percent is not None
        ]
        if windows and not snapshot_is_stale(snapshot):
            row["usage"] = {"windows": windows}
    refresh_account_usage_async(wanted)


# ─── Public: auxiliary-task pickers ─────────────────────────────────────


def build_aux_picker_rows(
    *, current_provider: str = "", current_model: str = "", current_base_url: str = "",
    max_models: int | None = None,
) -> list[dict]:
    """Provider rows for any auxiliary-task picker (vision, compression, …). Only the active
    custom endpoint is probed. ``moa`` is excluded: auxiliary_client unwraps it to its aggregator
    anyway, so offering it would be a choice silently rewritten.

    Aux pickers kept re-deriving their own kwargs and each one silently dropped a different slice of the
    user's configuration. Contributor PRs landed against the same call sites for exactly this, e.g. 52642
    (user ``providers:`` / ``custom_providers:`` entries never appeared), each a per-site kwarg patch, so the
    next aux picker would have reintroduced the same gap. Routing through one function makes the correct behaviour the
    default that a new caller cannot forget:
    """
    ctx = load_picker_context().with_overrides(
        current_provider=current_provider, current_model=current_model, current_base_url=current_base_url,
    )
    rows = build_models_payload(
        ctx, for_picker=True, probe_custom_providers=False, probe_current_custom_provider=True,
        max_models=max_models,
    )["providers"]
    return _without_slug(rows, "moa")


def format_aux_picker_entries(
    rows: list[dict], *, current_provider: str = "", current_base_url: str = "",
) -> list[tuple[str, str, list[str]]]:
    """Render aux-picker rows as ``(slug, label, models)``. A raw ``base_url`` custom endpoint is
    "current" only through that URL, never a slug — so with ``current_base_url`` set no row is marked."""
    entries: list[tuple[str, str, list[str]]] = []
    current_slug = str(current_provider or "").strip().lower()
    has_base_url = bool(str(current_base_url or "").strip())
    for row in rows:
        slug = str(row.get("slug") or "")
        name = row.get("name") or slug
        total = row.get("total_models") or len(row.get("models") or [])
        model_hint = f" — {total} models" if total else ""
        marker = "  ← current" if slug.lower() == current_slug and current_slug and not has_base_url else ""
        entries.append((slug, f"{name}{model_hint}{marker}", list(row.get("models") or [])))
    return entries


def _apply_capabilities(rows: list[dict]) -> None:
    """Attach ``{model: {fast, reasoning, ...}}`` per row. ``reasoning`` is always True: LINA keeps no
    model catalog, and the dial is a no-op on models that ignore it."""
    from agent.fast_mode import ultrafast_offered
    from hermes_cli.models import model_supports_ultrafast, resolve_fast_mode_overrides

    for row in rows:
        slug = row.get("slug") or ""
        caps: dict[str, dict[str, Any]] = {}
        for model in row.get("models") or []:
            fast = resolve_fast_mode_overrides(
                model, provider=slug, base_url=row.get("api_url")) is not None
            entry: dict[str, Any] = {"fast": fast, "reasoning": True}
            if fast and model_supports_ultrafast(model) and ultrafast_offered(
                    model, provider=slug, base_url=row.get("api_url")):
                entry["ultrafast"] = True
            caps[model] = entry

        row["capabilities"] = caps


# Newest N models per lab an aggregator row features by default (older tail behind search/show-all);
# 5 keeps a lab's headliners without letting a prolific vendor flood the view.
_FEATURED_PER_LAB = 5


def _apply_featured(rows: list[dict]) -> None:
    """Attach a ``featured_models`` shortlist to each routing-aggregator row: the first
    ``_FEATURED_PER_LAB`` per vendor in the row's order. Non-aggregators — including every user-defined
    row, whose ``models:`` list is an explicit allow-list — get an empty list and keep top-N
    behaviour (#120217)."""
    # "Is this row an aggregator?" is answered canonically by is_routing_aggregator() — the same
    # predicate _strip_aggregator_overlaps() uses. Deriving it from model-id spelling (does any id
    # contain "/" and span >= 2 prefixes?) misread every Org/Model-shaped user provider as a
    # multi-lab aggregator and hid the models its owner configured by hand (#120217).
    try:
        from hermes_cli.providers import is_routing_aggregator
    except Exception:
        is_routing_aggregator = None  # type: ignore[assignment]

    for row in rows:
        slug = str(row.get("slug") or "").strip().lower()
        models = row.get("models") or []

        if row.get("is_user_defined") or not (is_routing_aggregator and is_routing_aggregator(slug)):
            row["featured_models"] = []
            continue

        by_lab: dict[str, list[str]] = {}  # only multi-lab aggregators get a shortlist
        for model in models:
            lab = model.split("/", 1)[0] if "/" in model else ""
            if not lab:  # no vendor prefix → single-namespace provider, not an aggregator
                by_lab = {}
                break
            by_lab.setdefault(lab, []).append(model)

        if len(by_lab) < 2:
            row["featured_models"] = []
            continue

        featured = [model for entries in by_lab.values() for model in entries[:_FEATURED_PER_LAB]]
        order = {m: i for i, m in enumerate(models)}  # keep the row's model order for stable rendering
        row["featured_models"] = sorted(featured, key=lambda m: order[m])


def _apply_custom_aliases(rows: list[dict]) -> None:
    """Attach the accepted identity set to each user-defined row: ``model.options`` reports the canonical
    ``custom:<key>`` while rows carry the bare key as ``slug``, so GUI exact-match never finds the row.

    GUI pickers compare the two to decide which row is active; exact equality never matches for custom
    providers (#87035). Exposing ``aliases`` — every current and legacy spelling from
    :func:`hermes_cli.providers.custom_provider_aliases` — lets the frontend do a membership check instead.
    """
    from hermes_cli.providers import custom_provider_aliases

    for row in rows:
        if not row.get("is_user_defined"):
            continue
        try:
            row["aliases"] = sorted(
                custom_provider_aliases(str(row.get("name", "")), str(row.get("slug", ""))))
        except Exception:
            continue


# ─── Internal: row post-processing ──────────────────────────────────────


def _provider_auth_hint(slug: str) -> tuple[str, str]:
    """``(auth_type, key_env)`` for a canonical provider (``("api_key", "")`` when unregistered)."""
    from hermes_cli.auth import PROVIDER_REGISTRY

    cfg = PROVIDER_REGISTRY.get(slug)
    auth_type = cfg.auth_type if cfg else "api_key"
    key_env = cfg.api_key_env_vars[0] if (cfg and cfg.api_key_env_vars) else ""
    return auth_type, key_env


def _row(slug: str, name: str, is_current: bool, **extra: Any) -> dict:
    return {"slug": slug, "name": name, "is_current": is_current, "is_user_defined": False, **extra}


def _listed_profiles() -> list:
    """The registered provider profiles a provider list offers (pre-release ones hidden)."""
    from providers import list_providers, unlisted_provider_names

    hidden = unlisted_provider_names()
    return [p for p in list_providers() if p.name not in hidden]


def _canonical_row(profile, cur: str, **extra: Any) -> dict:
    from hermes_cli.models import provider_label

    return _row(profile.name, provider_label(profile.name), profile.name.lower() == cur, **extra)


def _append_unconfigured_rows(
    rows: list[dict], ctx: ConfigContext, *, current_only: bool = False,
) -> list[dict]:
    """Empty setup skeletons for canonical providers missing from ``rows`` — except the *current* one:
    if config.yaml still points at it but credentials are gone, keep a row carrying the saved model so
    GUI pickers don't silently snap to another provider."""
    seen = {r["slug"].lower() for r in rows}
    cur = (ctx.current_provider or "").lower()
    saved_model = str(ctx.current_model or "").strip()
    extras: list[dict] = []
    for entry in _listed_profiles():
        slug = entry.name.lower()
        if slug in seen:
            continue
        if current_only and slug != cur:
            continue
        if slug == cur:
            auth_type, key_env = _provider_auth_hint(entry.name)
            tail = "Showing the saved model only."
            warning = (
                f"Configured provider missing usable credentials; paste {key_env} to reactivate. {tail}"
                if auth_type == "api_key" and key_env
                else f"Configured provider is not authenticated; run `hermes model` to reactivate. {tail}"
            )
            extras.append(_canonical_row(
                entry, cur, models=[saved_model] if saved_model else [], total_models=1 if saved_model else 0,
                source="configured-current", authenticated=False, auth_type=auth_type, key_env=key_env,
                warning=warning,
            ))
            continue
        extras.append(_canonical_row(entry, cur, models=[], total_models=0, source="canonical"))
    return extras


def _filter_explicit_provider_rows(rows: list[dict], ctx: ConfigContext) -> list[dict]:
    """Keep only rows backed by explicit user configuration — ``list_authenticated_providers`` also
    discovers ambient credentials (e.g. another CLI's login token) Desktop chat pickers must not show."""
    from hermes_cli.auth import is_provider_explicitly_configured

    current_slug = str(ctx.current_provider or "").strip().lower()

    def _is_explicit(row: dict, slug: str) -> bool:
        # Managed local models are explicit configuration by existence (gigabytes downloaded into the
        # machine-scoped dir); there is deliberately no config credential, so without the source clause
        # the row would only survive on the profile where Use was last clicked.
        if (row.get("is_user_defined") or (current_slug and slug == current_slug)
                or row.get("source") == "local-runtime"):
            return True
        if slug == "moa":
            # Virtual routing mode, not a configured provider: hide unless current (above) or the user
            # wrote an enabled preset into RAW config (the DEFAULT_CONFIG preset must not show MoA).
            return _raw_config_has_enabled_moa_preset()
        return is_provider_explicitly_configured(slug)

    return [row for row in rows
            if (slug := str(row.get("slug", "")).strip().lower()) and _is_explicit(row, slug)]


def _raw_config_has_enabled_moa_preset() -> bool:
    """True when the user's RAW config enables MoA: ``load_config()`` merges the DEFAULT_CONFIG preset for
    everyone, which is not a user choice; visible once one enabled preset (or legacy flat config) is saved."""
    try:
        from hermes_cli.config import read_raw_config

        raw = read_raw_config()
    except Exception:
        return False

    moa = raw.get("moa") if isinstance(raw, dict) else None
    if not isinstance(moa, dict):
        return False

    presets = moa.get("presets")
    if isinstance(presets, dict):
        return any(
            not isinstance(preset, dict) or preset.get("enabled", True)
            for name, preset in presets.items() if str(name or "").strip()
        )

    legacy_keys = {"reference_models", "aggregator", "reference_temperature", "aggregator_temperature",
                   "max_tokens", "reference_max_tokens", "fanout"}
    return any(key in moa for key in legacy_keys) and bool(moa.get("enabled", True))


def _apply_picker_hints(rows: list[dict]) -> None:
    """Add ``authenticated``/``auth_type``/``key_env``/``warning`` per row."""
    for row in rows:
        if "authenticated" in row:
            continue
        # Skeleton rows (_append_unconfigured_rows) have empty `models` AND source="canonical".
        is_skeleton = row.get("source") == "canonical" and not row.get("models")
        row["authenticated"] = not is_skeleton
        if not is_skeleton or row.get("is_user_defined"):
            continue
        auth_type, key_env = _provider_auth_hint(row["slug"])
        row["auth_type"] = auth_type
        row["key_env"] = key_env
        row["warning"] = (f"paste {key_env} to activate" if auth_type == "api_key" and key_env
                          else f"run `hermes model` to configure ({auth_type})")


def _reorder_canonical(rows: list[dict]) -> list[dict]:
    """Registered provider slugs in registry order, truly-custom rows last. Keys on slug membership,
    NOT ``is_user_defined`` — ``providers:`` config rows carry that flag even for canonical slugs."""
    from providers import list_providers

    order = {p.name: i for i, p in enumerate(list_providers())}
    canon = sorted((r for r in rows if r["slug"] in order), key=lambda r: order[r["slug"]])
    extras = [r for r in rows if r["slug"] not in order]
    return canon + extras


def _moa_provider_row(current_provider: str = "") -> dict | None:
    """The virtual ``moa`` row shared by the CLI inventory and gateway picker; ``None`` without presets.

    Strictly opt-in (#63353): the row only appears when the user's raw config.yaml explicitly
    enables at least one MoA preset. The synthesized ``default`` preset from
    ``normalize_moa_config({})`` — which every user gets via DEFAULT_CONFIG defaults — must not
    be treated as a user choice."""
    if not _raw_config_has_enabled_moa_preset():
        return None

    try:
        from hermes_cli.config import load_config
        from hermes_cli.moa_config import normalize_moa_config

        cfg = normalize_moa_config(load_config().get("moa") or {})
        models = list(cfg.get("presets", {}).keys())
        if not models:
            return None
        return _row(
            "moa", "Mixture of Agents", (current_provider or "").lower() == "moa", models=models,
            total_models=len(models), source="virtual", authenticated=True, auth_type="virtual",
            warning="Aggregator is the acting model billed for the run; references only advise once per user turn by default.")
    except Exception:
        return None
