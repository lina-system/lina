# Information feed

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
2. It is a `web_page` that the runtime's own `read` tool brought in this turn, at one public host name (`not_outside`). An MCP answer is also kept as a `web_page`, at an address its caller wrote, so the kind alone proves nothing. A file, message, chat, World post or other tool result is refused. So are IP addresses, private host names, `ts.net` names and addresses that hold credentials. The core makes the address check before it calls the store: it parses the address, so another spelling of a private address is private too, and uses the host rule that approvals use (`policy::private_host`). After a redirect, the address the page was at must be public as well. **Exception:** a `read` of several addresses in one call keeps only the addresses asked for, so there a redirect to a private address is not noticed.
3. Its message is not forgotten (`source_gone`), its body is held (`not_held`) and the body matches its digest (`source_changed`).
4. The passage of 10 to 2,000 characters occurs in the body exactly (`passage_missing`), does not start or end inside a number, as "55" does in "55,000", or between two Latin letters of one word, as "may 5" does in "dismay 5" (`passage_cut`), and is not forgotten (`passage_forgotten`).
5. The link is the page's address or is written out on the page, and is public by the same check as the page (`unsupported_link`).
6. The passage names the event, or a heading it stands under does (`unsupported_event`). Headings are the lines that start with `#` in the page's text. A heading holds from its own line to the next heading of its level or a higher one. If the passage occurs more than once, the first place under a heading that names the event counts.
7. The passage names the day in `event_on`, and the page names its year (`unsupported_event_date`). Where the passage gives that month another year, the day is refused. A number from 1900 to 2099 after a date is its year, unless one of these shows that it is a count:

   - directly after it, one of the signs `%`, `‰`, `°`, `€`, `£` and `₩`, but not `$`;
   - directly after it, `명`, `원`, `석`, `개`, `장` or `대`, also with `여` before it, as in `2000여 명`. The word must end there or with `을`, `를`, `이`, `가`, `은`, `에`, `의`, `만`, `씩`, `까지` or `으로`. `대만` is no counter;
   - after a space, only `명`, `명을`, `명이`, `명은` or `원`.

   So `3월 5일 2000명` gives March no year, but `2000명에게`, `2000원부터`, `2000만 원` and `2000 개` do. English words after the number do not matter. In doubt it is the year, because a wrong year is worse than a refused day.
8. Every number, date and time in the title and summary occurs in the passage. Every quoted name occurs there or in the event's name (`unsupported_text`, with what is missing).

A day counts for rules 7 and 8 only if it is also a day when the 40 characters after the passage are read with it. So "March 5 - 20", cut from "March 5 - 20% off", gives no March 20.

The title, event, summary and reason must hold more than blanks and stay within their length (`invalid`). Line breaks, no-break spaces, zero width spaces, word joiners, Hangul fillers and braille blanks count as blanks here.

