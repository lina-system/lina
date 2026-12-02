"""``hermes auth`` subcommand parser."""

from __future__ import annotations

from typing import Callable


def build_auth_parser(subparsers, *, cmd_auth: Callable) -> None:
    """Attach the ``auth`` subcommand to ``subparsers``."""
    auth_parser = subparsers.add_parser("auth", help="Sign in to Nous (connectors) and plugin OAuth")
    auth_subparsers = auth_parser.add_subparsers(dest="auth_action", required=True)
    auth_refresh = auth_subparsers.add_parser("refresh", help="Renew a plugin's OAuth sign-in")
    auth_refresh.add_argument("provider", help="Plugin OAuth client (<plugin>:<id>)")
    auth_logout = auth_subparsers.add_parser(
        "logout", help="Log out a provider and clear stored auth state")
    auth_logout.add_argument("provider", help="Provider id")
    auth_upgrade = auth_subparsers.add_parser(
        "upgrade", help="Sign in with a Nous account, keeping your connectors")
    auth_upgrade.add_argument(
        "--no-browser", action="store_true", help="Do not auto-open a browser for sign-in")
    auth_upgrade.add_argument("--timeout", type=float, help="Network timeout in seconds")
    auth_parser.set_defaults(func=cmd_auth)
