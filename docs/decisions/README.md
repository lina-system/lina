# Design decision records

[Documentation map](../README.md)

Psyche maintains the authoritative version of [0034](https://github.com/thisisjun786/psyche/blob/main/docs/decisions/0034-psyche-proposes-core-commits.md). It removed its copies of 0033 and 0036 on 2026-12-27, when it kept only records of lasting boundaries. The copies here keep the reasoning, and [Psyche's design map](https://github.com/thisisjun786/psyche/blob/main/.design-map/map.json) describes its current engines.

Each record explains a choice that a future contributor might otherwise reverse without knowing the trade-off. Follow the linked design document for the current rule and its implementation status.

| Record | Decision | Status |
| --- | --- | --- |
| [0001](0001-agent-identity.md) | Keep an agent's identity independent of its assignments | Accepted |
| [0002](0002-shared-day-private-interpretation.md) | Agents share the person's day but remember it individually | Accepted |
| [0003](0003-forget-originals-keep-later-understanding.md) | Forgetting removes the original and its direct copies, and does not rewind what followed | Accepted, amended |
| [0004](0004-corrections-keep-both-times.md) | A correction keeps the old value and rechecks only what used it | Accepted |
| [0005](0005-sources-before-summaries.md) | Memory keeps who said it and is built from originals | Accepted |
| [0006](0006-three-time-perspectives.md) | Past, present and future run separately over one record | Accepted |
| [0007](0007-world-and-work-independent.md) | World can be off and work is unchanged | Accepted |
| [0008](0008-world-follows-real-time.md) | World follows real time and catches up without a flood | Accepted |
| [0009](0009-inner-life-shows-in-behaviour.md) | Inner state shows in behaviour, never on a screen | Accepted |
| [0010](0010-conversation-goal-task.md) | Conversation, goal and task are three separate levels | Accepted |
| [0011](0011-acceptance-moves-responsibility.md) | Responsibility moves only on acceptance | Accepted |
| [0012](0012-lead-agent-and-team-size.md) | A lead agent fronts a team of any size up to nine | Accepted |
| [0013](0013-approve-the-exact-act.md) | Approval covers one exact act, and preparation needs none | Accepted |
| [0014](0014-core-proves-completion.md) | A result is done when the core has checked its evidence | Accepted |
| [0015](0015-check-before-retry.md) | An unknown outcome is checked before it is repeated | Accepted |
| [0016](0016-required-module-failure-stops-product.md) | A required module that does not come back stops the product | Accepted |
| [0017](0017-postgres-facts-neo4j-impact.md) | PostgreSQL holds facts and Neo4j finds what a correction touches | Accepted |
| [0018](0018-external-tools-only-when-named.md) | LINA's own worker is the default and other coding tools run only when named | Accepted |
| [0019](0019-rust-core-shared-contracts.md) | Rust at the centre, TypeScript where it earns its place, one shared contract | Accepted |
| [0020](0020-library-layers-and-skill-ownership.md) | Official methods stay fixed at run time and each agent owns its skills | Accepted |
| [0021](0021-service-chooses-models.md) | The service fixes the models and a subscription changes only who pays | Accepted |
| [0022](0022-external-processing-is-a-choice.md) | The person chooses where a day record is processed, and credentials never leave | Accepted, amended |
| [0023](0023-listening-starts-with-the-person.md) | The glasses listen only while the person has the app open | Accepted |
| [0024](0024-promised-reports-outlive-notifications.md) | A promised report arrives even with notifications off | Accepted, amended |
| [0025](0025-results-first-goal-screen.md) | A goal screen shows the result first | Accepted |
| [0026](0026-return-to-the-same-place.md) | Leaving and coming back keeps the draft and the place | Accepted |
| [0027](0027-built-apps-are-not-scenarios.md) | Apps that LINA builds are separate from scenarios | Accepted |
| [0028](0028-personal-and-team-one-product.md) | Personal and team use are one product with different rules | Accepted |
| [0029](0029-team-authority.md) | In a team, the owner of the work decides and each person approves their own name | Accepted |
| [0030](0030-judge-improvement-on-a-cheap-model.md) | An improvement counts when it shows on a cheap model in a paired comparison | Accepted |
| [0031](0031-first-version-builds-itself.md) | 0.1.0 is complete when LINA can be used to develop LINA | Accepted |
| [0032](0032-core-serves-apps-and-os.md) | The core is the server, and apps and LINA OS are its clients | Accepted |
| [0033](0033-psyche-system.md) | Three agent engines run on one runtime, inside the Psyche System | Accepted, not built |
| [0034](0034-psyche-proposes-core-commits.md) | Psyche proposes, the core commits, and two foundation engines keep what lasts | Accepted, partly built |
| [0035](0035-lina-is-built-on-psyche.md) | Psyche sets the rules of a core and brings one, and LINA is a product built on them | Accepted, not built, partially superseded by 0038 |
| [0036](0036-riya-connects-models.md) | RIYA connects Psyche to models, and the core decides which model and account | Accepted, not built |
| [0037](0037-protect-actions-not-tools.md) | Protect actions, not tools, with a closed list of three limits and automatic masking off | Accepted, partly built |
| [0038](0038-multi-server-psyche-and-shared-backend.md) | Psyche runs across servers and owns the shared backend, and LINA calls it | Accepted, not built |

## Adding a record

Reserve new records for lasting boundaries such as ownership, authority, compatibility or licensing.
Keep implementation criteria in [design cards](../../.design-map/map.json) and link the relevant
record numbers. The [design map](../DESIGN-MAP.md) shows every open question and the ten newest
decisions. [decisions.json](../../.design-map/decisions.json) has all of them.

Use the next number and a short name. Start with a concrete situation where the alternatives lead to different outcomes. Explain the choice, what each alternative would cost, and what a future change must preserve. Link to the document that owns the rule.

Keep private discussions and identifying details out of the record. If a decision changes, add a new record, link the two, and mark the earlier entry as superseded. Keep its original reasoning available.
