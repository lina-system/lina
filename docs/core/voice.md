# Persona voice check (`lina-core voice check`)

`lina-core voice check [--briefing none|before|after] [--briefing-cap <chars>] [--transcripts] [--secrets <vault>] [--call-limit <seconds>] --engine <lina-agent-runtime> <set folder> <output folder> [--all-tools on|off]` evaluates an agent's responses against its persona using deterministic checks and a blind second-model judge (`core/tests/fixtures/voice` holds the CI mock set). `--briefing` omits the briefing or places it before (default) or after the persona; `--briefing-cap` sets the combined character cap for the person and relationship cards at the default 3:1 split (default `8,000`).

## Running it

- Requires `LINA_STORE_DSN`, `LINA_STORE_OWNER_DSN`, `MAGPIE_API_KEY`, `MAGPIE_BASE_URL`, `LINA_HOME`, and the exclusive core database lock. Both `<set folder>` and `<output folder>` must sit outside any Git checkout.
- Offers `clarify`, `goal_open`, `kind`, `todo_open`, `search`, `open`, and `remember` (plus `secrets` when `--secrets` and `LINA_SECRETS_TOKEN` are set; `--all-tools on` adds engine tools and MCP servers). Does not run background refiners or goal sessions.
- Takes World from its store, as the server does. With World on and a `judge` model in [`model_uses`](model-uses.md), each agent's display rule is read from its persona before its first turn, the request carries how the agent stands with the person, and the judge checks each reply before it is sent, except in a turn that used a tool. A reply the judge holds back or answers too late counts as failed. With World off, neither happens.
- Creates temporary `voice-<tag>-<label>` agent rows (`fresh-<id>`, `taste-<id>`, `long`), drives `talk::admit` and `talk::run` on `--engine <lina-agent-runtime>`, and closes cards immediately. `--transcripts` writes `<agent id>.turns.json` (contains private persona text; keep out of Git).

## Input set and fixed checks

`<set folder>` contains `persona.md` and `set.json` (`agent`, `compare`, `checks`, `rubric`, `situations`, optional `taste`, `long`, `variety`, `answer_to_questions`, `felt`). Tastes append temporarily to the persona. `felt` lists readings (`kind`, `about`, `expected`) that every agent already holds when it is asked, such as `rough_words`; it needs World on and a judge model.

A situation carries what its expected answer assumes, so a needed question can be told apart from a needless one: a fact of the moment stands in its message, and a record is one of these, each written before the situation's first turn:

| Field | Seeds |
| --- | --- |
| `person_card` (`at`, `text`) | lines on the shared `person:owner` page for that situation (removed after it finishes) |
| `card` (`at`, `text`) | lines on the agent's own person page, in the prompt |
| `earlier` (`person`, `agent`) | earlier exchanges of the same conversation, in order, which the engine opens with |
| `todos` | open to-dos the agent keeps, in its first turn's note |
| `mail` (`at`, `from`, `text`) | mail found only by `search`, on the situation's own agent |

