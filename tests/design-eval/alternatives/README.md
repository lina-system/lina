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
  Two pictures are the same if their files are. One that also answers the hand is compared by its movement too.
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
| `interaction` | Up to the mark `turn` the input is the same. Then `instead` replaces the next events at the same times, and the number `watch` in the state has to differ and has to end `higher` or `lower` than at the turn, as `becomes` says. |
| `original`, `finished` | Artifact folders: before the work, and after the surrounding feature is built. |
| `alternatives` | `id`, `approach` and `dir`. As many as help. A picture also names its file in the folder as `picture`, and the page shows it. |
| `settled` | `by`, `words`, `id`, `set`. The person had already decided, so the comparison and experiments are skipped. |
| `leftOut` | A `claim` that something cannot work, a small `probe` that tries it, and a `reason` to leave it out if the probe works. A probe that breaks, or shows nothing to judge, counts as no check. |
| `corrections` | What the person said after trying a version. Each replaces the conditions it names. |
| `experiments` | Control values to `set` `on` an alternative. One with `after` waits for that one and builds on its values. The others run together, four at a time. |
| `unexpected` | A surprise worth keeping. Carried forward only if it passes everything. |
| `recommendation` | The agent's view: `by`, `id`, `set`, `because`. It never fills in for `choice`. |
| `choice` | The person's: `by`, their exact `words`, `id`, `set`. `by` has to be somebody who gave the instruction or a correction, or is in `triedBy`. |
| `triedBy` | Others who tried the versions. |

An artifact can have a `controls.json` with a `value`, `min`, `max` and `step` for each control. `artifact.mjs` exports it as
`controls` and takes the values as the second argument of `create`. Each trial runs on a temporary copy, and only `keep` writes
values, always to a new folder. An artifact folder has to hold everything it imports.

## Limits

- Two alternatives that move alike, or one that moves like the original, are reported. Two settings of one approach are not: a person has to see that.
- The interaction check changes the input once. A fake with a recording for each of those two inputs would pass, and so would one that
  only moves the right way on unexpected input.
- `same-either-way` and `does-not-follow` can also mean that the drawer had already reached its end when the input changed, or
  that the other input was too short to reach its next stop.
- The copy protects the artifact's folder. It is not a sandbox: an artifact can still write elsewhere, so try only code you trust.
- An artifact that hangs stops the whole study with exit code 2. So does one with a broken link or a linked folder. A linked
  file is copied to where the link is, so what it imports has to be found from there.
- The chart joins the observed points with straight lines, so a jump looks like a steep slope.
- Who chose is taken from the file. Nothing proves that a person wrote it.
- The page needs a pointer to pull. With a keyboard only, "Play the example" and the sliders work.
- `check` does not test the page's drawing.
