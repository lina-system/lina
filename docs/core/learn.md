# The lab notebook

> Architecture: [Core domains](../../ARCHITECTURE.md#core-domains)

An agent uses `notebook` to record a prediction before it tests an idea. Each entry belongs to one agent. The agent can search by part of the idea. Opening the same idea again returns its entry. Case, Unicode normalization and repeated spaces do not distinguish ideas. The prediction stays fixed.

A try records the method, turn and time. The agent supplies one measured line from a source it read in that turn after opening the entry. The notebook finds the whole line and keeps a span of the source. For example, a prediction of `Missing dates: 1` does not match `Missing dates: 10`.

The person can ask the agent to drop or reopen an entry in conversation. After a drop, another try requires a reason that explains what changed. Only a matching result after the last drop can support `kept`.

## Read an entry

`GET /agents/{agent}/notebook` lists entries in reverse order of opening. `GET /agents/{agent}/notebook/{id}` returns an entry and its tries in time order. The [talk API](../api/talk.yaml) defines both responses.

`memory.notebook_evidence` checks ownership, the turn and both source and span digests on each read. The measured line comes from that span. A missing or invalid span removes the try from the response. Forgetting a source also clears the method and retry reason. An entry with no remaining match loses its kept verdict.

## Evidence for learning

A kept entry is evidence for review. A review can join `memory.notebook_entries.id` to `memory.notebook_evidence.entry_id` in the agent's scope. Only rows with `verdict = 'kept'` and `matches` qualify. The turn identifies the session. The source and span identify the original passage. Recheck them before using the evidence.

The review decides whether independent sessions on distinct subjects support a finding in Memory. Only a certified library change can alter how agents work. The notebook writes no finding, skill, library file or fixed rule.
