# Connect a comment to a moment

Links a spoken comment in a supplied recording to the action it is about, repeats that action on the artifact and hands it
to [the correction replay](../README.md). The recording is generated data: invented people, no audio and no video.

**This models the rules for who may see what. It is not the product's access control.** Whoever can read the project file
can read all of it, and a session is believed about who it is.

## Run it

```sh
node --test "tests/design-eval/moment/*.test.mjs"
```

By hand, from this folder:

```sh
dir=$(mktemp -d); me="$dir/project.json plant-shelf"
cp -R artifacts/shelf "$dir/shelf"
node cli.mjs record "$dir/shelf" "$dir/recording.json"
node cli.mjs start $me "Nell Ashby"
node cli.mjs supply $me "Nell Ashby" "$dir/recording.json"
node cli.mjs note $me "Nell Ashby" jumped.note.json
node cli.mjs find $me "Nell Ashby" reed-jumped
node cli.mjs decide $me "Nell Ashby" reed-jumped drag-2400 "The pot should stay where it is let go."
node cli.mjs hand-over $me "Nell Ashby" reed-jumped "$dir/shelf" jumped.request.json
# edit $dir/shelf/artifact.mjs
node ../correction/cli.mjs resume "$dir/project.json.reed-jumped.correction.json" "$dir/shelf"
```

The other commands are `list`, `grant`, `revoke`, `restrict` and `remove`. Exit codes: 0 done, 1 not reproduced, 2 refused
or could not run.

## Recording

| Field | Meaning |
|---|---|
| `id`, `artifact` | Its name, and the revision of the artifact it shows. |
| `permission` | `by`, `project`, the span `from` and `to`, and the `withheld` spans inside it. |
| `start` | What the artifact was started with. |
| `frames` | `{t, event, state}`: the input at that time and the visible state after it. The first frame has no event. Each frame is later than the one before. |
| `speech` | `{id, speaker, from, to, text}`. An `inaudible` segment has no text. A segment may lack both times, but not one. |

Times are milliseconds. A drag runs from a `down` event to an `up` event. The visible state needs `held` (what is being
dragged) and `over` (what the pointer is on). The project keeps only the permitted part, and `version` identifies that
part.

## Moment

`find` works the moment out from the recording each time, in separate parts:

| Part | Holds |
|---|---|
| `source` | Recording, version, artifact revision and permission. |
| `happened` | Every drag with the state it started from. For the selected one, its exact frames and the `context` from the end of the drag before to the start of the next. |
| `said` | The comment and what was said around it, with speakers and times. |
| `inferred` | The action the comment seems to be about and why, and how somebody read the judgement. `spokenAfter` is the delay from the action to the words. |
| `open` | What is not known: an action with its `candidates`, a judgement, inaudible words or a missing source. |
| `decision` | Which action a person says it was, and what they want done. |

An action is inferred only when the pointer was on one item while the words were spoken and that item was dragged once so
far, or when nothing was pointed at and there has been only one drag. Otherwise it stays open.

## Hand over

`hand-over` needs a decision. It repeats the recording on the artifact up to the end of the action and compares every
state. `observed` is what the recording shows and `replayed` is what the artifact did. If they differ, or the replay cannot
be made, `missing.condition` is one of `source`, `starting state`, `permitted events`, `artifact version` or
`same behaviour`.

If they agree, the correction record is written beside the project file. It never replaces one that is already there;
a new decision removes the old one. The request supplies the `choices` for the decided
action. Every other drag is added as a `preserve` choice on the state path `watch`. The record's `moment` refers back to the
project, and its `notCompared` names drags that the replay could not reach.

`restrict` and `remove` delete that record. `remove` keeps the decision and its interval, but no words, frames or reading.
For that reason a decision, a reading, and the name of a moment, recording or comment are refused when they repeat three words in a row from the recording, or all
of a shorter comment. The name of a removed recording cannot be given to another one while a moment refers to it.

Both are refused while a command writes one of the recording's correction records, so that it cannot come back. A refusal
changes no file. If a command was killed, its `.next` file can still hold words from the recording: delete the file that the
message names, then restrict or remove again. A `resume` whose record was deleted or replaced while it replayed saves nothing and exits 2.

## Limits

- A person or an agent reads the words as good or bad and writes the choices. Nothing here interprets text.
- The pointer resting on an item is a clue, not proof. That is why the link is `inferred` and `hand-over` needs a decision.
- Only drags are recognised as actions.
- States are compared exactly, so an artifact that computes fractions may need the same Node build to reproduce.
- A frame after a withheld part can still show the result of what happened in it. Withhold those frames too.
- Withholding only the frames of an action keeps a reading of a comment about it, which can describe them.
- `version` is a digest of the permitted part. After a later `restrict` or `remove`, somebody who knows all the rest of that
  part can use it to confirm an exact guess of the words.
- The names of people, the speaker, the artifact and who gave permission are not checked for quotes. A name written without
  breaks, such as `itJumpedHere`, is not noticed as one either.
- If the disk refuses to take a deleted case back after a failed save, that case is lost, and the message names it.
- A `hand-over` whose project cannot be saved deletes the case it made, also while a `resume` is writing that case.
- A copy somebody made of the recording, the output or the correction record is out of reach of `restrict` and `remove`.
- A decision in a person's own words can still paraphrase the recording, and that echo stays after `remove`. A quote in
  another spelling or language, from another recording, or from a part already withheld is not noticed either. Nor are one
  or two words that were typed or shown on screen, or text typed one key at a time.
- In a script without spaces, a quote that runs on into other words is noticed only for a comment in Chinese or Japanese,
  and only if it holds a whole stretch of eight or more characters between two breaks: less would refuse ordinary words.
- Only one command at a time writes a project, and `hand-over` holds it while it replays. Another command is refused
  meanwhile, and has to be run again.
