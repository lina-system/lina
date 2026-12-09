# Shell hooks and webhooks

The core's shell hooks and outbound webhooks were deleted ([#115](https://github.com/lina-system/lina/issues/115)),
with no replacement. Every turn runs on the engine ([engine.md](engine.md)), and no turn on the engine ever ran a hook
or sent a webhook.

`lina-core serve` no longer reads `LINA_HOME/hooks.json` or `LINA_HOME/shell-hooks-allowlist.json`. A home that still
has them keeps them, and nothing reads them. The `--safe-mode` flag of `lina-core serve`, which turned the hooks off,
is gone too: a launcher that still passes it gets the usage error.

The engine has no hooks a person configures either. Whether a call may run is the core's answer to the engine's "may
I" ([engine.md](engine.md#what-the-core-answers)) and, for an MCP tool, its server's trust ([mcp.md](mcp.md#trust)).

Older turns may have stored rows a hook added (`native.hook`). The history still leaves them out, as before.
