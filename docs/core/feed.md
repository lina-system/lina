# Information feed contributions

> Architecture: [Cognition engine (Moirai)](../ARCHITECTURE.md#cognition-engine-moirai)

An agent can propose an announcement it read on a public web page for the person's information feed. `memory.feed_contributions` (migration `0380`) keeps one row for each contributing agent and announcement. A contribution is not a learned fact or a rule. It never enters [Brain pages](pages.md), a notice, a to-do, a goal or the [World Timeline](world.md#world-timeline-and-information-feed).

Reading a page, a file or a chat publishes nothing. The agent calls `feed_propose` once for each announcement, in the turn that read the page.

## What a row holds

| Column | Meaning |
| --- | --- |
| `contribution_id`, `agent_id`, `holder`, `turn_id` | The stable ID, who proposed it, whose item it is and the turn that read the page |
| `source_id`, `span_id` | The kept page and the exact passage ([source records](pages.md#source-dates)) |
| `link` | The page's address, or a public link the page writes out in full |
| `title`, `event`, `change` | The headline, the event's name as the page writes it, and `announced`, `changed`, `postponed` or `cancelled` |
| `summary`, `reason` | The agent's words. The store checks the summary against the passage. It does not check the reason |
| `event_on` | The day the event takes place. `NULL` when the passage names none |
| `published_on` | Copied from `memory.sources`. `NULL` means unknown, and a screen shows it as unknown |
| `read_at` | When the agent read the page. It never stands in for `published_on` |

## What the store checks

`memory.feed_contribute` is the only writer. `lina_app` has `SELECT` on the table and nothing else. Each refusal has its own outcome, which `core/src/memory/feed.rs` turns into a typed error. A refusal writes nothing.

1. The source belongs to the calling agent, the current person and this turn (`unknown_source`).
2. It is a `web_page` that the runtime's own `read` tool brought in this turn, at one public host name (`not_outside`). An MCP answer is also kept as a `web_page`, at an address its caller wrote, so the kind alone proves nothing. A file, message, chat, World post or other tool result is refused. So are IP addresses, private host names, `ts.net` names and addresses that hold credentials.
3. Its message is not forgotten (`source_gone`), its body is held (`not_held`) and the body matches its digest (`source_changed`).
4. The passage of 10 to 2,000 characters occurs in the body exactly (`passage_missing`) and is not forgotten (`passage_forgotten`).
5. The link is the page's address or is written out on the page (`unsupported_link`).
6. The event's name occurs on the page (`unsupported_event`).
7. The passage names the day in `event_on`, and the page names its year (`unsupported_event_date`).
8. Every number, date and quoted name in the title and summary occurs in the passage or in the event's name (`unsupported_text`, with what is missing).

Dates compare by month and day across `2027-03-05`, `5 March`, `March 5th` and `3월 5일`, so a summary can be in another language than its page. `55,000` equals `55000`.

### What the support rule cannot catch

The rule compares figures, dates and quoted names. It does not read meaning, and no model is called. It accepts:

- a wrong claim that has no number, date or quoted name, such as "sold out" for "on sale";
- a `change` that does not fit the passage, or an event name that is a common word on the page;
- a number that is in the passage but belongs to something else, or has another unit or currency;
- a number written as a word, and a name without quotation marks;
- a year in `event_on` that the page names for something else;
- a page on a public address that is itself wrong, or that is LINA served on the person's own domain.

It also refuses some true summaries, such as "7 pm" for `19:00`, "March 5" for `3/5` and "55 thousand" for `55,000`. The agent can repeat the page's own form or cite a longer passage. A reader sees the passage beside the summary.

## Replays and removal

The agent, the holder, the page's address, the event and the passage identify a contribution. Case and spacing in the event and the passage do not matter, and another `change` label is still the same item. Proposing it again returns the first row, in the same turn or in a later turn that read the page again. The first wording and label stay.

The agent chooses the passage, so quoting a longer or shorter part of the same announcement, or naming the event differently, still adds a row. The store does not guess that two passages mean the same item. [#816](https://github.com/lina-system/lina/issues/816) adds a stable entry key and revision, and [#818](https://github.com/lina-system/lina/issues/818) groups items.

Two agents that cite the same announcement keep a row each. `memory.feed_withdraw` takes one back. An agent can take back its own. The person, outside an agent scope, can take back any row they hold. The row is then hidden from every read, and a replay does not bring it back.

Forgetting the source, its message or the passage deletes the contributions that rest on it. The row that [forgetting](pages.md#scopes-rls-and-trust-grades) removes leaves no mark in the feed, so an agent that reads the page anew can propose it again.

## Who reads what

| Reader | Sees |
| --- | --- |
| An agent | Its own rows for the current person and their groups (`lina_agent_rows`, `public.lina_apply_holder_rls`) |
| The person | `memory.feed_owner_contributions`: the rows of every agent held by the person or a group they belong to, with the passage |
| Another person, or a group's nonmember | Nothing |

`memory.feed_owner_contributions` raises `insufficient_privilege` in an agent scope, so listing every agent's items for the person gives no agent access to another's page or passage. It leaves out a row whose passage no longer matches its digest.

`GET /api/lina/feed/contributions` ([memory.yaml](../../contracts/openapi/memory.yaml)) serves that list, newest first, to an [owner device](README.md#owner-client-gate) only. `limit` is 1 to 200. Send `next` as `before` to read on.