The agent can name a page by the address it passed to `read` or by the one the result shows after a redirect, of which the core keeps the first 500 characters. Both are compared in the form that [replays](#replays-and-removal) use. A page from a read of several addresses in one call can be named only by the address asked for.

These forms count as equal, so a summary can be in another language than its page:

| On the page | Also accepted in the summary |
| --- | --- |
| `2027-03-05`, `5 March`, `March 5th`, `3월 5일` | Each of the others |
| `March 5-7`, `1-3 October`, `3월 5일~7일`, `2027. 3. 5.부터 3. 12.까지` | The first and the last day. The days between are not |
| `19:00`, `19시` | `7 pm`, `오후 7시`; `noon` for `12:00` and `midnight` for `0:00` |
| `오후 7시 반` | `19:30`, `7:30 pm`. `오후 3시간` is a length and gives no time |
| `September 9`, with `2027` elsewhere on the page | `September 9, 2027`, unless the store finds a year with any date in the passage |
| `55,000` | `55000` |

A number after a day is the last day of a range only in the forms below. They leave out the common cases in which the number is a price, a count, a length or a time, but not every one ([limits](#what-the-support-rule-cannot-catch)). The range stands on one line. Where it names its month once, its days are in order.

| Written as | Counts as a range |
| --- | --- |
| `March 5-7`, `March 5 to 7` | Before the end of the statement, a year, a mark or a word such as "at" or "from". Not in `March 5-20% off`, `March 5-12 artists`, `March 5-10 in stock` or `March 5 to 16 and 17 year olds`, and so not in `Open March 5-7 in Seoul` either. `until` never joins days: `March 5 until 7` may be a time |
| `March 5 - 7`, `3월 5일 - 7일` | Only before the end of the statement or a year, and in Korean also before `까지` |
| `5-7 March`, `5 to 7 March` | Yes, unless a day follows, as in `Ages 8-12 March 5`. `5 - 7 March` does not |
| `3월 5일~7일` | Yes, unless a word such as `간`, `동안`, `이내`, `이상` or `남음` follows |
| `3월 5일부터 7일까지` | Only with `까지` |
| `2027.3.5~3.7`, `2027.3.5-3.7` | Yes, unless `%`, a unit or any Latin letter follows, as in `3.7%`, `3.7km` or `10.30 Uhr`. `2027.3.5 - 3.7` and `2027-03-05-10-30` do not |
| `2027.12.28~1.3` | Yes, but January 3 gets no year: `event_on` and "January 3, 2027" are refused |

Otherwise the number stays a plain number: the passage supports "20% off" and no March 20. A summary can repeat a range the rule does not recognize only together with the words that follow it. For "Open March 5 - 7 at the main hall." it can say "open March 5 - 7 at the main hall". "Open March 5 - 7." is refused, because there the full stop makes 7 a day.

### What the support rule cannot catch

The rule compares figures, dates and quoted names. It does not read meaning, and no model is called, so an accepted summary is not a proven one. It accepts:

- a wrong claim that has no number, date or quoted name, such as "sold out" for "on sale", or "the strike will go ahead on April 8" for "the strike planned for 8 April is cancelled";
- a passage about something else under a heading that names the event: below the heading "Harbor Festival", the passage "Subscribe to our newsletter for updates." carries "The Harbor Festival is cancelled because of a fire.";
- a `change` that does not fit the passage, or an event name that is a common word;
- a number that is in the passage but belongs to something else, or has another unit or currency;
- a number directly after a month's name as its day, also in "in March 12 artists perform" or on the next line;
- a number directly before a month's name as its day, also in "Ages 8-12 March 5";
- the number in a range form as its last day, where a counted thing follows in a way the rule does not know: `March 5-12 2000 seats`, `March 5 - 12` with "artists" on the next line, `3월 5일 ~ 14일 무료 체험`;
- a number or time other than a day in a passage that stops before the words that give it its meaning, such as "오후 7시" from "오후 7시 반";
- a passage cut inside a word at a letter the store does not know as Latin: some Vietnamese letters such as `ấ`, a letter with a separate combining accent, and full-width letters;
- a number written as a word, and a name without quotation marks;
- a year that the page names for something else, where the store finds no year with the passage's own date. It finds none in "5 March (Thu) 2026" or "March 5, Thursday, 2026", because of what stands between, nor in "5 March 1899", because of the range, nor in "5 March 2026 원 데이 행사", because a separate `원` or `명` counts as a counter also where it begins the next phrase;
- a year that the page names for something else, where the passage stops just before its own: "Harbor opens on 5 March", cut from "Harbor opens on 5 March 2026.", carries 5 March 2027 if the page names 2027. The text after the passage is checked for the day only;
- the year of another day in the same month: "Held on 5 March 2026. Next on 12 March 2027." carries 5 March 2027;
- a count from 1900 to 2099 as the year of the date before it: "March 5, 2026 seats are free" carries 5 March 2026;
- a page on a public address that is itself wrong, or that is LINA served on the person's own domain.

It also refuses some true summaries: a day in `event_on` when a count from 1900 to 2099 after the date is taken for another year, as in "March 5, 2000 people can come", "5 March. 2000 seats are free" or `3월 5일 2000 포인트`, a summary with such a count directly after the date when the passage gives that month another year ("On March 5, 2000 seats are free." for "On March 5, 2027 there are 2000 seats."), "March 5" for `3/5`, "55 thousand" for `55,000`, a large Korean unit for another notation (`250만` for `2.5 million`, `12,000` for `1만 2천`), a digit for a number word ("3" for "three") and a derived number ("50%" for "half price"). It refuses a passage that starts or ends between a Latin letter and `×` or `÷`, which it takes for letters. The agent can repeat the page's own form or cite a longer passage. A reader sees the passage beside the summary.

## Replays and removal

The agent, the holder, the page's address, the event and the passage identify a contribution. The address is the one passed to `read`, compared in one form, which `normal_address` in `core/src/memory/feed.rs` makes. It parses the address as a reader does, so a Korean path counts the same raw and percent-encoded. It drops user info, the dot after the host, the default port, an empty query, slashes at the end of the path, and a fragment, unless the fragment starts with `/` or `!` and so names a route. Other differences, such as upper case in the path or the order of the query, make another address. Case and spacing in the event and the passage do not matter, and another `change` label is still the same item. Proposing it again returns the first row, in the same turn or in a later turn that read the page again. The first wording and label stay.

The agent chooses the passage, so quoting a longer or shorter part of the same announcement, naming the event differently, or reading the page through another address that redirects to it or with another filter in `?q=`, still adds a row. The store does not guess that two passages mean the same item. [#816](https://github.com/lina-system/lina/issues/816) adds a stable entry key and revision, and [cards](#cards) group the rows.

Two agents that cite the same announcement keep a row each. `memory.feed_withdraw` takes one back. An agent can take back its own. The person, outside an agent scope, can take back any row they hold. The row is then hidden from every read, and a replay does not bring it back.

Forgetting the source, its message or the passage deletes the contributions that rest on it. If an MCP tool answered a page before `read` brought it, forgetting the last `read` of it deletes them too. The row that [forgetting](pages.md#scopes-rls-and-trust-grades) removes leaves no mark in the feed, so an agent that reads the page anew can propose it again.

## Cards

A card is one announcement and its change, with every report of it that the reader may read. A report is one row of `memory.feed_contributions`. A cancellation, a new day or a correction is a card of its own, linked with the first, also when its page has the same address. Cards are computed at each read (`memory.feed_cards`, migration `0387`) and `core/src/memory/feed/cards.rs` puts them together. No model is called. There is no route for them yet.

A card shows the title, summary and day of its latest report, the earliest known publication date, the latest read, each agent once and all its reports. All of these are computed again when a report is removed.

### Which reports share a card

`memory.feed_card_facts` gives each report a key when it is added, from the event's name, its day or year, the change, the words of the passage and what it reads in them: every further time, day, number and price, and the conditions below. Reports with one key share a card. Without `event_on` the year is one the passage gives, and only without that the year of the read.

A pair with the same event name, year, day and change also shares a card where one of these holds (`memory.feed_same_report`):

- **Same quote:** one passage holds the other's words, and the longer passage stands on the page of the shorter report. What a page added since is news. A report that names no day can join a card this way too, if it fits only one.
- **Equal figures:** both give the same further figures, and they name a day.
- **Fewer figures:** the event has a day, and the further figures of one report are all among the other's. They must include a time or a day, because two events may share a price. The fuller report may add no other day, and no time if the other states one: an extra show is news.

Figures never join two reports in these cases:

- The change is `changed`. Two changes of one event may name the same time.
- One passage says that the event is cancelled, postponed, sold out or reinstated, in English or Korean, and the other does not. This holds whatever `change` the agent chose. So does free entry in one and a price in the other. The words are listed in `memory.feed_states` alone.
- The number is the same but the currency or the Korean unit is not: $20 and €20, or `5만원` and `5천원`.
- Both read one address, and a figure of only one report is not on the page the other read. That page changed. A third site with the old words does not join the two.

A figure that each has and the other lacks is a conflict. **A report that fits two others which do not fit each other is uncertain and stays alone.** The whole set decides, so the order of arrival does not matter. A linked card of the same change is marked `unsure` when the day is the same or one of the two names none, because it may be the same announcement.

How far two reports may differ is provisional. That a minor edit updates its card with the latest words is provisional too, and is set in `memory.feed_minor_edit_in_place()`.

Known limits:

- **Two sites can name another hall or performer beside the same time.** "At 19:00 in the main hall" on one site and "at 19:00 in the east hall" on another are one card, and if the person hid the first, the second stays hidden. The rules compare figures, names and the listed conditions, not meaning. Two events of one name on one day at one time are also one card, in two cities too. A split corrects it.
- Two sites that share only a price or a count stay apart. So do two sites that give only the day, or only say that the event is cancelled, in different words, and a site that adds "doors open at 18:00". Of ten pairs of ordinary reports in `core/tests/fixtures/feed_card_pairs.json`, eight share a card.
- Two sites that name the event differently get two cards without a link. "New Year Concert 2028" on 31 December 2027 and the same concert without the year get two linked cards.
- `5만5000원` and `55,000원` are one price but two cards.
- "19:00" and "19:00, 55,000 won" share a card until a third site reports "19:00, 800 seats". Then all three stand alone, because the first fits both others.
- A report whose page no longer matches its digest is not shown, but it still counts for the grouping.

### Ids

A card's id is the least key of its reports, so the same reports have the same id for every reader and in any order. It can change when a report comes or goes. Every key of a card opens it, so an id seen before stays good, also when its report was taken back and one card still fits it. After a split it opens what stayed. An id whose reports were all forgotten opens nothing. After a join the card has the id of the card joined into.

### What the person said

A signal on a card covers the keys of all its reports (`memory.feed_signal_parts`), and a later report that joins a wholly covered card is covered too. Giving a signal again covers what the card has got since. A card is read or hidden only if every report in it is covered, so no news is hidden with an old report. When a conflicting report takes a hidden card apart, only the conflicting report appears.

`read` and `hide` do not reach a report that brings news to its card (`memory.feed_news`). The card then appears again as unread, with the new words, and stays saved. News is:

- words that did not stand on the page when it was last read, from an address the card already has. Unchanged text stays hidden after a refresh;
- free entry that no other report of the card mentions.

A report being added and a signal wait for each other, so a hide covers a report that arrives at the same moment. What a person excluded does not change which reports a signal covers. A person who joins a group later can see an uncovered report of that group on a card they had hidden.

`cards::join` records that two cards are one, `cards::split` that some reports are another announcement, and `cards::undo` takes either back. A correction is a row of `memory.feed_card_corrections`. It holds for that person only, wins over the rules above and changes no report. A later report with the words of a split-out report follows it, and a later report from that report's page does not go back to the first card. In a joined card, one hidden part hides the card. A split card starts unread, not saved and not hidden.

### Exclusions

An excluded topic takes every card of an event and its year away, whichever agent named the topic for any report of it, and also when the event has that name. An excluded source, as an address or in words, takes its own reports away, and the card keeps the others. `memory.feed_item_labels` holds the topics and the publisher of a report, and only `cards::label` writes it.

**Not covered yet:** no agent tool calls `cards::label`. Until [#816](https://github.com/lina-system/lina/issues/816) is connected, an excluded topic acts on cards only through the event's name, and a source excluded in words does not act on them. `memory.feed_owner_contributions` lists reports, not cards, and applies neither topics nor hiding.

## Who reads what

| Reader | Sees |
| --- | --- |
| An agent | Its own rows for the current person and their groups (`lina_agent_rows`, `public.lina_apply_holder_rls`) |
| The person | `memory.feed_cards`, and `memory.feed_owner_contributions`: the rows of every agent held by the person or a group they belong to, with the passage |
| Another person, or a group's nonmember | Nothing |

`memory.feed_owner_contributions` raises `insufficient_privilege` in an agent scope, so listing every agent's items for the person gives no agent access to another's page or passage. It leaves out a row whose passage no longer matches its digest.

`GET /api/lina/feed/contributions` ([memory.yaml](../../contracts/openapi/memory.yaml)) serves that list, newest first, to an [owner device](README.md#owner-client-gate) only. `limit` is 1 to 200. Send `next` as `before` to read on.

## What the person chooses

The person chooses the topics and sources their agents follow, and says what they think of single items. Migration `0381` keeps both. Every row belongs to the person (`holder`), so the choices stay when the person changes agents.

| Table | Holds |
| --- | --- |
| `memory.feed_settings` | One row for each person: the settings revision, and the lock that every change and publication takes |
| `memory.feed_follows` | A topic or source, the agents that check it, the interval, `active` or `paused`, and a revision. A removed follow keeps its row with `removed_at` |
| `memory.feed_feedback` | Append-only signals on an item, topic or source. An undo is a later row whose `undoes` names the row it takes back |
| `memory.feed_requests` | The change each client request made, so a retry gets it again and changes nothing |

These choices affect the feed alone. They never create a [standing rule](pages.md), a permission, a goal, a to-do, a notice or a message.

An item is a [card](#cards), and its id is the card's.

### Check interval

A follow with no chosen interval is checked every 6 hours, at any hour. That default is provisional and is set only in `memory.feed_default_check_minutes()`. The shortest interval is 15 minutes, the same spacing as [routines](routines.md). The settings response returns the interval in effect for each follow.

## Signals and how they combine

| Signal | Target | Effect |
| --- | --- | --- |
| `read` | item | Marks it as read. No preference, no permission |
| `save` | item | Keeps it as saved |
| `hide` | item | Hides this card, after a refresh and a new report of the same too. A later change to the event still appears |
| `fewer` | item, topic, source | Asks for fewer like it. Blocks nothing |
| `exclude` | topic | No agent checks it, and its cards leave the feed as far as [reports name topics](#exclusions) |
| `exclude` | source | Keeps everything from its address out, whichever agent finds it |

One rule resolves contradictory signals. **A signal stands until it is undone, and among standing signals the most restrictive wins, whatever their order.** Excluding wins over following and over `fewer`. Hiding wins over saving. A signal that already stands is not recorded again, so one undo restores exactly what held before. An explicit signal is never replaced by an inference.

Names compare without regard to case or repeated spaces. `preferences::compared` tells an address from a name in words: an address starts with `http://` or `https://`, or with a full host name such as `example.com/club`. So "Node.js" is the address `node.js`, and the answer to an exclusion says "pages at node.js". White space and common invisible characters around a name are left out. A variation selector at the end of an address stays, because it can belong to an emoji. Any other form, such as `//example.com/club` or `<https://example.com>`, is a name in words.

An address is compared in the form that [replays](#replays-and-removal) use (`normal_address`), without the scheme, a leading `www.` and the ports 80 and 443, and without regard to case. The host and the path are compared separately. An excluded address covers every address below it at any port, but not its subdomains. An excluded address that names another port covers that port only, and one that names a route such as `#/club` covers that route only. `*.example.com` covers no subdomain either. An address with a doubled slash, an escaped slash or another query is another address: excluding `example.com/club?id=1` does not cover `example.com/club?id=1&page=2`.

A source named in words, such as a newspaper's title, keeps every word, also after a `#`. It covers only what an agent reports under that name, not the addresses of its site. A name that says nothing, such as `/#top` or punctuation alone, is refused.

`memory.feed_owner_contributions` leaves out a contribution when an excluded address covers the page read, the page a redirect led to or the link, whichever agent proposed it. The core parses these addresses when it adds the contribution and keeps them in `feed_contributions.places`. The row stays, so an undo shows it again. There are two exceptions:

- A read of several addresses in one call keeps no address after a redirect, so an exclusion of the page a redirect led to does not apply there.
- A row from before migration `0381` gets its addresses when the person next excludes a source, or when its agent next adds an item. A person who joins a group after excluding a source can see such a row of the group until then.

That list of contributions applies no excluded topic, no source excluded in words and no hiding. [Cards](#exclusions) do.

## What an agent can learn

| Caller | Can read |
| --- | --- |
| The person, outside an agent scope | All their follows, their feedback and what holds for an item |
| An agent | The follows that name it (`feed_follows_readers`), and `memory.feed_checks()` for those to check now |
| Another person, or an agent acting for them | Nothing (`public.lina_apply_holder_rls`) |

An agent cannot read feedback. To respect an exclusion, it asks `memory.feed_excluded(topics, sources)` about a candidate it already holds and gets yes or no. The answer never names the topic or source that matched, or the agent that holds it. An agent that guesses a name can still learn whether that name is excluded. `memory.feed_publish_check` answers `unassigned` for a follow that does not name the agent, whether or not it exists.

## Publishing under changed settings

A check can outlive the settings it started with. The transaction that publishes calls `preferences::publish_check` (`core/src/memory/feed/preferences.rs`) before its write and publishes only on `Allowed`. The call takes a shared lock on the person's settings row, and every change takes that row exclusively:

- A change that commits first is seen, and the answer is `Paused`, `Removed`, `Unassigned` or `Excluded`.
- A change that comes later waits until the publication ends.

The settings revision rises with every change to a follow and with each new or undone exclusion. A check compares it with the revision `checks` gave it at the start to tell that something changed.

## Feed settings API

The routes under `/api/lina/feed` ([memory.yaml](../../contracts/openapi/memory.yaml)) answer an [owner device](README.md#owner-client-gate) only.

- `GET /feed/settings` returns the follows, the feedback in effect, the agents that can check something and `guide`, the words for a person who follows nothing yet.
- Each change returns an `explanation` to show: its effect, which agents check the subject and when, and which follows an exclusion stops. The explanation of a follow that no agent checks names each reason: the exclusions that cover it, a pause, and agents that are no longer there. The answer to a signal or an undo does not name agents that are no longer there. A follow that is paused, or that another exclusion already covers, is not listed as stopped.
- Each change carries a `request_id` the client makes once. A retry sends the same one and gets the change it made, also when an agent it names is gone since. Only the explanation follows the agents there are now. Another change with that id gets `409 request_reused`.
- A change to a follow carries the `revision` read last. `409 stale` returns the follow as it is now in `current`.
