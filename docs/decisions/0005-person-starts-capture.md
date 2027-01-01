# LINA 0005. The person starts capture and chooses where it is processed

**Accepted, not built** · 2027-01-01 · [Decision index](README.md) · [Capture](../core/capture.md)

## The choice

A person lets LINA keep a record of their day from the screen and from sound, processed on their own machine. On Tuesday they wear the glasses to a school meeting with the app closed, and say halfway through, "Lina, note that date." That afternoon the local model stops. Did the glasses hear them, and should the afternoon go to an outside model so that the summary is ready?

Neither. **Capture runs because the person turned it on, and they can stop it at any time.**

- **The glasses listen only while the person has the app open** and has started listening. Putting them on starts nothing, and closing the app ends all listening. LINA sets no further rule in advance.
- **A remark is not a request.** When someone mentions the agent's name, it stays silent. Speech alone approves nothing.
- **The person chooses local or outside processing.** LINA never changes that choice. When the chosen place is unavailable, processing waits and says what it needs. Outside, the original screen and sound may be sent as they are.
- **The person leaves out apps, sites, windows and rooms.** By default none is left out.

**Psyche keeps the originals.** Theia and Tethys bring them in, and Mnemosyne stores them as `capture` and `ingest`. The `directory` in Atropos says which accounts belong to one person ([Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md#in-kept-used)). LINA owns the consent, the list of what is left out, the switches and the screens for them. It keeps no store of its own.

**Originals stay as long as possible.** Transcripts, screen text and messages have no expiry date ([Psyche 0001](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0001-forget-originals-keep-later-understanding.md)). When the person says "Forget this", the model finds what they mean, deletes it with plain tools and says what it deleted.

## Alternatives

**Always wait for the name.** You could ask without touching anything. To catch a name, the microphone has to hear everything before it.

**Switch to an outside model when the local one fails.** The summary arrives on time. The person learns afterwards that their day went somewhere they had declined.

**Mask everything before sending.** A wrong mask damages the record, and pictures and voices are hard to mask.

**Delete originals after 30 days.** This was the earlier rule. Storage would stay small. The agent would lose the past that helps it understand the person today.

**Erase every summary and memory made from a deleted original.** It sounds thorough. Every feature would have to carry that machinery, and a small request could take away memories the person wanted to keep.

## Consequences

The person must open the app before they need it. A record is late when the local model is down. Something that was deleted can return from an old backup, and can be deleted again.

No device source feeds the record yet, and neither listening nor the choice of place is built. Today's `core/` still carries the 30-day setting and the older forget path. New work does not extend them.

A later change may add places to process a record or make the app quicker to open. It must not let the glasses listen before the person opened it, must not change the chosen place by itself, and must not bring back an expiry date or a duty to delete in cascade.
