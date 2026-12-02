"""A configured ``providers.<name>`` keeps its own identity even when a plugin claims that name as
an alias (``meta`` for ``meta-ai``)."""

from hermes_cli.providers import resolve_provider_full


def test_user_provider_named_like_the_alias_still_wins():
    """A configured ``providers.meta`` pointing elsewhere keeps its own identity."""
    user = {"meta": {"base_url": "https://relay.example.com/v1", "api_key": "sk-test"}}

    pdef = resolve_provider_full("meta", user_providers=user)

    assert pdef is not None
    assert pdef.base_url == "https://relay.example.com/v1"
    assert pdef.id != "meta-ai"

