# LINA 0004. Work is open by default, and each person approves what goes out in their name

**Accepted, partly built** · 2027-01-01 · [Decision index](README.md) · Applies [Psyche 0010](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0010-protect-the-act-not-the-tool.md) and [Psyche 0002](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0002-approve-the-exact-act.md) to LINA

## The choice

A person asks an agent to tidy the notes of a trip, move two appointments and mail the hotel. One note says "the password for the lounge is on the card", and one web page does not open. What may stop?

Only the mail waits, once, just before it goes out. The notes and appointments change at once, because they are the person's own and can be put back. The password note stays as written. The page that did not open is named in the answer, and everything else is finished.

### The constitution

Psyche and LINA share five rules against over-engineering:

1. **Forgetting is practical.** "Forget this" gives the model plain tools that delete rows. No cascade through every copy and backup stands behind it.
2. **Originals are kept as long as possible.** Nothing expires, is split off or is left out of a backup because it might be private. Only a disk that is really filling up moves old originals to a compressed archive.
3. **The floor has three items.** Stop works at once, and an outside act with an unknown outcome is not repeated by itself. Destroying a whole system, and the outward acts a product has named, are confirmed first. One person's data stays apart from another's.
4. **Nobody adds a constraint the owner did not ask for.** Automatic masking is off. An agent that writes a specification, code or a review adds no condition of its own about security, privacy, ethics, terms of use, expiry or cascading deletion. A pull request that adds one is sent back. A reviewer's over-cautious finding is answered with `Declined: <reason>`. A truly large risk gets one line at the end of the report and holds nothing up.
5. **Psyche brings an open preset, and LINA sets only what it needs.**

### What LINA sets

- **Sending outside, paying and deleting for good are confirmed once, just before they happen.** An approval covers the act as the person saw it, with its recipient, amount and content. If one of them changes, only that act asks again. Preparation needs no approval. Saying "Forget this" is the person's own request and is not asked about again.
- **The person can leave out rooms, apps and sites.** What they left out is neither read nor shown.
- **If masking returns, its switch is in LINA,** for exactly the scope the owner names.
- **An agent with its own verified account** may send agreed material to agreed recipients again and again, until the person takes that back.

**A scenario, a built app and a standing duty give no permission.** A scenario combines actions that LINA already allows and contains no code. An app that LINA builds has code and data of its own, and sends or pays only through the same approval. A standing duty says what to look after. The one exception is what the person agreed to beforehand: a regular delivery with its recipient and content, and the report of a promise.

### Personal and team use

Both are one product and one engine, and either works without the other.

- **The person responsible for the work decides it.** The lead can change that decision later.
- **Each person approves what goes out in their own name.** Nobody approves for an absent member. The lead, or someone they chose, approves what goes out in the team's name or spends its money.
- **A personal agent never joins the team chat,** and nothing its person told it reaches the team's agent. It may read team information that its person can see.
- **A team has one agent for each workspace and no World.** Direct messages stay private, even from the lead. When a member leaves, their access ends at once and sends they approved stop until someone with authority takes them over.

## Alternatives

**Close first and open on request.** Each guard looks reasonable alone. Together they stop ordinary work, and the person sees only that LINA does not do what they asked.

**Guard by tool or by word.** Such a rule is easy to test. It stops a harmless command and misses the same harm done another way.

**Approve the whole plan once.** One tap is quick. It would also cover an account number that arrived later.

**Let the lead approve for an absent member.** The mail would leave on time. It would speak for someone who never read it.

**Build two products.** Each could stay simpler. Every fix to memory or approvals would be needed twice.

## Consequences

A new block, mask or approval starts with the owner and needs two tests: the harm it prevents, and the normal use it must let through. Stopping normal use is a P1 defect. [Delivery](../development/delivery.md#blocks-masks-and-approvals) has the rule for reviews. Crashes, lost data and wrong results are ordinary bugs and are fixed as always.

Some harm outside the floor is noticed only after it happened. A key that someone pastes into a chat stays readable in the record and in what a model reads. This is about content that passes through. It does not open [the vault](0006-vault-stays-the-persons.md).

Today's code still masks in places and has older guards. Later changes remove them. Team use comes after `0.2.0` and is not built.

A later change must not lengthen the floor or bring masking back without the owner, must not let one refused step end the rest, must not let an approval cover something the person did not see, and must keep deciding apart from approving.
