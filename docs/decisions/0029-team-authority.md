# 0029. In a team, the owner of the work decides and each person approves their own name

**Accepted** · [Decision index](README.md) · [Authority and recovery](../ARCHITECTURE.md#authority-and-recovery)

## The choice

A theatre group argues about which hall to rent. The member responsible for the venue picks the smaller one. LINA drafts a mail to the hall in that member's name and prepares a deposit from the group's account. The next day that member is ill. Can the lead send the mail and pay?

The lead can approve the deposit. The mail waits. LINA keeps two questions apart:

- **Who decides?** The member responsible for the work. The lead can change the decision later. If nobody is responsible, the lead names someone first.
- **Who approves?** Each person approves the final draft of anything sent in their own name. The lead, or someone the lead chose for that scope, approves what goes out in the team's name or spends its money.

Changing a decision never approves a send or a payment. If it is unclear whose approval counts, nothing goes out.

## Alternatives

**Let the lead decide everything.** Responsibility is clear. Small choices then wait for one person.

**Follow the latest message.** Work never waits. But whoever wrote last would overrule the person responsible.

**Let the lead approve for an absent member.** The mail would leave on time. It would also speak for someone who never read it.

## Consequences

When two requests collide, LINA shows both to the responsible member. Only the disputed send stops, and preparation goes on. The cost is that an absent member's mail may leave too late.

When a member leaves, their access ends at once. Their work sends nothing new until someone else is responsible. Sends they had approved stop until a person with authority assigns them again. Their direct messages stay closed, even to the lead.

A member can ask [their own agent](0028-personal-and-team-one-product.md) to review team work. It answers only that member, and only what they confirm reaches the team.

None of this is built or tested. Three things have to change first:

- The architecture accepts instructions only from the owner's devices, and the [core](../../core/src/adapters/serve/gate.rs) admits one owner login. The owner has to approve new wording first.
- A goal names a responsible agent and has no field for a responsible member.
- When an outward act starts, the core [uses the stored approval](../../core/src/permissions/outward.rs) without checking again who gave it. A departed member's approval would still count.

[Issue 2142](https://github.com/lina-system/lina/issues/2142) tracks part of this. It leaves out approval by the named person and a departed member's sends. A later change must keep deciding apart from approving, and follow [record 0013](0013-approve-the-exact-act.md) for each act.
