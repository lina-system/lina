"""``/app/``: the lina-app build on the client API's origin, with the bootstrap script it reads its credential from."""

import json
import os
import unicodedata
from pathlib import Path
from typing import Optional

from fastapi import FastAPI, Request
from fastapi.responses import FileResponse, HTMLResponse, JSONResponse
from fastapi.staticfiles import StaticFiles

from hermes_cli.config import cfg_get

# Serve assets with explicit MIME types: the host's map (on Windows the
# registry can map .js -> text/plain) must not decide the Content-Type of
# the app bundle (#28987). Runs before any StaticFiles/FileResponse below
# serves a request, and is idempotent.
from hermes_cli.web_asset_mime_types import normalize_web_asset_mime_types

normalize_web_asset_mime_types()


def _normalise_prefix(raw: Optional[str]) -> str:
    """Normalise an X-Forwarded-Prefix header value (single source of truth lives in
    ``hermes_cli.dashboard_auth.prefix`` so gate, OAuth, cookies and the app page agree)."""
    from hermes_cli.dashboard_auth.prefix import normalise_prefix
    return normalise_prefix(raw)


# Hashed bundle assets are immutable by construction (content hash in the filename; index.html
# is served ``no-store`` and always references the current hashes).
_IMMUTABLE_ASSET_CACHE_CONTROL = "public, max-age=31536000, immutable"
# A build file without a content hash (manifest, icons, fonts) may change under the same name: revalidate it.
_REVALIDATE = {"Cache-Control": "no-cache"}
_NO_STORE = {"Cache-Control": "no-store, no-cache, must-revalidate"}


class _ImmutableAssetFiles(StaticFiles):
    """StaticFiles that marks hashed bundle assets immutable so reloads skip revalidation."""

    async def get_response(self, path: str, scope):
        response = await super().get_response(path, scope)
        if response.status_code == 200:
            response.headers["Cache-Control"] = _IMMUTABLE_ASSET_CACHE_CONTROL
        return response


def _bootstrap_script(application: FastAPI, prefix: str) -> str:
    """The ``<script>`` the app page reads its credential and base path from.

    When the sign-in gate is active (``app.state.auth_required``) the session token is NOT injected:
    the page signs in with cookies. A listener that withholds the token (the gateway's) or a surface
    whose HTML may not carry it does the same.
    """
    from hermes_cli.web_deps import _server
    from hermes_cli.web_server_surface import policy

    gated = bool(getattr(application.state, "auth_required", False))
    withheld = (gated or bool(getattr(_server().app.state, "withhold_session_token", False))
                or not policy(application.state).html_token)
    token_js = "" if withheld else f'window.__HERMES_SESSION_TOKEN__="{_server()._SESSION_TOKEN}";'
    return (
        f"<script>{token_js}"
        f'window.__HERMES_BASE_PATH__="{prefix}";'
        f"window.__HERMES_AUTH_REQUIRED__={'true' if gated else 'false'};"
        f"</script>"
    )


_APP_NOT_SERVED = ("No web app build is configured: set dashboard.app_dist (or LINA_APP_DIST) "
                   "to the lina-app build folder.")


def _web_app_dist() -> Optional[Path]:
    """The lina-app build folder (``LINA_APP_DIST`` over ``dashboard.app_dist``), or ``None`` when unset or absent."""
    from hermes_cli.config import load_config
    raw = os.environ.get("LINA_APP_DIST") or cfg_get(load_config(), "dashboard", "app_dist", default="")
    if not raw or not isinstance(raw, str):
        return None
    dist = Path(raw).expanduser()
    return dist if dist.is_dir() else None


_APP_LABEL_MAX = 20
_APP_LABEL_KINDS = ("real", "test")


def _web_app_label_script() -> str:
    """The inline script handing ``/app/`` the install label (``dashboard.app_label`` / ``app_label_kind``, lina#730),
    or ``""`` when none is set. Read per request like ``_web_app_dist``; ``<`` is escaped so no text closes the tag."""
    from hermes_cli.config import load_config
    config = load_config()
    raw = cfg_get(config, "dashboard", "app_label", default="")
    raw = raw if isinstance(raw, str) else ""
    text = "".join(ch for ch in raw if unicodedata.category(ch) != "Cc").strip()[:_APP_LABEL_MAX]
    if not text:
        return ""
    label = {"text": text}
    kind = cfg_get(config, "dashboard", "app_label_kind", default="")
    if kind in _APP_LABEL_KINDS:
        label["kind"] = kind
    payload = json.dumps(label, ensure_ascii=False).replace("<", "\\u003c")
    return f"<script>window.__LINA_APP_LABEL__={payload};</script>"


def mount_app(application: FastAPI) -> None:
    """``/app/``: the lina-app build, handed the bootstrap script so it calls ``/api/lina/*`` with the same
    credential (lina#168). The folder is read per request, so a new build or a config change needs no restart.
    ``hermes serve`` (``HERMES_SERVE_HEADLESS``) never serves it."""
    if os.environ.get("HERMES_SERVE_HEADLESS") == "1":
        return
    from hermes_cli.webapp_page_policy import page_headers

    def not_served() -> JSONResponse:
        return JSONResponse({"error": _APP_NOT_SERVED}, status_code=404)

    asset_files: dict[Path, StaticFiles] = {}

    async def serve_app_assets(scope, receive, send):
        dist = _web_app_dist()
        if dist is None:
            await not_served()(scope, receive, send)
            return
        directory = dist / "assets"
        if directory not in asset_files:
            asset_files[directory] = _ImmutableAssetFiles(directory=directory, check_dir=False)
        await asset_files[directory](scope, receive, send)

    application.mount("/app/assets", serve_app_assets, name="app_assets")

    @application.get("/app")
    @application.get("/app/{full_path:path}")
    async def serve_app(request: Request, full_path: str = ""):
        dist = _web_app_dist()
        if dist is None:
            return not_served()
        file_path = dist / full_path
        index = dist / "index.html"
        if (full_path and file_path.is_file() and file_path.resolve().is_relative_to(dist.resolve())
                and not (index.is_file() and file_path.samefile(index))):
            return FileResponse(file_path, headers=_REVALIDATE)
        try:
            html = index.read_text(encoding="utf-8-sig")
        except OSError:
            return not_served()
        prefix = _normalise_prefix(request.headers.get("x-forwarded-prefix"))
        if prefix:
            for attr in ('href="/app/', 'src="/app/'):
                html = html.replace(attr, attr.replace('"/', f'"{prefix}/', 1))
        html = html.replace("</head>", f"{_bootstrap_script(application, prefix)}{_web_app_label_script()}</head>", 1)
        return HTMLResponse(html, headers=page_headers(request, html, _NO_STORE))
