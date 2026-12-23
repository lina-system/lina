# A brief two people read the same way

A design trial for lina#1239. It is no product feature and grants no permission. All people and data are invented.

A brief is the `brief` object in each file under `cases/`, next to the `input` it was made from.

| Part | Holds |
| --- | --- |
| `said` | The person's words, unchanged. Each piece is a `request`, a `suggestion` (a maybe) or a `correction`. |
| `attempt` | What was tried before and how it failed |
| `action`, `success` | What recurs, who needs it, when, and what a good result does |
| `wants`, `opens` | `inspiration`, `trial` or `finished`, and the work it may start: `none`, `trial` or `production` |
| `required`, `exceptions` | What the person decided. Each quotes the words it comes from. |
| `references`, `techniques` | Things to look at and possible ways. Neither decides anything. |
| `open` | Free choices, with the words that left them open or how they will be settled |
| `unknown` | Sources nobody could read |
| `checked`, `terms`, `limit` | What was looked at before asking, words explained with where the comparison breaks, and a supposed limit that was tested |
| `questions` | Only those whose answers change the outcome and that the evidence could not settle |

## Commands

```sh
node --test "tests/design-eval/brief/*.test.mjs"
cd tests/design-eval/brief
node check.mjs brief cases/pauses.json
node pauses.mjs <output folder>        # open index.html there and listen
node readings.mjs packets              # rewrite the packets after changing the brief
node readings.mjs check <reading-a.json> <reading-b.json>
node check.mjs next cases/pauses.json cases/pauses-correction.json <next-brief.json>
```

## Fresh readers

Give one reader the text of `readings/reader-a.md` and another the text of `readings/reader-b.md`, and nothing else. `readings/pauses.json` leads to the answers. A third person can take `readings/next-worker.md` and return the brief after a correction.

## What it cannot tell

- Whether a piece of `said` was rightly marked as a request or a suggestion, or whether an item's text means what its quote means. The fresh readers are the check on that.
- Whether the shortened speech sounds right. The voice is made of tones, and the measure covers only the order and length of the gaps.
