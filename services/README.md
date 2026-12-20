# Services

> Architecture: [Services](../docs/ARCHITECTURE.md#services)

Programs and device hosts owned by the `services` product module.

## Ownership and boundaries

- Owns `node/` (`lina-node` worker node), `telegram/` (`lina-telegram` bridge), `helper/macos/` (the signed macOS companion `lina-helper` that controls the owner's screen under core permissions and yields immediately on owner input), and `browser/` (the browser host `lina-browser-host`).
- `lina-node` and `lina-telegram` currently build from `core/src/bin/` until they are extracted.
- Deployment recipes live outside runtime services under `deploy/server/` and `deploy/slot/`. The development mock gateway lives under `tests/mock-gateway/`.
- Allowed outbound module dependencies: `contracts/`, `library/`, `storage/`, `agent-runtime/`, `agents/`, `core/`, `cognition-engine/`, `world-engine/`.

## Physical entry points

- `node/`: worker node binary (`lina-node`).
- `telegram/`: Telegram bridge binary (`lina-telegram`).
- `helper/macos/`: macOS helper (`lina-helper`), tools, and experimental `unlock/` package.
- `browser/`: container browser host (`lina-browser-host`).

## Verification

- `python3 scripts/ci/check_arch_doc_links.py`
- `uv run --no-project --with pytest --with ruamel.yaml --with pyyaml python -m pytest tests/ci`
