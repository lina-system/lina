# Model choices for goals and direct subagents

> Architecture: [Agent runtime (Icarus)](../ARCHITECTURE.md#agent-runtime-icarus)

An agent can use a different model and reasoning effort for goals. The goal override applies to all agents. Each agent keeps its own defaults for ordinary conversations and for notices that a goal has ended.

## Read the choices

`GET /api/lina/settings/models/uses` returns the current choices and the settings `ETag`. The [platform API](../../contracts/openapi/platform.yaml) defines the response. In this example the owner device can change the goal entry.

```json
{
  "version": 1,
  "at": 1800000000,
  "writable": true,
  "uses": {
    "goal": {"model": "model-b", "reasoning_effort": "high"},
    "subagent": {"S": {"model": "model-a", "reasoning_effort": "low"}},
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

## The judge model

Set `judge` through the same endpoint to name the model that checks an agent's reply before it is sent.

```json
{"judge": {"model": "model-a", "reasoning_effort": "low"}}
```

A `null` judge is the default. No check runs, and agents receive no [private feeling](world.md#per-request-private-state-slot) in their requests.

## The appraisal model

Set `appraisal` through the same endpoint to name the model that reads, after a reply is sent, what an exchange meant to the agent.

```json
{"appraisal": {"model": "model-a", "reasoning_effort": "low"}}
```

A `null` appraisal is the default. Recorded facts and time still move how an agent feels while World is on, but nothing reads the person's words and no [inner note](world.md#person-bonds-moods-and-display-rules-179) is written. Each call is one row of `model_calls` with the selection `world:inner_judgment`.

## Choose a model for a direct subagent

Use the same endpoint and settings ETag to set one or more sizes. Omitted keys keep their current choices. A patch can also include a goal choice.

```json
{
  "subagent": {
    "S": {"model": "model-a", "reasoning_effort": "low"},
    "L": {"model": "model-b", "reasoning_effort": "medium"}
  }
}
```

Send `{"subagent":{"S":null}}` to clear only S. The read response returns an empty object for `subagent` when no sizes are set.

Each item in a `task` call accepts an optional `size`. The only values are `S`, `M` and `L`, in uppercase. For example, this call starts two subagents.

```json
{
  "context": "Check the samples.",
  "tasks": [
    {"task": "Check the labels.", "solutionSpace": "one check", "size": "S"},
    {"task": "Check the dates.", "solutionSpace": "one check"}
  ]
}
```

The core reads the size rules when the parent turn starts. The engine selects each model locally. With the choices above, the first item uses `model-a` at `low`. The second inherits the model and effort of the active turn, as would an item marked `M`. In a goal using `model-b` at `high`, both inherited settings come from that goal. A choice leaves the parent model, permissions, holds, concurrency and request limits unchanged.

Each request writes one row in `public.model_calls`. The row keeps the parent `turn_id`, with purpose `subagent`; the parent's own requests stay `turn` or `goal_turn`. The `model` and `reasoning_effort` fields identify what the subagent used. The `selection` field names the rule (for example, `subagent.S`) or the reason for inheritance (`inherit:omitted` or `inherit:unmapped:M`). Older rows and ordinary requests leave both new fields null. A worker run's row also keeps `response_model`, the model id the gateway's response named (null when it named none, never the asked model put in its place), and, for a failed request, `failure` and `status` as the engine's `usage` frame gave them ([engine.md](engine.md#parts)). A failed row with no `failure` and no usage can also be a request the run never reported, as one a cancel broke off before its answer ended: the core writes it once the run has ended (`core/src/goals/requests.rs`). Every other row leaves these null. The `usage` object contains gateway token counts and optional cost. It stays null when the gateway reports no usage. Subagent requests leave the parent's last usage and compaction threshold alone.

## When the goal choice takes effect

`goals/session.rs` reads the latest saved choice in `wake_turn` for both a person's message and an automatic wake. `talk.rs` saves the model and effort together on the new turn. The engine opens that turn with the saved pair. Changing the setting leaves queued and running turns alone.

For example, an agent using `model-a` at `medium` continues to chat with those settings while its next goal turn uses `model-b` at `high`. Clearing the override makes the next turn of the same goal use `model-a` at `medium` again.

## Conversation model lifetime

An ordinary `app` conversation pins its `(model, reasoning_effort)` when its first turn is queued and keeps that pair across agent settings changes, compaction, restarts, and automatic turns inside that conversation ([research note](../research/2167-conversation-model-lifetime.md), [#2167](https://github.com/lina-system/lina/issues/2167)). Only an explicit owner switch between turns (recorded in the conversation) or a new conversation changes it. True unavailability fails explicitly without silent fallback. Changing the model leaves `persona`, memory, grants, and unfinished work untouched; changing `persona` leaves the pinned model untouched; cache lifetime ([#128](https://github.com/lina-system/lina/issues/128)) does not trigger a switch.

Per-goal model choice stays separate: `goals/session.rs` continues to read `model_uses.goal` (or the agent's default in `world.agents` when `null`) at each wake turn.

*Status:* decided, not yet implemented in `core/src/talk.rs`, which currently snapshots `world.agents.(model, reasoning_effort)` per turn in `talk.turns`. Because `talk.conversations` allows one `app` conversation per agent today, the explicit between-turns switch action must ship with the conversation pin. See the [research note](../research/2167-conversation-model-lifetime.md) for the six-event comparison and proposed follow-up issues.

## World steps

World steps do not use `model_uses` overrides or a pre-call spending allowance ([#1951](https://github.com/lina-system/lina/issues/1951)). Every step resolves its model tier and effort from the single `TABLE` in `core/src/world/models.rs` via `WorldClient::send` (`core/src/platform/models/model/world.rs`): `inner_judgment`, `day_generation`, `speak_check`, `pair_exchange`, and `picture_review` use the configured cheap model at `low`; only `owner_text` uses the stronger model at `medium`.

Each physical World request leaves one `public.model_calls` row carrying `selection = 'world:<step>'`, `run_id = <activity>`, `request_id` (also sent as `x-lina-request-id`), `model`, `reasoning_effort`, and `agent_id`, including retries, cancelled calls, silent checks, and failed reviews. Read World usage separately at `GET /api/lina/usage/world` (grouped by day, step, model, and agent, with missing cost as `null` rather than zero). `GET /api/lina/usage/agents` excludes `selection LIKE 'world:%'` so existing purpose totals, turns, goals, and workers stay unaffected. See [world.md](world.md#model-routing-and-usage-logging).
