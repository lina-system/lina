# Persona voice check (`lina-core voice check`)

`lina-core voice check [--transcripts] [--secrets <vault>] --engine <lina-engine> <set folder> <output folder> [--all-tools on|off]` evaluates an agent's responses against its persona using deterministic checks and a blind second-model judge (`crates/lina-core/tests/fixtures/voice` holds the CI mock set).

## Running it

- Requires `LINA_STORE_DSN`, `LINA_STORE_OWNER_DSN`, `MAGPIE_API_KEY`, `MAGPIE_BASE_URL`, `LINA_HOME`, and the exclusive core database lock. Both `<set folder>` and `<output folder>` must sit outside any Git checkout.
- Offers `clarify`, `goal_open`, `kind`, `todo_open`, `search`, `open`, and `remember` (plus `secrets` when `--secrets` and `LINA_SECRETS_TOKEN` are set; `--all-tools on` adds engine tools and MCP servers). Does not run background refiners or goal sessions.
- Creates temporary `voice-<tag>-<label>` agent rows (`fresh-<id>`, `taste-<id>`, `long`), drives `talk::admit` and `talk::run` on `--engine <lina-engine>`, and closes cards immediately. `--transcripts` writes `<agent id>.turns.json` (contains private persona text; keep out of Git).

## Input set and fixed checks

`<set folder>` contains `persona.md` and `set.json` (`agent`, `compare`, `checks`, `rubric`, `situations`, optional `taste`, `long`, `answer_to_questions`). Tastes append temporarily to the persona.

A situation carries the records its message assumes, so a needed question can be told apart from a needless one. Each is written before the situation's first turn:

| Field | Seeds |
| --- | --- |
| `card` (`at`, `text`) | lines on the agent's own person page, in the prompt |
| `earlier` (`person`, `agent`) | earlier exchanges of the same conversation, in order, which the engine opens with |
| `todos` | open to-dos the agent keeps, in its first turn's note |
| `mail` (`at`, `from`, `text`) | mail found only by `search`, on the situation's own agent |

A situation's own `rubric` questions follow the set's; the total's `positions` cover the set's questions only. The long conversation holds every situation's `card`, `todos` and `mail`, and skips the `after` turn of a situation with `earlier` exchanges.

| Check | Holds when |
| --- | --- |
| `address` (`forms`) | response contains one required address form |
| `register` (`sentence`, `endings`) | all statements/questions (excluding code, names, and quotes) end with listed suffixes |
| `language` (`letters`) | majority of non-quote, non-code letters match the configured `letters` regex (with Hangul/Korean and Spanish helpers in `voice/checks.rs`) |
| `never` (`patterns`) | none of the regexes match |
| `no_lookup` | turn emits no tool call before the first message or card |
| `bubbles` (`at_most`) | the agent sends at most that many messages of its own, cards and questions apart |
| `opened` (`kind`, `count`) | the turn opens exactly `count` cards of `kind` (`goal` or `todo`) |
| `questions` (`at_most`) | the turn asks at most that many questions |
| `first` (`patterns`) | the first sentence of the agent's first message matches one of the regexes |
| `long.checks: repeat` | no two long-conversation replies share an opening or closing sentence |

## Behaviours the base text asks for

The invented set (`crates/lina-core/tests/fixtures/voice`) has one situation for each behaviour, with the checks and rubric questions that judge it:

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

## Output and scoring

- A blind judge with randomized `a`/`b` labels evaluates `rubric` booleans, picks `choice` (`new` or `accepted`), and compares `taste` completeness (`a|b|same`). Re-prompts once on malformed JSON; exits non-zero only if zero situations scored.
- `<output folder>/<agent id>.json` records only numeric scores, booleans, IDs, and check failure indexes (never prompt or reply text).

## Where the code lives

The check is an offline tool, not part of a core domain, so it sits outside the five domain modules in `crates/lina-core/src/voice.rs`. To set up a situation it writes rows into `world`, `memory`, `talk` and `goals` and drives a `talk` turn, which no domain may do across another's boundary. `crates/lina-core/src/voice/checks.rs` holds the language, script and one-sentence helpers that `talk`, `goals`, `memory` and the core tools also use.
