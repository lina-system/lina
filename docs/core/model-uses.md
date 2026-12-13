# Model choices for goal sessions

> Architecture: [Core domains](../../ARCHITECTURE.md#core-domains)

An agent can use a different model and reasoning effort for goals. The goal override applies to all agents. Each agent keeps its own defaults for ordinary conversations and for notices that a goal has ended.

## Read the choices

`GET /api/lina/settings/models/uses` returns the current choices and the settings `ETag`. The [platform API](../api/platform.yaml) defines the response. In this example the owner device can change the goal entry.

```json
{
  "version": 1,
  "at": 1800000000,
  "writable": true,
  "uses": {
    "goal": {"model": "model-b", "reasoning_effort": "high"},
    "embedding": {"model": "model-a"}
  }
}
```

A `null` goal means that each goal follows its agent. The embedding model comes from the running core and is read-only.

## Change the goal entry

`PATCH /api/lina/settings/models/uses` requires an owner device and the settings `ETag` in `If-Match`. The request body contains the entry to replace.

```json
{"goal": {"model": "model-b", "reasoning_effort": "high"}}
```

Send `{"goal": null}` to restore both agent defaults. Each successful change uses the existing settings revision history, survives a restart and leaves unrelated entries intact. A successful response includes the revision, the changes and the current `ETag`. Repeating the same choice creates no revision. The general `PATCH /settings` endpoint rejects edits to `model_uses`.

The model must be nonblank. Reasoning effort accepts `none`, `minimal`, `low`, `medium`, `high`, `xhigh` or `max`. The core uses the agent settings checks for the gateway's model list and the levels each model supports. If the list is unavailable, only the local checks apply.

| Status | Reason |
| --- | --- |
| 400 | Missing fields, a malformed entry, an unknown field or a write to `embedding` |
| 403 | The device cannot change settings |
| 412 | The settings have changed since the last read |
| 422 | The model or reasoning effort fails validation |
| 428 | The request lacks `If-Match` |

A rejected edit changes no entry, even when the request also contains a valid choice.

## When the choice takes effect

`goals/session.rs` reads the latest saved choice in `wake_turn` for both a person's message and an automatic wake. `talk.rs` saves the model and effort together on the new turn. The engine opens that turn with the saved pair. Changing the setting leaves queued and running turns alone.

For example, an agent using `model-a` at `medium` continues to chat with those settings while its next goal turn uses `model-b` at `high`. Clearing the override makes the next turn of the same goal use `model-a` at `medium` again.
