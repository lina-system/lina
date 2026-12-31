# Agents

> Architecture: [Agents](../docs/ARCHITECTURE.md#agents)

This folder holds what makes an agent a LINA agent: the product definition that Psyche reads, the base texts every agent starts from, and the prompts of the workers.

```text
agents/
  product/                  the product definition, read by Psyche as a whole
    product.yaml            name, the Psyche version it was made for, features
    agents/lina.yaml        one file for each agent, <id>.yaml
    world.yaml              the setting of World, which is off in 0.0.1
    texts/every-agent.md    instructions for every agent
    texts/app-words.md      the names LINA shows the person, as one line
  prompts/
    base/                   the three base texts
    workers/                lead rules, result format, `research` and `browser` roles
```

## Product definition

- `product/` follows the form of [Psyche's `crates/contract`](https://github.com/thisisjun786/psyche/blob/d473a6c1c5a3db83e6041bbddf1328a888066bc9/crates/contract/README.md). Its reader refuses the whole folder when it finds a file or field it does not know, so keep notes, prompts and drafts outside.
- `made_for` is the Psyche version that [`lina-psyche-bridge`](../crates/lina-psyche-bridge/Cargo.toml) pins. Change both in one pull request.
- `lina_psyche_bridge::read_product` reads the folder with Psyche's own reader and adds the schemas of the seven domains, so `product.yaml` declares none. `lina-core up` reads it at each start.
- `features` leaves `world` out until World is ready in Psyche ([decision](../.design-map/decisions.json)). `world.yaml` stays for that day.
- `name` is what people and models read. Storage knows the product by the ID `lina`, which never changes.
- `lina` is the one agent the installer makes. Its `voice` is the character a new LINA begins with. A personal persona stays the owner's data. `lina-core up` puts its name, `specialty` and `voice` after the text for every agent. The other default agents and their areas follow in [#3005](https://github.com/lina-system/lina/issues/3005).
- `world.yaml` states only what the [architecture](../docs/ARCHITECTURE.md#world-engine-cradle) and [agent roles](../docs/AGENT-ROLES.md) already say. Keep private places, characters and events out of this repository.

## Base texts

- `prompts/base/` holds `how-lina-works.md`, `talking-to-the-person.md` and `cards-and-questions.md`. They come before a persona and take precedence over conflicting playbooks, work kits, skills, scenarios or plugins. [Larnax](../docs/README.md#library) owns reusable methods.
- They are separate files because a goal session leaves out some rules of one of them (`core/src/application/sessions/prompt.rs`).
- `product/texts/every-agent.md` is the same three texts in that order. `{{shared}}` stands where Psyche puts [the rules every product shares](https://github.com/thisisjun786/psyche/blob/f20d8625fff3bbd0b4aafc1063ed62bb7ec46d47/crates/behavior/shared.md). `lina-core up` leaves them out for now. After the text it lists the tools connected to the conversation and the ones the text names that are missing. Make every change in both places. The test below fails when they differ.
- The texts rely on no screen, because `0.0.1` reaches the person only through Telegram and the terminal ([decision](../.design-map/decisions.json)). A card is one item in whatever form the person sees it.
- The texts came from Psyche, so the link to the `unslop` skill in `talking-to-the-person.md` is a path in Psyche.

## Worker prompts

`prompts/workers/` holds `lead.md`, `result.md`, `research.md` and `browser.md`, compiled into `lina-core` by `core/src/goals/assign.rs`.

Allowed module dependencies are `contracts` and Psyche's `agent-runtime`. This module does not depend on `cognition-engine` or `world-engine`.

## Verification

- `cargo test --manifest-path crates/Cargo.toml -p lina-psyche-bridge --locked`
- `python3 -m pytest tests/ci/test_product_definition.py -q`
- `python3 scripts/ci/check_arch_doc_links.py`
- `cargo check --workspace --tests` ([not yet](../docs/development/not-running-yet.md))