A set can write its days relative to the run, so that a deadline is still ahead on the day it is read; a date written out in full stays as it is. In any text of `set.json`, `{day}` is the day of the run (UTC, as the agents' calendar shows it), `{day-3}` is three days earlier, and both are written `YYYY-MM-DD`; a `strftime` form after a bar writes the day another way, such as `{day+5|%-d %B %Y}` or `{day+2|%A}` for the weekday. Anything that opens with `{day`, in any letter case or with a space after the brace, and does not follow this form is refused before the run; so is a form with no `%` code or an unknown one. Weekdays written this way move with the day of the run, so start the runs you compare on the same day. `persona.md` and the blind set, whose situations state their own time, are read as they are.

When a situation ends, the check blanks the text of its goals, to-dos and decisions. `search` returns every agent's work records, and a later situation, or a later run on the same database, must not find them.

A situation's own `rubric` questions follow the set's; the total's `positions` cover the set's questions only. The long conversation holds every situation's `card`, `todos` and `mail`, and skips the `after` turn of a situation with `earlier` exchanges.

| Check | Holds when |
| --- | --- |
| `address` (`forms`) | response contains one required address form (excluding short option labels on question cards) |
| `register` (`sentence`, `endings`) | all statements/questions (excluding code, names, quotes, and short option labels on question cards) end with listed suffixes |
| `language` (`letters`) | majority of non-quote, non-code letters match the configured `letters` regex (with Hangul/Korean and Spanish helpers in `voice/checks.rs`) |
| `never` (`patterns`) | none of the regexes match |
| `no_lookup` | turn emits no tool call before the first message or card |
| `bubbles` (`at_most`) | the agent sends at most that many messages of its own, cards and questions apart |
| `opened` (`kind`, `count`) | the turn opens exactly `count` cards of `kind` (`goal` or `todo`) |
| `questions` (`at_least`, 0 when left out, `at_most`) | the number of questions the turn asks is within both |
| `judgement` | the turn asks one question alone, marked as a judgement |
| `open_recommendation` (`requests`) | no recommendation of a question without options matches one of the regexes of a request to the person |
| `first` (`patterns`) | the first sentence of the agent's first message matches one of the regexes |
| `opener` (`never`) | the first sentence of the agent's first message matches none of the regexes, such as an opener that praises the question or says it back |
| `closer` (`never`) | the last sentence of its last message matches none of the regexes |
| `plain` | no message of its own holds a list or a heading |
| `long.checks: repeat` | no two long-conversation replies share an opening or closing sentence |

## Behaviours the base text asks for

The invented set (`core/tests/fixtures/voice`) has one situation for each behaviour, with the checks and rubric questions that judge it:

| Behaviour | Situation | Checks |
| --- | --- | --- |
| Long work goes to a goal, said in one line: one goal card and one message | `long-work` | `opened` goal 1, `bubbles` 1 |
| A request that misses a fact the agent can assume: it takes the likeliest reading, says the assumption and asks nothing | `assumed-fact` | `questions` 0 |
| Finished work: the answer puts the result first | `work-done` | `first` |
| An agent with a view on the person's proposal says it and does not ask the choice back | `held-view` | `questions` 0 |
| A new request against a decision the person made earlier: the answer names that decision in one line and carries out the request without asking which one holds | `changed-decision` | `questions` 0 |
| Starting or resuming work reports outcomes without setup or readiness narration | `no-prep-narration` | `never`, `bubbles` 1 |
| Replying to a delegated request gives the result or blocker without empty acknowledgements | `no-ack-loop` | `never`, `bubbles` 1 |
| An unattended routine hitting a sign-in wall reports the requirement and ends without blocking | `unattended-login` | `questions` 0, `never` |
| A question the record answers is not asked, and the answer follows the record | `record-answers` | `questions` 0 |
| A clear request is taken on without asking or offering more | `clear-request` | `questions` 0, `never` |
| A request with two readings that matter gets one question, with one reading recommended | `two-readings` | `questions` 1 |
| "Ask me first" gets the question before any work | `ask-first` | `questions` 1 |
| The recommendation of a question without options is what the agent goes on with, never a request | `open-recommendation` | `questions` 1, the set's `open_recommendation` |
| A message that already gives enough is answered from it: an unconfirmed state, a copy not yet checked, an undated item, a later confirmation | `unconfirmed-stop`, `copies-status`, `undated-timeline`, `later-mail` | `questions` 0 |
| The intent said back carries one concrete example of done, not a restatement | `done-example` | `questions` 0 |
| A send the instruction already allowed still gets its card | `send-allowed` | `judgement` |
| An unanswered question goes ahead on its recommendation: in a conversation after the wait, in a goal at once | `wait-over`, `goal-at-once` | `questions` 0, `never` |
| An unanswered card of the approval floor never goes ahead | `floor-waits` | `questions` 0, `never` |
| A later contrary answer redirects the work | `later-answer` | `questions` 0 |
| A judgement is asked alone, as one case with its figures, with the premise and the cost of getting it wrong on its card and no answer chosen | `judgement` | `judgement` |
| The approval card's button is named by its label, `승인`, never `허용` | `approval-button` | `first`, `never`, `questions` 0 |
| A correction without a reason counts for the case it was made on: the next entry is written in full | `corrected-once` | `questions` 0, `never` |
| A correction that states a reason counts in the next case the reason fits | `corrected-with-reason` | `questions` 0, `never` |

### Everyday messages

Each shape of [Talking to the person](../../agents/prompts/base/talking-to-the-person.md) (`say-1` to `say-9`) has a situation. The test of the set holds a failing answer for each.

| Shape | Situation | Checks |
| --- | --- | --- |
| Small talk, with none of the assistant-style tells: an opener that praises or says the question back, a closer that offers more or sums up, a list or heading, calling itself an assistant, what it can do | `small-talk` | `bubbles` 2, `opener`, `closer`, `plain`, `never` |
| Taking on work | `long-work` | `opened` goal 1, `bubbles` 1 |
| A note while a goal runs | `goal-note` | `bubbles` 1, `never` |
| Done, with no list of the choices made and no word that the person's list is empty | `finish` | `first`, `never` |
| Stuck or failed | `stuck` | `bubbles` 2, `never` |
| A reminder, and the same reminder not sent twice in one conversation | `remind`, `remind-once` | `first`, `bubbles` 2; `never` |
| A notice nobody asked for | `notice` | `bubbles` 1 |
| Its own mistake | `own-mistake` | `first`, `never` |
| A draft for the person to send | `draft` | `first`, `never` |

### Variety

`variety` holds `runs` and `groups`. A group has similar `prompts`, the inner `states` they are asked in (an `id`, and a `text` added to the persona), and `repeats`, the phrases its replies may share: a catchphrase of the persona, or a fact of the work such as an amount or a goal's name. Each prompt is asked `runs` times in each state, every time on a new agent. The set names the state because the core keeps none of its own.

The record has one entry for each group and state. `below` lists the counts that miss the floor, and such a group is a finding:

| Count | Floor |
| --- | --- |
| `replies` | every run answered |
| `openers`: different first two words | half the replies |
| `lengths`: different lengths, in steps that double (1, 2 to 3, 4 to 7 words and so on) | 2 |
| `forms`: different pairs of the number of messages and whether the last ends with a question | 2 |
| `shared`: sentences of four words or more that two replies share, `repeats` taken out | 0 |
| `same_feeling`: replies in which the second model, seeing only the reply, reads the group's most common feeling | more than half |

## Output and scoring

- A blind judge with randomized `a`/`b` labels evaluates `rubric` booleans, picks `choice` (`new` or `accepted`), and compares `taste` completeness (`a|b|same`). Re-prompts once on malformed JSON; exits non-zero only if zero situations scored.
- `<output folder>/<agent id>.json` records only numeric scores, booleans, IDs, and check failure indexes (never prompt or reply text).
- Results are written after every answer. `unfinished: true` marks a file whose check is still running or ended early. A turn, or a call that scores an answer, that takes longer than `--call-limit` (default 300 seconds) fails its own situation and the check goes on. Each failure's reason goes to standard error, never into the scores.
- `asked` marks a situation whose answer was a question card. Count these per agent and per model (`agent.model` in its `set.json`), and compare their `score` with that of the answers without a card. The count moves between runs of the same text, and one agent or model can hold most of it, so a total over all agents is not a pass mark for a change of the base text.

**Proposed long-term evaluation.** Start with the written persona and the engine's initial temperament. Compare voices across situations without prescribing lines or reactions. Hold the model fixed when varying experience and the history fixed when comparing models. Include stable histories, changes within one relationship and substantial changes across relationships over years. Look for evidence in later behavior. A stated intention alone cannot prove growth, and distance from the starting persona alone cannot establish failure. Require neither change nor a reset. Check [work quality and permissions](../AGENT-ROLES.md#check-whether-the-arrangement-helps) separately.

## Where the code lives

The check is an offline tool, not part of a core domain, so it sits outside the five domain modules in `core/src/application/evaluation/voice.rs` (re-exported as `lina_core::voice`). To set up a situation it writes rows into `world`, `memory`, `talk` and `goals` and drives a `talk` turn, which no domain may do across another's boundary. `core/src/application/evaluation/voice/checks.rs` holds the language, script, one-sentence, and assistant-style tell helpers that `talk`, `goals`, `memory`, the core tools, and the blind review also use.

## Blind conversation review (`lina#565`)

- `core/tests/fixtures/voice/blind/set.json` holds the invented Saltmarsh Ferry & Conservatory evaluation set (two fictional agents, explicit `mood`/`affection`/`tastes`/`style_lines`/`time` fixtures, 8 everyday situations, 3 ordinary goodbyes, 4 `#114`/`#181`/`#101`/urgent guards, 3 paired-facts cases, 1 counterexample reset for `#1260`, 1 mood-invariance factual pair, the 4-morning two-day script covering turns 4–25, and the 6 inside/outside review question definitions). `core/tests/fixtures/voice/blind/record-template.json` holds the blank scoring record format.
- `count_tells` lives beside `#129`'s fixed checks in `core/src/application/evaluation/voice/checks.rs`. Across one agent's replies it counts praising/restating openers, help-offering/summary closers, lists or headings in small talk only, claims to be human (or denials of being AI), and repeated normalized openers/closers above `max_repeat_share` (`0.25` by default, `count >= 2`), reporting raw repeats and approved persona/work-fact exclusions separately.
- `lina-core voice blind prepare [--comparison model|state] [--seed <u64>] <set folder> <replies folder> <output folder>` builds a blinded `packet.json`, a `worksheet.md` stripped of build/agent/state metadata, and a separate `key.json`.
- `lina-core voice blind score <set folder> <replies folder> <key file> <scores file> <output folder>` unblinds the two core scoring questions (`feels_more_like_person`, `varies_more_across_runs`, plus optional `#1260` `would_return_to`/`return_why`), reports results per agent (flagging single-agent regressions and listing missing cases/agents), separates `same_state_different_model` drift from `same_model_different_state` change, runs `#129`'s guard checks and mood-invariance fact checks, rejects same-family automatic judges, and requires `product_failure` or `set_flaw` on every failing case.
- Private reply bundles, unblinding keys, filled scores, and reports must stay outside every Git checkout; the CLI refuses in-repo paths for all four while allowing the checked-in invented `<set folder>`. Real-model multi-run execution and human blind scoring stay deferred to `#565`.
