# 0037. Protect actions, not tools

**Accepted, partly built** · [Decision index](README.md) · Extends [0013](0013-approve-the-exact-act.md) and [0015](0015-check-before-retry.md), suspends the masking in [0022](0022-external-processing-is-a-choice.md)

## The choice

A person asks an agent to tidy the notes of a trip, move two appointments and mail the hotel. One note says "the password for the lounge is on the card", and one web page the agent needs does not open. What may stop?

Only the mail waits, once, just before it goes out. The notes and the calendar change at once, because they are the person's own and can be put back. The note about the password is kept and shown as written. The page that did not open is named in the answer, and everything else is finished.

**LINA protects actions, not tools.** A tool, a command or a word is not dangerous by itself. Three limits hold, and the list is closed:

1. **Sending outside, paying and deleting for good are confirmed once, just before they happen.** Events, notes, to-dos, files and drafts in the person's own space need no approval. In doubt, the agent acts in a way that can be undone.
2. **Stop always works.** An outside act with an unknown outcome is never sent again automatically.
3. **Other people's data and the rooms the person excluded stay closed.**

**Automatic masking of content is off for now.** Stored channel messages, the owner's screens, the core's answers and mail drafts keep the original text, and no draft is blocked because it looks like it holds a secret. When the owner names a reasonable rule, masking returns for exactly that scope.

Bringing automatic masking back, adding a limit to the list or making a shared default stricter needs the explicit approval of LINA's owner.

A refusal or a failure stops only its own step. It never ends the whole answer or work that does not depend on it.

## Alternatives

**Close first and open on request.** Nothing slips through on the first day. Each guard looks reasonable alone. Together they stop ordinary work, and the person sees only that LINA does not do what they asked.

**Guard by tool or by word.** Such a rule is short and easy to test. It stops a harmless command and misses the same harm done another way.

**Mask whatever looks suspicious.** Fewer secrets might reach a record. Ordinary sentences and code would lose their meaning, and an original that was masked by mistake cannot be read again.

**Keep masking only certain forms, such as private keys.** Fewer mistakes would remain. Where the line belongs is still a guess before real use shows it, so the owner chose to start without masking.

**Have no limits.** Nothing would ever wait. A wrong payment, a second order or a leaked key cannot be taken back.

## Consequences

A new block, mask or approval needs two tests: the harm it prevents, and the normal use it must let through. Stopping normal use is a defect as serious as a security hole. [Delivery](../development/delivery.md#blocks-masks-and-approvals) has the rule for reviews.

The cost is that some harm outside the list is noticed only after it happened. A key that someone pastes into a chat stays readable in the record, on the screen and in what a model reads. The owner then decides whether that case gets a rule.

This is about content that passes through. It does not open the vault: values LINA keeps for the person still go only to the places approved for them.

The code still masks and has other guards from before this record. Later changes remove them. The [architecture](../ARCHITECTURE.md) also still requires secrets in text, and card, account and national ID numbers in capture records, to be masked before recording. Only the owner approves its text, so that difference stays open here.

A later change may remove a guard or make a limit more exact. It must not lengthen the list or bring masking back without the owner, and must not let one refused step end the rest.
