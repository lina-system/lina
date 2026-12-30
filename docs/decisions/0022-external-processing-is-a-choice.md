# 0022. The person chooses where a day record is processed, and credentials never leave

**Accepted, amended 2026-12-30** · [Decision index](README.md) · [Where each step runs](../core/capture.md#where-each-step-runs)

> **Amended 2026-12-30.** [0037](0037-protect-actions-not-tools.md) turns automatic masking of content off until the owner names a rule for it. Where the text below says that LINA masks text, card, account or national ID numbers, read it as the earlier rule. The architecture still states that rule, and existing code follows it until both change. The person's choice of where a day record is processed is unchanged, and values in the vault still go only to approved places. The original reasoning is kept below.

## The choice

A person lets LINA keep a record of their day from the screen and from sound. They chose local processing. On Tuesday the local model stops. Should LINA send the afternoon to an outside model so that the evening summary is ready?

It waits, says what stopped and names what it needs to continue. The person chooses local or outside processing, and LINA never changes that choice. If they choose outside, LINA may send the original screen images and sound without masking them first. A capture stays in even when it shows a message from someone else.

This freedom covers the day record only. Other work masks passwords and card, account and national ID numbers. Credentials that LINA keeps for the person never enter model input or a record, whichever place they choose.

## Alternatives

**Process everything locally.** Nothing leaves the person's machines. Someone with a weak machine would get a poor record or none.

**Mask everything before sending.** This protects a password left on screen. Masking a picture or a voice reliably is hard, and a wrong mask damages the record.

**Switch to an outside model when the local one fails.** The summary arrives on time. The person learns afterwards that their day went somewhere they had declined.

## Consequences

Each processing step has to know the choice and stop when its place is unavailable. Where a record is processed and where it is stored are separate settings. The local models come from the set LINA offers, as in [0021](0021-service-chooses-models.md). The cost is a late record when the local model is down.

No device source feeds the day record yet, and the choice is not built. [Issue 1971](https://github.com/lina-system/lina/issues/1971) tracks the models for capture. Three things differ today:

- The core masks the text of every capture before any model sees it. The [architecture](../ARCHITECTURE.md#core) now allows the exception for a chosen outside model, and the code does not have it.
- The capture guide keeps ambient sound and screens as text only and plans an outside fallback for slow local transcription. That fallback must not override a local choice.
- Messages the person types are masked [for credentials only](../core/capture.md#what-exists-today). Card and account numbers stay in them.

Text masking [cannot catch every form of a secret](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/secrets.md#worker-runs-and-current-limits). A stored credential that appears in a captured image has no safeguard yet. After a connection is removed or a device is lost, the next request with the old access must be refused. Nobody has tested this.

A later change may add places to process a record. The choice must stay with the person.
