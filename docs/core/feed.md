# Information feed

> Architecture: [Cognition engine (Moirai)](../ARCHITECTURE.md#cognition-engine-moirai)

An agent can propose an announcement it read on a public web page or in an RSS or Atom feed for the person's information feed. `memory.feed_contributions` (migration `0380`) keeps one row for each contributing agent and announcement. A contribution is not a learned fact or a rule. It never enters [Brain pages](pages.md), a notice, a to-do, a goal or the [World Timeline](world.md#world-timeline-and-information-feed).

Reading a page, a file or a chat publishes nothing. The agent calls `feed_propose` once for each announcement, in the turn that read the page. This is the one path for a source the person follows, a refresh they ask for in a chat and something the agent comes across in an ordinary turn.

## What a row holds

| Column | Meaning |
| --- | --- |
| `contribution_id`, `agent_id`, `holder`, `turn_id` | The stable ID, who proposed it, whose item it is and the turn that read the page |
| `source_id`, `span_id` | The kept page and the exact passage ([source records](pages.md#source-dates)) |
| `entry` | The place of the feed entry it rests on in `memory.source_entries`, from 0. `NULL`: a page |
| `link` | A public link the page writes out in full, else the entry's own link, else the page's address |
| `title`, `event`, `change` | The headline, the event's name as the page writes it, and `announced`, `changed`, `postponed` or `cancelled` |
| `summary`, `reason` | The agent's words. The store checks the summary against the passage. It does not check the reason |
| `event_on` | The day the event takes place. `NULL` when the passage names none |
| `published_on` | Copied from the entry in `memory.source_entries`, or for a page from `memory.sources`. `NULL` means unknown, and a screen shows it as unknown |
| `read_at` | When the agent read the page. It never stands in for `published_on` |

## What the store checks

`memory.feed_contribute` is the only writer. `lina_app` has `SELECT` on the table and nothing else. Each refusal has its own outcome, which `core/src/memory/feed.rs` turns into a typed error. A refusal writes no contribution.

1. The source belongs to the calling agent, the current person and this turn (`unknown_source`).
2. It is a `web_page` that the runtime's own `read` tool brought in this turn, at one public host name (`not_outside`). An MCP answer is also kept as a `web_page`, at an address its caller wrote, so the kind alone proves nothing. A file, message, chat, World post or other tool result is refused. So are IP addresses, private host names, `ts.net` names and addresses that hold credentials. The core makes the address check before it calls the store: it parses the address, so another spelling of a private address is private too, and uses the host rule that approvals use (`policy::private_host`). After a redirect, the address the page was at must be public as well, for each address of a call that reads several. An address that held a token or a password is refused too: it is a signed-in source. That no private or signed-in source is allowed is provisional and set only in `PRIVATE_SOURCES` in `core/src/memory/feed.rs`.
3. Its message is not forgotten (`source_gone`), its body is held (`not_held`) and the body matches its digest (`source_changed`).
4. The person excluded neither the topics and the event the agent names, nor the publisher, the page, the link or the feed entry's own link (`excluded`, see [below](#signals-and-how-they-combine)).
5. The body is not the source of an RSS, Atom or RSS 1.0 feed, as `read` returns it with `:raw` (`feed_source`). The rules for [entries](#entries-of-a-feed) could not be applied to it, so the agent is told to read the address without `:raw`. A byte order mark, blanks, an XML declaration, other processing instructions, comments and a document type may stand before the feed's first element. If one turn read an address both ways, the feed's entries are used.
6. The passage of 10 to 2,000 characters occurs in the body exactly (`passage_missing`) and is not forgotten (`passage_forgotten`). It is not just a menu, that is two links or more and no word beside them (`Navigation` in the core).
7. The link is the page's address or is written out on the page, and is public by the same check as the page (`unsupported_link`).
8. The passage names the event, or a heading it stands under does (`unsupported_event`). Headings are the lines that start with `#` in the page's text. If the passage occurs more than once, the first place under a heading that names the event counts, among the first 20 places.
9. The passage names the day in `event_on`, and the page names its year (`unsupported_event_date`).
10. Every number, date and time in the title and summary occurs in the passage. Every quoted name occurs there or in the event's name (`unsupported_text`, with what is missing).

The title, event, summary and reason must hold more than blanks, line breaks and no-break spaces among them, and stay within their length (`invalid`).

The agent can name a page by the address it passed to `read` or by the one a redirect led to, which `memory.source_reads` keeps for each address of a call. Both are compared in the form that [replays](#replays-and-removal) use.

### Entries of a feed

A source that is a feed holds many announcements ([Feeds and failed reads](engine.md#feeds-and-failed-reads)). `memory.feed_entries_quoted` (migration `0386`) finds the entry that says the passage, and from then on that entry is the page: its title is the heading, and the event, the figures and the year must be in it. Another entry supports nothing.

- Only the title and the quoted words are evidence. The lines the reader writes around them, such as `Published:`, `Undated` and `[Read more]`, are not (`not_in_entry`). Neither is the `Untitled` the reader writes for an entry without a title, though a title of that word is. A passage lies in one of the two, not across them.
- If several entries say the passage, the agent names one in `entry` (`entry_unclear`).
- `published_on` is the entry's. A feed never lends its entries a date.
- A feed whose entries the core could not keep, because masking reached across them, cannot be cited.
- An entry's stored identifier and link may hold text that the entry's own text hides. Neither is shown to an agent or the person, except a link the entry's text shows too.

A feed new to an agent brings only what is fresh. The first `read` of the feed by that agent for that person, in `memory.source_reads`, is the measure in every later turn:

| Entry | Accepted |
| --- | --- |
| Published at most 7 days before the first read, or since | Yes |
| Published earlier | Only if the first read held it and the feed changed its title, text or day since (`old_entry`) |
| Without a date | Only if the first read did not hold it as it is now (`undated_entry`) |

The 7 days are provisional and set only in `NEW_FEED_DAYS` in `core/src/memory/feed.rs`. The rule covers the entries of a feed. A page without a date is accepted and shown as unknown. These limits follow from it: the first read saw at most 10 entries, so an older undated entry that surfaces later counts as new; a feed whose first read was forgotten is new again; and an old entry counts as changed once when its date was unreadable at the first read and is readable now, or when the feed writes the same time in another zone where it falls on another day (`2026-06-15T23:30:00-05:00`, later `2026-06-16T04:30:00Z`). The day is the one written in the feed, because a date without a time has no other.

### Outside text is only quoted

Text on a page never acts. The passage is stored and returned as a string, no code reads it for commands, and `feed_propose` writes nothing but the contribution and, for a person without one, the empty row of `memory.feed_settings` it [locks](#publishing-under-changed-settings). A page can still persuade a model to propose that page. The checks above limit such an item; they do not judge its worth.

These forms count as equal, so a summary can be in another language than its page:

| On the page | Also accepted in the summary |
| --- | --- |
| `2027-03-05`, `5 March`, `March 5th`, `3월 5일` | Each of the others |
| `March 5-7`, `1-3 October`, `3월 5일~7일`, `2027. 3. 5.부터 3. 12.까지` | The first and the last day. The days between are not |
| `19:00`, `19시` | `7 pm`, `오후 7시`; `noon` for `12:00` and `midnight` for `0:00` |
| `오후 7시 반` | `19:30`, `7:30 pm`. `오후 3시간` is a length and gives no time |
| `September 9`, with `2027` elsewhere on the page | `September 9, 2027`, unless the passage dates something with a year itself |
| `55,000` | `55000` |

A number after a day is the last day of a range only where nothing else can be meant. The range stands on one line, and within one month its days are in order.

| Written as | Counts as a range |
| --- | --- |
| `March 5-7`, `March 5 to 7` | Before the end of the statement, a year, a mark or a word such as "at" or "from". Not in `March 5-20% off`, `March 5-12 artists` or `March 5 until 7 in the evening` |
| `March 5 - 7`, `3월 5일 - 7일` | Only before the end of the statement or a year, and in Korean also before `까지` |
| `5-7 March`, `5 to 7 March` | Yes. `5 - 7 March` does not |
| `3월 5일~7일` | Yes, unless a word such as `간`, `동안` or `이내` follows |
| `3월 5일부터 7일까지` | Only with `까지` |
| `2027.3.5~3.7`, `2027.3.5-3.7` | Yes, unless a sign of a time such as `Uhr` follows. `2027.3.5 - 3.7` does not |

Otherwise the number stays a plain number: the passage supports "20% off" and no March 20. A range the rule does not recognize can still be repeated as the page writes it.

### What the support rule cannot catch

The rule compares figures, dates and quoted names. It does not read meaning, and no model is called, so an accepted summary is not a proven one. It accepts:

- a wrong claim that has no number, date or quoted name, such as "sold out" for "on sale", or "the strike will go ahead on April 8" for "the strike planned for 8 April is cancelled";
- a passage about something else under a heading that names the event: below the heading "Harbor Festival", the passage "Subscribe to our newsletter for updates." carries "The Harbor Festival is cancelled because of a fire.";
- a `change` that does not fit the passage, or an event name that is a common word;
- a number that is in the passage but belongs to something else, or has another unit or currency;
- a number directly after a month's name as its day, also in "in March 12 artists perform" or on the next line;
- a passage that stops before the words that give a number its meaning, such as "March 5 - 20" from "March 5 - 20% off";
- a number written as a word, and a name without quotation marks;
- a year in `event_on` that the page names for something else;
- a page on a public address that is itself wrong, or that is LINA served on the person's own domain.

It also refuses some true summaries: "March 5" for `3/5`, "55 thousand" for `55,000`, a large Korean unit for another notation (`250만` for `2.5 million`, `12,000` for `1만 2천`), a digit for a number word ("3" for "three") and a derived number ("50%" for "half price"). The agent can repeat the page's own form or cite a longer passage. A reader sees the passage beside the summary.

## Replays and removal

For an entry of a feed, the agent, the holder, the feed's site and the entry's identifier and revision identify a contribution ([engine.md](engine.md#feeds-and-failed-reads)). Another passage, another event name, another address of the feed on that site, a new update time, another link or the same day written another way is a repeat. A changed title, text or publication day, also a day that only another time zone changed, is a new item under the same identifier, also when the earlier one was taken back.

A feed that corrects only an entry's link therefore adds no item, and the item keeps the link it was proposed with. The store cannot tell such a correction from a move to `https` or a counter in the address. `memory.source_entries` keeps the new link with the later read. An entry without an identifier of its own is known by its link, so a new link makes it another entry: a recent one is proposed again, an old one is still refused.

For a page, the agent, the holder, the page's address, the event and the passage identify it. The address is the one passed to `read`, compared in one form, which `normal_address` in `core/src/memory/feed.rs` makes. It parses the address as a reader does, so a Korean path counts the same raw and percent-encoded. It drops user info, the dot after the host, the default port, an empty query, slashes at the end of the path, and a fragment, unless the fragment starts with `/` or `!` and so names a route. Other differences, such as upper case in the path or the order of the query, make another address. Case and spacing in the event and the passage do not matter, and another `change` label is still the same item. Proposing it again returns the first row, in the same turn or in a later turn that read the page again. The first wording and label stay.

On a page the agent chooses the passage, so quoting a longer or shorter part of the same announcement, naming the event differently, or reading the page through another address that redirects to it, still adds a row. So does a page that changed at the same address, if the quoted words changed. The store does not guess that two passages mean the same item. [#818](https://github.com/lina-system/lina/issues/818) groups items.

Two agents that cite the same announcement keep a row each. `memory.feed_withdraw` takes one back. An agent can take back its own. The person, outside an agent scope, can take back any row they hold. The row is then hidden from every read, and a replay does not bring it back.

Forgetting the source, its message or the passage deletes the contributions that rest on it. If an MCP tool answered a page before `read` brought it, forgetting the last `read` of it deletes them too. The row that [forgetting](pages.md#scopes-rls-and-trust-grades) removes leaves no mark in the feed, so an agent that reads the page anew can propose it again.

## Who reads what

| Reader | Sees |
| --- | --- |
| An agent | Its own rows for the current person and their groups (`lina_agent_rows`, `public.lina_apply_holder_rls`) |
| The person | `memory.feed_owner_contributions`: the rows of every agent held by the person or a group they belong to, with the passage |
| Another person, or a group's nonmember | Nothing |

`memory.feed_owner_contributions` raises `insufficient_privilege` in an agent scope, so listing every agent's items for the person gives no agent access to another's page or passage. It leaves out a row whose passage no longer matches its digest.

`GET /api/lina/feed/contributions` ([memory.yaml](../../contracts/openapi/memory.yaml)) serves that list, newest first, to an [owner device](README.md#owner-client-gate) only. `limit` is 1 to 200. Send `next` as `before` to read on.

## How a turn's reading ended

`GET /api/lina/feed/turns/{turn}/coverage` answers an owner device, and `feed::coverage` in `core/src/memory/feed.rs` also an agent about its own turn. It takes the best answer of each web address the `read` tool was given in the turn from `memory.source_reads`, with the code, status and wait of a failure. An address with a page is better than one without text, and that is better than a failure.

| `outcome` | Meaning |
| --- | --- |
| `nothing_read` | No web address was read, or the turn is not the person's |
| `failed` | No address answered |
| `partial` | Some addresses did not answer, or answered with something that has no text to check. There may be news the core cannot vouch for, also when `added` is not 0 |
| `no_changes` | Every address answered with a page or feed, and the turn added nothing |
| `updated` | Every address answered with a page or feed, and the turn added something |

Each address has its own `outcome`: `read`, `empty` (a page or feed that says nothing), `no_text` (an image, sound or video, or a binary file in an archive) or `failed`. A document that could not be converted, a broken image and a binary file of an unknown kind are `failed` with the code `unreadable_document`.

The outcome does not say how the turn itself ended.

A feed that holds more entries than the agent saw answers with `entries_total` above `entries_shown`. That does not make the outcome `partial`. The model calls of the same turn are in `public.model_calls` under its `turn_id`.

## Adding another source

A public page, or an RSS 2.0, Atom or RSS 1.0 feed, needs no code and no setting: the agent reads its address and proposes from it, and the person can follow it by that address. Before you suggest one, check that its `robots.txt` and terms allow it and that it needs no sign-in. A source of another kind needs a reader that brings its text as a `web_page` through the `read` tool with an address, and entries with an identifier, dates and ranges if it lists several items. The store then checks it like any other. An MCP answer does not qualify, because its address is only what the caller wrote.

## What the person chooses

The person chooses the topics and sources their agents follow, and says what they think of single items. Migration `0381` keeps both. Every row belongs to the person (`holder`), so the choices stay when the person changes agents.

| Table | Holds |
| --- | --- |
| `memory.feed_settings` | One row for each person: the settings revision, and the lock that every change and publication takes |
| `memory.feed_follows` | A topic or source, the agents that check it, the interval, `active` or `paused`, and a revision. A removed follow keeps its row with `removed_at` |
| `memory.feed_feedback` | Append-only signals on an item, topic or source. An undo is a later row whose `undoes` names the row it takes back |
| `memory.feed_requests` | The change each client request made, so a retry gets it again and changes nothing |

These choices affect the feed alone. They never create a [standing rule](pages.md), a permission, a goal, a to-do, a notice or a message.

Item ids are opaque text until [#818](https://github.com/lina-system/lina/issues/818) defines cards.

### Check interval

A follow with no chosen interval is checked every 6 hours, at any hour. That default is provisional and is set only in `memory.feed_default_check_minutes()`. The shortest interval is 15 minutes, the same spacing as [routines](routines.md). The settings response returns the interval in effect for each follow.

## Signals and how they combine

| Signal | Target | Effect |
| --- | --- | --- |
| `read` | item | Marks it as read. No preference, no permission |
| `save` | item | Keeps it as saved |
| `hide` | item | Marks this one item as hidden, after a refresh too |
| `fewer` | item, topic, source | Asks for fewer like it. Blocks nothing |
| `exclude` | topic | No agent checks it, and an item an agent proposes under that name is refused. Items already proposed, or proposed under another name, can still appear |
| `exclude` | source | Keeps everything from its address out, whichever agent finds it, and refuses new items from it |

One rule resolves contradictory signals. **A signal stands until it is undone, and among standing signals the most restrictive wins, whatever their order.** Excluding wins over following and over `fewer`. Hiding wins over saving. A signal that already stands is not recorded again, so one undo restores exactly what held before. An explicit signal is never replaced by an inference.

Names compare without regard to case or repeated spaces. `preferences::compared` tells an address from a name in words: an address starts with `http://` or `https://`, or with a full host name such as `example.com/club`.

An address is compared in the form that [replays](#replays-and-removal) use (`normal_address`), without the scheme, a leading `www.` and the ports 80 and 443, and without regard to case. The host and the path are compared separately. An excluded address covers every address below it at any port, but not its subdomains. An excluded address that names another port covers that port only, and one that names a route such as `#/club` covers that route only.

A source named in words, such as a newspaper's title, keeps every word, also after a `#`. It covers only what an agent reports under that name in `publisher`, not the addresses of its site. A name that says nothing, such as `/#top`, is refused.

`memory.feed_owner_contributions` leaves out a contribution when an excluded address covers the page read, the page a redirect led to or the link, whichever agent proposed it. The core parses these addresses when it adds the contribution and keeps them in `feed_contributions.places`. A row from before migration `0381` gets them when the person next excludes a source. The row stays, so an undo shows it again.

A contribution names no topic and no item id yet. Until [#818](https://github.com/lina-system/lina/issues/818) defines cards, an excluded topic, or a source excluded in words, acts only on new proposals and on what `feed_checks`, `feed_excluded` and `feed_publish_check` answer, and hiding acts only on what `feed_item_states` answers. The explanation of each signal says so.

## What an agent can learn

| Caller | Can read |
| --- | --- |
| The person, outside an agent scope | All their follows, their feedback and what holds for an item |
| An agent | The follows that name it (`feed_follows_readers`), and `memory.feed_checks()` for those to check now |
| Another person, or an agent acting for them | Nothing (`public.lina_apply_holder_rls`) |

An agent cannot read feedback. To respect an exclusion, it asks `memory.feed_excluded(topics, sources)` about a candidate it already holds and gets yes or no. The answer never names the topic or source that matched, or the agent that holds it. An agent that guesses a name can still learn whether that name is excluded. `memory.feed_publish_check` answers `unassigned` for a follow that does not name the agent, whether or not it exists.

## Publishing under changed settings

`memory.feed_contribute` takes the shared lock described here before it asks `feed_excluded`, so an exclusion that commits while an agent proposes is seen. For a person who never chose anything it first makes the settings row, at revision 0, so that there is one to lock. What the person reads stays the same.

A check can outlive the settings it started with. The transaction that publishes calls `preferences::publish_check` (`core/src/memory/feed/preferences.rs`) before its write and publishes only on `Allowed`. The call takes a shared lock on the person's settings row, and every change takes that row exclusively:

- A change that commits first is seen, and the answer is `Paused`, `Removed`, `Unassigned` or `Excluded`.
- A change that comes later waits until the publication ends.

The settings revision rises with every change to a follow and with each new or undone exclusion. A check compares it with the revision `checks` gave it at the start to tell that something changed.

## Feed settings API

The routes under `/api/lina/feed` ([memory.yaml](../../contracts/openapi/memory.yaml)) answer an [owner device](README.md#owner-client-gate) only.

- `GET /feed/settings` returns the follows, the feedback in effect, the agents that can check something and `guide`, the words for a person who follows nothing yet.
- Each change returns an `explanation` to show: its effect, which agents check the subject and when, and which follows an exclusion stops. It names an agent that is no longer there as one that checks nothing.
- Each change carries a `request_id` the client makes once. A retry sends the same one and gets the change it made, also when an agent it names is gone since. Only the explanation follows the agents there are now. Another change with that id gets `409 request_reused`.
- A change to a follow carries the `revision` read last. `409 stale` returns the follow as it is now in `current`.
