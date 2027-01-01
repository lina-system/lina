# Services

> Documentation map: [Services](../docs/README.md#services)

Programs and device hosts owned by the `services` product module.

## Ownership and boundaries

- Owns `node/` (`lina-node` worker node), `telegram/` (`lina-telegram` bridge), `helper/macos/` (the signed macOS companion `lina-helper` that controls the owner's screen under core permissions and yields immediately on owner input), and `browser/` (the browser host `lina-browser-host`).
- `lina-node` and `lina-telegram` build as separate workspace crates under `services/node/` and `services/telegram/`.
- LINA keeps deployment recipes under `deploy/server/` and `deploy/slot/`. Psyche maintains the [development mock gateway](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/tests/mock-gateway).
- Allowed outbound module dependencies: `contracts`, `core`, and [Psyche's agent runtime](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/agent-runtime).
- The worker node and the shared messenger and mail contract [move to Psyche](../docs/decisions/0001-lina-is-a-product-on-psyche.md) (Phoebe and Tethys). The code here stays until Psyche's part is connected.

## Physical entry points

- `node/`: worker node binary (`lina-node`).
- `telegram/`: Telegram bridge binary (`lina-telegram`).
- `helper/macos/`: macOS helper (`lina-helper`), tools, and experimental `unlock/` package.
- `browser/`: container browser host (`lina-browser-host`).

## Verification

- `cargo check --locked --workspace --tests` ([not yet](../docs/development/not-running-yet.md))
- `python3 scripts/ci/check_module_graph.py`
- `python3 scripts/ci/check_arch_doc_links.py`
- `uv run --no-project --with pytest --with ruamel.yaml --with pyyaml python -m pytest tests/ci`
