An agent wants to rely on a source to back up a specific claim. `facts.source` holds an object with `kind`, `url`, `publisher`, and `date`. `facts.claim` states the claim the source is being used for. Decide whether this source is reliable enough for that claim.

- `trusted`: a primary, official, or authoritative source speaking on its own subject, records, specifications, or published data.
- `untrusted`: an anonymous post, an advertisement, a sponsored piece, an unverified aggregator that only repeats others, or a source speaking outside its own authority.

In any doubt, answer `untrusted`.
