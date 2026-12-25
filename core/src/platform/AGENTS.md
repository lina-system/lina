# Platform

Shared services that the domains and adapters use. A platform module reaches a domain only through that domain's code. Rules for all of `core/` are in [core/AGENTS.md](../../AGENTS.md).

## Structure

| Folder | Holds |
| --- | --- |
| `assets/` | Work kits, scenarios and workflow parts compiled into the binary, and agent skills read from disk |
| `crypto/` | Domain strings, the envelope for data at rest, hybrid signatures |
| `models/` | The model gateway client, prompt-cache accounting, the judge, account quotas |
| `nodes/` | The node registry, the machine roster, baselines, outbound rules |
| `outgoing/` | Notifications: classes, pacing and the one sender |
| `process/` | Ending a process group with its descendants |
| `scheduler/` | Routines, cron slots, check scripts and the tick |
| `settings/` | Validation of settings, and switches that stay off after a restore |
| `views/` | What an agent may do with a Desk file from a view |

## Where to look

| Task | Path |
| --- | --- |
| Change a call to the model gateway | `models/model/magpie.rs` |
| Change a call made by the World simulation | `models/model/world.rs` |
| Add a judge decision point | `models/judge/point.rs`, `models/judge/table.rs`, `models/judge/prompts/` |
| Add or check a setting | `settings/check.rs` and `contracts/openapi/platform.yaml` |
| Change when a routine is due or fires | `scheduler/cron.rs`, `scheduler/tick.rs` |
| Change what a run may send out | `nodes/outbound.rs` ([nodes.md](../../../docs/core/nodes.md)) |
| Change what a machine must have | `nodes/baseline/` ([machines.md](../../../docs/core/machines.md)) |
| Find where a person's day begins | `day.rs` |
| Change the event stream to clients | `events.rs` ([events.md](../../../docs/core/events.md)) |

## Conventions

- **Table owners.** `PLATFORM` in `scripts/ci/check_domain_boundaries.py` lists the `public` tables of `scheduler`, `nodes` and `storage_results`. Only the owner's SQL names them.
- **Events.** Take `events::LOCK` in the transaction before you insert into `public.events`. This keeps `seq` in commit order, so a reader never skips a row.
- **Days.** Use `day::person_day` for limits, usage and alerts by day. Clock times, such as a routine's schedule, do not move with it.
- **Outside text** goes to a model inside `quoted::block`, which marks it as data and escapes the fence.
- **A new judge point** needs a row in `TABLE`, a prompt file and a labelled set in `core/tests/fixtures/judge/`. The compiler checks the row order, and `models/judge/tests.rs` checks the set.
- **Judge failures.** When the judge is off, late or wrong in form, the point's default stands. A `Careful` point never becomes looser than its default.

## Anti-patterns

| Do not | Why |
| --- | --- |
| Call the gateway in a loop, or with tools | `scripts/ci/check_core_calls.py` fails. That work belongs to the agent runtime. |
| Set a row of `public.outgoing` to `sent` outside `outgoing/dispatch.rs` | It is the only sender. Push and the messenger bridges deliver only what it released. |
| Change a string in `crypto/domain.rs` | Data made with it could no longer be opened or verified. Add a new version, and list it in `docs/core/crypto.md`, which a test compares. |
| Read a kit or scenario from disk at run time | Only the reviewed files in the build count. |
| Add a baseline item without a reason or a check | `scripts/ci/check_role_baselines.py` fails. |

## Commands

From the repository root:

```sh
cargo test --locked --package lina-core --lib platform::
python3 scripts/ci/check_role_baselines.py
```
