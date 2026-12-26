# Development

[Documentation map](../README.md) · [Design notes](../design/README.md) · [Server operations](../operations/README.md)

## Change a component

| Task | Reference |
| --- | --- |
| Open an issue or submit a change | [Delivery](delivery.md) and [verification examples](delivery.md#verification) |
| Edit top-level docs or the docs map | [Top-level documentation](../../.agents/skills/top-level-docs/SKILL.md) |
| Compare documentation revisions | [Local documentation viewer](docs-viewer.md) |
| Find a required check or investigate a failure | [CI checks](ci.md) and [lint rules](ci.md#anti-slop-lint-rules) |
| Change a screen | [Web app design](../design/web-app.md) and [prototype checks](../design/prototype/README.md#check-a-change) |
| Change an API | [Schemas and core references](../api/README.md) |
| Change the database | [Schema migrations](../store.md#migrations) and [Psyche's migration procedure](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/.agents/skills/store-migration/SKILL.md) |
| Record a design decision | [Required sections](../design/README.md#required-sections) and [where each rule belongs](../design/README.md#where-each-rule-belongs) |
| Prepare a release | [Versioning](versioning.md), [release checklist](versioning.md#making-a-release), and [release notes](../releases/README.md) |

## Evaluation tools

| What do you want to check? | Guide |
| --- | --- |
| How does a turn run against scripted replies? | [Mock gateway and `scripts/mock-core.sh`](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/mock.md) |
| Do the answers match the agent's persona? | [`lina-core voice check`](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/voice.md) |
| Did a goal run pass its checks and blind review? | [`lina-core goals grade`](../core/grade.md) |
| Does the browser host complete the fixture tasks? | [Browser task suite and scorer](../core/browser.md) |
| Where does a turn spend time? | [`turn_path` benchmark](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/bench.md) |

## Add a talk test

Create `core/tests/talk/<name>.rs` with a valid Rust module name.
Use `use super::*;` for the shared harness. The `engine_talk` target picks up the
file as a top-level module on the next build. Put new helpers and child modules
in a subdirectory and declare them from their parent.

Format the file directly with `rustfmt --edition 2024 core/tests/talk/<name>.rs`.
Check formatting across the workspace and `core/tests/talk` (including
subfolders) with `python3 scripts/ci/check_rust_fmt.py`.

## Check the documentation map

Run `python3 scripts/ci/check_arch_doc_links.py` at the repository root. The [link checker](../../scripts/ci/check_arch_doc_links.py) compares heading positions, line counts, and links in both architecture editions.

Each mapped architecture section ends with a link to the matching section in the [map](../README.md). Each **Primary** document links back to the English architecture section in its `> Architecture:` header. Design principles and the library overview span several sections.
