# A brief meant to read the same to two people

A design trial for lina#1239. It is no product feature and grants no permission. All people and data are invented. No person has read the brief yet: see [Fresh readers](#fresh-readers).

A brief is the `brief` object in each file under `cases/`, next to the `input` it was made from.

| Part | Holds |
| --- | --- |
| `said` | The person's words, unchanged. Each piece is a `request`, a `suggestion` (a maybe) or a `correction`. |
| `attempt` | What was tried before and how it failed |
| `action`, `success` | What recurs, who needs it, when, and what a good result does |
| `wants`, `opens` | `inspiration`, `trial` or `finished`, and the work it may start: `none`, `trial` or `production` |
| `required`, `exceptions` | What the person decided. Each quotes the words it comes from. There is at least one requirement; a request may have no exception. |
| `references`, `techniques` | Things to look at and possible ways. Neither decides anything. |
| `open` | Free choices, with the words that left them open or how they will be settled |
| `unknown` | Sources nobody could read |
| `checked`, `terms`, `limit` | What was looked at before asking, words explained with where the comparison breaks, and a supposed limit that was tested. `terms` may be empty and `limit` may be left out: only the pauses brief has them. |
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

Give one reader the text of `readings/reader-a.md` and another the text of `readings/reader-b.md`, and nothing else. `readings/pauses.json` leads to the answers. A third reader can take `readings/next-worker.md` and return the brief after a correction.

`readings.mjs check` compares the listed answers with each other and with the brief. It refuses a form with a missing goal, an added or repeated key, or the same goal and answers as the other form. **It does not compare the goals.** It prints both, and a person judges whether they mean the same.

`check.mjs next` refuses every changed field outside the corrected items, except in how a term is explained. For a corrected item it checks that the text changed and that the quote comes from the new words, not what the new text means. A correction can make an explanation false, so the command shows the old and the new text of everything the correction names and of explanations, and a person judges them. It does not notice a new order of items.

So far two agents have filled in the forms and a third has applied the correction. They worked from an older text of the brief, before `limit.tried` was corrected. No person has read any version, so nothing here shows that two people understand it the same way.

## What it cannot tell

- Whether something the person said is missing from the lists. A brief that leaves out an exception, even its only one, passes. Compare `said` with the lists yourself.
- Whether `said` and `wants` are marked rightly. The brief sets these labels itself: an exploration marked `finished` may open production.
- Whether an item's text means what its quote means. A quote only has to occur in the words, so "fix it to the pot" can be cut out of "don't fix it to the pot", and a single letter is enough.
- Whether a reader understood these things or only followed the headings. The right answers come from the brief, so a reader who follows a wrongly placed item counts as right.
- Whether a sentence that stayed the same after a correction is still true.
- What is wrong with a brief whose lists hold something other than objects, such as `required: [null]`. The command may stop with an error and exit 1, and it does not notice a surplus entry in `checked`.
- Whether a step is approved. Approval belongs to the core at the time of the act ([permissions](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md)), and no case here exercises it.
- Whether the shortened speech sounds right. The voice is made of tones, and the measure covers only the order and length of the gaps.
