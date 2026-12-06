# `remember`

`remember` writes one line about the person to a brain page ([brain.md](../brain.md)), so a `search` in any later
conversation finds it and a new conversation's card can show it. An app conversation is offered it, and so is a voice
check ([voice.md](../voice.md)); a goal's conversation is not ([goal.md](../goal.md#the-tools)). It runs by itself:
no question to the person, no notice, no message. A line is what the person said about themselves and their world; what
they ask to have made or done is work for a goal or the tool that does it, and is not kept as a line.

| Argument | Meaning |
| --- | --- |
| `text` | One sentence, at most 300 characters, in the person's language. |
| `about` | `person` (default), the page every agent shares about the person, or `us`, the agent's own page about the person. Another value is refused: pages about agents do not exist yet. |
| `replaces` | Optional. The `line:<id>` ref of a line on that page that the new text supersedes. With `about: person` it may also be a line of a file marked as the person's own: the new line goes on the shared page. |
| `keeps` | Optional. The `line:<id>` ref of a similar line that stays beside the new one. |

The core chooses the line's page and its source, and the model cannot: the page is the one `about` names, and the source
is the person's latest message of the running turn, its opening message or its last steer, that is not forgotten. A turn
with no such message, as a routine's turn is, is refused and writes nothing. The line's date is that message's date in
the agent's time zone. The line is written by `brain.remember_line` ([brain.md](../brain.md)), so its grade is at most
`agent`, and it is gone when its source message is forgotten.

Before any write it refuses an empty text, a text over 300 characters, a text the redactor of file content would mask
(the check the person refiner applies to a conclusion; the answer points to the `secrets` tool), an `about` other than
`person` and `us`, and a `replaces` or `keeps` that is not a `line:<id>` ref.

## Results

| Result | Meaning |
| --- | --- |
| `{"kept": "line:<id>"}` | The line is written. With `replaces`, `"replaced": "line:<old>"` says the old line is now replaced by it. |
| `{"kept": "line:<id>", "known": true}` | The page already shows a line of this text, and nothing new is written; the message is kept as another source of it. With `replaces`, `replaced` appears when the old line is now replaced by that line. |
| `{"similar": {...}, "error": ...}` | Nothing is written: a line the page shows holds at least 0.8 of the new text's terms. `similar` gives its `ref`, `date` and `text`; the `error` says to call again with `replaces` set to it if the new text supersedes it, or with `keeps` set to it if both hold. A similar line graded `external` has `grade` in place of `text`: its text reaches the model only inside the quoted block `open` gives ([search.md](search.md#external-hits)). |
| `{"error": ...}` | A refusal above; a `replaces` or `keeps` that is not a line of that page the agent can read; a `replaces` line already replaced or ended, with its successor's ref when it has one; or a line the person said themselves or a page file holds, which only the person's own words change. |

A line replaced by a later one leaves the cards, `search` and the consolidate refiner's input, and `open` still shows it
with its successor ([open.md](open.md)). Nothing is deleted.
