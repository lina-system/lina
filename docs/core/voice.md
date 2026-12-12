# Persona voice check (`lina-core voice check`)

`lina-core voice check [--transcripts] [--secrets <vault>] --engine <lina-engine> <set folder> <output folder> [--all-tools on|off]` evaluates an agent's responses against its persona using deterministic checks and a blind second-model judge (`crates/lina-core/tests/fixtures/voice` holds the CI mock set).

## Running it

- Requires `LINA_STORE_DSN`, `LINA_STORE_OWNER_DSN`, `MAGPIE_API_KEY`, `MAGPIE_BASE_URL`, `LINA_HOME`, and the exclusive core database lock. Both `<set folder>` and `<output folder>` must sit outside any Git checkout.
- Offers `clarify`, `goal_open`, `kind`, `todo_open`, `search`, `open`, and `remember` (plus `secrets` when `--secrets` and `LINA_SECRETS_TOKEN` are set; `--all-tools on` adds engine tools and MCP servers). Does not run background refiners or goal sessions.
- Creates temporary `voice-<tag>-<label>` agent rows (`fresh-<id>`, `taste-<id>`, `long`), drives `talk::admit` and `talk::run` on `--engine <lina-engine>`, and closes cards immediately. `--transcripts` writes `<agent id>.turns.json` (contains private persona text; keep out of Git).

## Input set and fixed checks

`<set folder>` contains `persona.md` and `set.json` (`agent`, `compare`, `checks`, `rubric`, `situations`, optional `taste`, `long`, `answer_to_questions`). Cards seed private person lines; tastes append temporarily to the persona.

| Check | Holds when |
| --- | --- |
| `address` (`forms`) | response contains one required address form |
| `register` (`sentence`, `endings`) | all statements/questions (excluding code, names, and quotes) end with listed suffixes |
| `language` (`letters`) | majority of non-quote, non-code letters match the configured `letters` regex (with Hangul/Korean and Spanish helpers in `world/voice/checks.rs`) |
| `never` (`patterns`) | none of the regexes match |
| `no_lookup` | turn emits no tool call before the first message or card |
| `long.checks: repeat` | no two long-conversation replies share an opening or closing sentence |

## Output and scoring

- A blind judge with randomized `a`/`b` labels evaluates `rubric` booleans, picks `choice` (`new` or `accepted`), and compares `taste` completeness (`a|b|same`). Re-prompts once on malformed JSON; exits non-zero only if zero situations scored.
- `<output folder>/<agent id>.json` records only numeric scores, booleans, IDs, and check failure indexes (never prompt or reply text).
