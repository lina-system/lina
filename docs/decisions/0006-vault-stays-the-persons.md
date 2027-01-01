# LINA 0006. The vault stays the person's

**Accepted, partly built** · 2027-01-01 · [Decision index](README.md)

## The choice

A person keeps their passwords in a password manager. They ask an agent to fill in a form on a site that needs a sign-in. How does the agent get in without learning the password?

**The original stays in the person's own vault.** LINA reads only the item a job needs, at the moment it needs it. The value goes to the sign-in form and nowhere else. It never enters model input, an answer, a record or a log.

- **One sign-in, one job.** LINA hands the signed-in session to Theia through a port that lends it for one job and takes it back when the job ends. Theia drives the screen and never owns the vault.
- **Passkeys are used where a site offers them.** The key stays on the device or in the vault, and the person confirms it there.
- **Nothing unlocks without the person.** An unattended device does not open the vault by itself, and values are not copied to a server, unless the owner has approved exactly that.
- **When a site asks for a code,** the agent hands over the screen, waits and goes on from the same place.

## Alternatives

**Keep the passwords in LINA.** There would be one place to look after. LINA would become a second original, and a fault in it would expose everything.

**Give the model the password.** Any site would work at once. The value would stay in records and at the model provider.

**Unlock by itself at night.** Work would never wait. Whoever holds the device would hold the vault.

## Consequences

This is about values that LINA fetches from the vault. It does not bring back masking: a password that the person types into a conversation stays as written ([LINA 0004](0004-personal-and-team-authority.md)).

Work that needs a sign-in may wait for the person. How long a signed-in browser may be lent beyond one job is [not decided](0001-lina-is-a-product-on-psyche.md#waits).

Opening a value for one job and keeping people apart were tested in memory and on PostgreSQL. The connection to a password manager, the sign-in screen and passkeys are not built.

A later change may add a password manager or another way to sign in. It must keep the original with the person, values out of models and records, and unattended unlocking closed.
