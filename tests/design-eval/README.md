# Design evaluation

Tools and invented examples that check a prototype by repeating the same action on it. They are not part of the
product. They need Node 24 and no packages.

```sh
node --test "tests/design-eval/**/*.test.mjs"
```

## Replay a correction

`correction/` checks one correction from a person against a baseline and an edited artifact. From `correction/`:

```sh
cp -R artifacts/glider /tmp/glider
node cli.mjs record glider.request.json /tmp/glider /tmp/glider.json   # replay the baseline and save the record
# edit /tmp/glider/artifact.mjs
node cli.mjs resume /tmp/glider.json /tmp/glider                       # replay the edit, print and save the report
node cli.mjs supersede /tmp/glider.json later.json                     # replace the choices later.json names, add new ones
```

`resume` exits 0 when the correction is applied, 1 when it is not, and 2 when the command could not run. It needs only the
record and the artifact, and always replays. It never believes a saved report. An attempt that was cut off is kept as
`stopped`. A correction that arrives during a replay is kept, and the replay is judged against it. `record` never replaces
an existing record.

A command that writes the record first creates `<record>.next`. If one was killed at that moment, the next command names
the file to delete.

To try the glider by hand, serve its folder with `python3 -m http.server --directory artifacts/glider` and open the page.

## Artifact

A folder with an `artifact.mjs` that exports `create(start)`. It returns `send(event)` and `observe()`, which returns the
state as plain JSON values. Time comes only from `event.t`, in milliseconds. A page can import the same module, as the
glider's does. The artifact's revision is a hash of every file in the folder, so keep records outside it and
everything the module imports inside it.

## Request and record

A request is written by hand (see `correction/glider.request.json`):

| Field | Meaning |
|---|---|
| `by`, `instruction` | Who asked, and their exact words. |
| `action` | `start` for `create`, and `events` with a `type`, a time `t` and an optional unique `mark`. The mark `start` is built in. |
| `choices` | How the words were read, one checkable choice each. |
| `assumptions` | What the reading added, with `about` naming the choice. |
| `preferences` | Subjective remarks. Reported, never judged. |

Every choice has an `id`, a `kind` and a plain sentence in `says`:

| Kind | Fields | Met when |
|---|---|---|
| `preserve` | `measure` | The candidate measures the same as the baseline. |
| `change` | `measure`, `relation` (`below` or `above`), `to` (`"baseline"`, `{measure}` or `{value}`) | The relation holds. |
| `outcome` | `from`, `to`, `effect`: a list of `{path, becomes}` with `higher`, `lower` or `{value}` | Between the two marks this effect happened, and no other outcome's did. |
| `open` | none | Never judged. It stays the maker's choice. |

A `measure` is `{path, as, from, to}`: a state path between two marks, read as `last`, `trace` (every value), `peak`
(largest size) or `time` (milliseconds while true). A `change` compares numbers, so it cannot use `trace`.

The record is one JSON file. It holds the request's `action`, `choices`, `assumptions` and `preferences`, plus `source`
(baseline revision and evidence), `corrections` (each author's exact words), `superseded` and `attempts`. A choice's
`correction` is the position in `corrections` of the words it came from. The report carries it too, with the replaced
choices.

An unmet condition names its reason: `unchanged`, `reversed`, `relation-not-met`, `broken-preserved`, `swapped-outcome`,
`mixed-outcome`, `absent-outcome`, `missing-observation` or `stale`.

## Limits

- `below` accepts any reduction. Whether a person can feel it is a preference, not a measurement.
- Only the inputs in the action are judged. A rule that breaks at another angle or distance is not seen.
- Only what `observe()` returns is checked. A page that draws the state wrongly needs its own browser check.
- A person or an agent turns the words into choices. The replay cannot tell that a choice was left out or misread.
- An artifact runs as ordinary code with your permissions. Replay only artifacts you trust.
