# Compare early alternatives

Tries different approaches to one small interaction with the same input, before the direction is expensive to change.
Built on the [shared runner and correction replay](../README.md). Everything in the example is invented.

From this folder:

```sh
node cli.mjs check seed-drawer.study.json                      # run the whole study again and print the report
node cli.mjs keep artifacts/notches /tmp/kept notch=80         # write a version with these values to a new folder
python3 -m http.server --bind 127.0.0.1                        # then open http://localhost:8000 to pull the drawers
```

`check` exits 0 when the study has reached its end, 1 when something is missing, and 2 when it could not run. The end
depends on `ask`:

- `inspiration` ends with labelled studies. A picture or a recording is allowed and labelled as not answering the hand.
- `result` ends with a usable artifact. It needs the person's choice and a finished artifact. Both have to pass every
  condition and the interaction check, and the finished one has to move like the chosen one.

## The page

One pull goes to every drawer at once. The sliders show the current values, act on the input so far, and have a reset.
Replay plays the same input again. Reloading forgets it all.

## Study

A study is a correction request (`by`, `instruction`, `action`, `choices`, `assumptions`) with these fields:

| Field | Meaning |
|---|---|
| `ask` | `inspiration` or `result`. |
| `question`, `success` | The open choice, and an example of the interaction going well. |
| `representation` | `uses` and `because`: what it is made with, and why that suits the question. |
| `interaction` | Up to the mark `turn` the input is the same. Then `instead` replaces the next events at the same times, and the state `watch` has to differ. |
| `original`, `finished` | Artifact folders: before the work, and after the surrounding feature is built. |
| `alternatives` | `id`, `approach` and `dir`. As many as help. |
| `settled` | `by`, `words`, `id`, `set`. The person had already decided, so the comparison and experiments are skipped. |
| `leftOut` | A `claim` that something cannot work, a small `probe` that tries it, and a `reason` to leave it out if the probe works. |
| `corrections` | What the person said after trying a version. Each replaces the conditions it names. |
| `experiments` | Control values to `set` `on` an alternative. One with `after` waits for that one and builds on its values. The others run together, four at a time. |
| `unexpected` | A surprise worth keeping. Carried forward only if it passes everything. |
| `recommendation` | The agent's view: `by`, `id`, `set`, `because`. It never fills in for `choice`. |
| `choice` | The person's: `by`, their exact `words`, `id`, `set`. |

An artifact can have a `controls.json` with a `value`, `min`, `max` and `step` for each control. `artifact.mjs` exports it as
`controls` and takes the values as the second argument of `create`. Each trial runs on a temporary copy, and only `keep` writes
values, always to a new folder. An artifact folder has to hold everything it imports.

## Limits

- Two alternatives that move exactly alike are reported. Two settings of one approach are not: a person has to see that.
- The interaction check changes the input once. A fake with a recording for each of those two inputs would pass.
- `same-either-way` can also mean that the drawer had already reached its end when the input changed.
- The copy protects the artifact's folder. It is not a sandbox: an artifact can still write elsewhere, so try only code you trust.
- The page needs a pointer to pull. With a keyboard only, "Play the example" and the sliders work.
- `check` does not test the page's drawing.
