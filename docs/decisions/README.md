# Design decision records

[Documentation map](../README.md)

These eight records hold the lasting boundaries of LINA as a product. How the kernel, the engines and the modules work belongs to [Psyche's records](https://github.com/thisisjun786/psyche/blob/main/docs/decisions/README.md).

Each record explains a choice that a future contributor might otherwise reverse without knowing the trade-off. Follow the linked design document for the current rule and its implementation status.

| Record | Decision | Status |
| --- | --- | --- |
| [LINA 0001](0001-lina-is-a-product-on-psyche.md) | LINA is a product built on Psyche | Accepted, partly built |
| [LINA 0002](0002-lasting-agents-led-by-one.md) | Agents last, share the person's day, and one of them leads | Accepted |
| [LINA 0003](0003-conversation-opens-goals.md) | Conversation opens goals, and a goal answers for its result | Accepted |
| [LINA 0004](0004-personal-and-team-authority.md) | Work is open by default, and each person approves what goes out in their name | Accepted, partly built |
| [LINA 0005](0005-person-starts-capture.md) | The person starts capture and chooses where it is processed | Accepted, not built |
| [LINA 0006](0006-vault-stays-the-persons.md) | The vault stays the person's | Accepted, partly built |
| [LINA 0007](0007-one-core-many-screens.md) | One core serves every screen, and the result comes first | Accepted, partly built |
| [LINA 0008](0008-service-chooses-models-and-licence.md) | The service chooses the models, and LINA keeps its own licence | Accepted, partly built |

## Naming a record

LINA and Psyche both count from 1, so a number alone names two records. Always write `LINA 0004` or `Psyche 0004`. `scripts/ci/check_adr_refs.py` checks documents, the design map and code comments, and that a linked record exists.

## Earlier numbers

On 2027-01-01 the 35 active records became these eight in one change, and the numbers started again. Three more had moved to Psyche before. **A bare number in an older commit, issue, pull request or release note means a record of this table.** Each link opens its last text.

| Earlier record | Decision | LINA now | Psyche now |
| --- | --- | --- | --- |
| [0001](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0001-agent-identity.md) | Keep an agent's identity independent of its assignments | [LINA 0002](0002-lasting-agents-led-by-one.md) | None |
| [0002](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0002-shared-day-private-interpretation.md) | Agents share the person's day but remember it individually | [LINA 0002](0002-lasting-agents-led-by-one.md) | None |
| [0003](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0003-forget-originals-keep-later-understanding.md) | Forgetting removes the original and its direct copies | [LINA 0004](0004-personal-and-team-authority.md), [LINA 0005](0005-person-starts-capture.md) | [Psyche 0001](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0001-forget-originals-keep-later-understanding.md) |
| [0004](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0004-corrections-keep-both-times.md) | A correction keeps the old value and rechecks only what used it | None | [Psyche 0012](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md) |
| [0005](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0005-sources-before-summaries.md) | Memory keeps who said it and is built from originals | None | [Psyche 0012](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md), [Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md) |
| [0006](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0006-three-time-perspectives.md) | Past, present and future run separately over one record | None | [Psyche 0012](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md) |
| [0007](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0007-world-and-work-independent.md) | World can be off and work is unchanged | [LINA 0002](0002-lasting-agents-led-by-one.md) | [Psyche 0012](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md) |
| [0008](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0008-world-follows-real-time.md) | World follows real time and catches up without a flood | None | [Psyche 0012](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md) |
| [0009](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0009-inner-life-shows-in-behaviour.md) | Inner state shows in behaviour, never on a screen | None | [Psyche 0012](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md) |
| [0010](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0010-conversation-goal-task.md) | Conversation, goal and task are three separate levels | [LINA 0003](0003-conversation-opens-goals.md) | None |
| [0011](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0011-acceptance-moves-responsibility.md) | Responsibility moves only on acceptance | [LINA 0003](0003-conversation-opens-goals.md) | None |
| [0012](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0012-lead-agent-and-team-size.md) | A lead agent fronts a team of any size up to nine | [LINA 0002](0002-lasting-agents-led-by-one.md) | None |
| [0013](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0013-approve-the-exact-act.md) | Approval covers one exact act, and preparation needs none | [LINA 0004](0004-personal-and-team-authority.md) | [Psyche 0002](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0002-approve-the-exact-act.md) |
| [0014](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0014-core-proves-completion.md) | A result is done when the core has checked its evidence | [LINA 0003](0003-conversation-opens-goals.md) | [Psyche 0003](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0003-core-proves-completion.md) |
| [0015](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0015-check-before-retry.md) | An unknown outcome is checked before it is repeated | None | [Psyche 0004](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0004-check-before-retry.md) |
| [0016](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0016-required-module-failure-stops-product.md) | A required module that does not come back stops the product | None | [Psyche 0012](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md) |
| [0017](https://github.com/lina-system/lina/blob/efb9925a4/docs/decisions/0017-postgres-facts-neo4j-impact.md) | PostgreSQL holds facts and Neo4j finds what a correction touches | None | [Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md) |
| [0018](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0018-external-tools-only-when-named.md) | Other coding tools run only when named | [LINA 0003](0003-conversation-opens-goals.md) | None |
| [0019](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0019-rust-core-shared-contracts.md) | Rust at the centre, one shared contract | [LINA 0001](0001-lina-is-a-product-on-psyche.md), [LINA 0007](0007-one-core-many-screens.md) | [Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md) |
| [0020](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0020-library-layers-and-skill-ownership.md) | Official methods stay fixed at run time and each agent owns its skills | None | [Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md) |
| [0021](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0021-service-chooses-models.md) | The service fixes the models and a subscription changes only who pays | [LINA 0008](0008-service-chooses-models-and-licence.md) | None |
| [0022](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0022-external-processing-is-a-choice.md) | The person chooses where a day record is processed, and credentials never leave | [LINA 0005](0005-person-starts-capture.md), [LINA 0006](0006-vault-stays-the-persons.md) | None |
| [0023](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0023-listening-starts-with-the-person.md) | The glasses listen only while the person has the app open | [LINA 0005](0005-person-starts-capture.md) | None |
| [0024](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0024-promised-reports-outlive-notifications.md) | A promised report arrives, and a spoken promise is scheduled by itself | [LINA 0007](0007-one-core-many-screens.md) | None |
| [0025](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0025-results-first-goal-screen.md) | A goal screen shows the result first | [LINA 0007](0007-one-core-many-screens.md) | None |
| [0026](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0026-return-to-the-same-place.md) | Leaving and coming back keeps the draft and the place | [LINA 0007](0007-one-core-many-screens.md) | None |
| [0027](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0027-built-apps-are-not-scenarios.md) | Apps that LINA builds are separate from scenarios | [LINA 0004](0004-personal-and-team-authority.md) | None |
| [0028](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0028-personal-and-team-one-product.md) | Personal and team use are one product with different rules | [LINA 0004](0004-personal-and-team-authority.md) | None |
| [0029](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0029-team-authority.md) | In a team, the owner of the work decides and each person approves their own name | [LINA 0004](0004-personal-and-team-authority.md) | None |
| [0030](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0030-judge-improvement-on-a-cheap-model.md) | An improvement counts when it shows on a cheap model | None | [Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md) and its card `pillar/eval-and-trace` |
| [0031](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0031-first-version-builds-itself.md) | 0.1.0 is complete when LINA can be used to develop LINA | [LINA 0001](0001-lina-is-a-product-on-psyche.md) | None |
| [0032](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0032-core-serves-apps-and-os.md) | The core is the server, and apps and LINA OS are its clients | [LINA 0007](0007-one-core-many-screens.md) | None |
| [0033](https://github.com/lina-system/lina/blob/efb9925a4/docs/decisions/0033-psyche-system.md) | Three agent engines run on one runtime, inside the Psyche System | None | [Psyche 0012](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md), [Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md) |
| [0034](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0034-psyche-proposes-core-commits.md) | Psyche proposes, the core commits | None | [Psyche 0005](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0005-psyche-proposes-core-commits.md), [Psyche 0012](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md), [Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md) |
| [0035](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0035-lina-is-built-on-psyche.md) | LINA is a product built on the rules of a core | [LINA 0001](0001-lina-is-a-product-on-psyche.md) | [Psyche 0006](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0006-lina-is-built-on-psyche.md) |
| [0036](https://github.com/lina-system/lina/blob/efb9925a4/docs/decisions/0036-riya-connects-models.md) | RIYA connects Psyche to models, and the core decides which | [LINA 0008](0008-service-chooses-models-and-licence.md) | [Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md) |
| [0037](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0037-protect-actions-not-tools.md) | Protect actions, not tools | [LINA 0004](0004-personal-and-team-authority.md), [LINA 0006](0006-vault-stays-the-persons.md) | [Psyche 0010](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0010-protect-the-act-not-the-tool.md) |
| [0038](https://github.com/lina-system/lina/blob/95763b494/docs/decisions/0038-multi-server-psyche-and-shared-backend.md) | Psyche runs across servers and owns the shared backend | [LINA 0001](0001-lina-is-a-product-on-psyche.md) | [Psyche 0011](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0011-one-hub-many-workers.md), [Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md) |

Two earlier rules no longer hold anywhere: deleting captured originals after 30 days, and following a deletion through every copy and summary. [LINA 0005](0005-person-starts-capture.md) says what replaced them.

## Adding a record

Reserve new records for lasting boundaries such as ownership, authority, compatibility or licensing.
Keep implementation criteria in [design cards](../../.design-map/map.json) and link the relevant
record numbers. The [design map](../DESIGN-MAP.md) shows every open question and the ten newest
decisions. [decisions.json](../../.design-map/decisions.json) has all of them.

Use the next number and a short name. Start with a concrete situation where the alternatives lead to different outcomes. Explain the choice, what each alternative would cost, and what a future change must preserve. Link to the document that owns the rule.

Keep private discussions and identifying details out of the record. If a decision changes, add a new record, link the two, and mark the earlier entry as superseded. A change that leaves the choice standing can be a dated note at the top of the record. Keep the original reasoning available. Numbers are not used again from here on.
