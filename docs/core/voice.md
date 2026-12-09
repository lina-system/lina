# The voice check

`lina-core voice check [--transcripts] [--secrets <vault>] --engine <lina-engine> <set folder> <output folder> [--all-tools on|off]` scores an agent's responses against its persona via fixed checks and a blind second-model comparison (`crates/lina-core/tests/fixtures/voice` holds the CI mock set).

## Running it

- Uses `LINA_STORE_DSN`, `LINA_STORE_OWNER_DSN`, `MAGPIE_API_KEY`, `MAGPIE_BASE_URL`, `LINA_HOME`, and core lock (`lock.md`). Both folders must sit outside any git checkout.
- Offers `clarify`, `goal_open`, `todo_open`, `search`, `open`, `remember` (plus `secrets` when `--secrets` + `LINA_SECRETS_TOKEN` are set; `--all-tools on` adds engine tools/MCP). Does not run background `refine` or start goal sessions/runs.
- Creates temporary `voice-<tag>-<label>` agent rows (`fresh-<id>`, `taste-<id>`, `long`), drives `talk::admit` + `turn::run` on `--engine <lina-engine>`, and closes cards immediately. `--transcripts` writes `<agent id>.turns.json` (private persona text; keep out of git).

## The set & fixed checks

`<set folder>/persona.md` + `set.json` (`agent`, `compare`, `checks`, `rubric`, `situations`, optional `taste`, `long`, `answer_to_questions`). Cards seed private person lines; tastes append temporarily to the persona.

## The fixed checks

| Check | Holds when |
| --- | --- |
| `address` (`forms`) | response contains one required address form |
| `register` (`sentence`, `endings`) | all statements/questions (excluding code/names/quotes) end with listed suffixes |
| `language` (`letters`) | non-quote text matches target script class (Latin vs Spanish heuristic) |
| `never` (`patterns`) | none of the regexes match |
| `no_lookup` | turn sent no tool call before first message/card |
| `long.checks: repeat` | no two long-conversation replies share an opening or closing sentence |

## Output & scoring

- Blind judge randomized `a`/`b` evaluates `rubric` booleans, picks `choice` (`new` / `accepted`), and compares `taste` completeness (`a|b|same`). Re-prompts once on malformed JSON; exits non-zero only if zero situations scored.
- `<output folder>/<agent id>.json` records only numeric scores, booleans, ids, and check failure indexes (never prompt/reply text).
