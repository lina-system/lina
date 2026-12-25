# LINA apps

The owner's clients. They reach the core only through its client API. The web app and the glasses client are one npm package (`apps/package.json`); the native apps are a separate Cargo workspace. The [README](README.md) covers builds, and [Contributing](CONTRIBUTING.md) covers tests. Read the guide of the folder you edit: [client](client/AGENTS.md), [web](web/AGENTS.md) or [native](native/AGENTS.md).

## STRUCTURE

```text
client/   API client, data, model and words shared by web and glasses
web/      Preact web app, its unit tests and its Playwright specs
glasses/  Even Realities G2 client, with its own Vite and Vitest configs
native/   Rust apps drawn with GPUI
scripts/  code generation, design and personal-data checks, version
.agents/  the browser QA skill; .claude, .cursor and .opencode link to it
```

## WHERE TO LOOK

| Task | Path |
| --- | --- |
| Design or judge a screen | [DESIGN.md](../DESIGN.md), then `apps/.agents/skills/design-lina-ui/SKILL.md` |
| Change a colour, size or font | `docs/design/tokens.json`, then `npm run tokens` |
| Add a token to the web stylesheet | `ROLES` in `apps/scripts/design-tokens.mjs` |
| Generate types from another schema file | `SCHEMAS` in `apps/scripts/generate-client.mjs` |
| Change what the glasses draw or how they take input | `apps/glasses/src/lens.ts` |
| Change how the glasses reach the core | `apps/glasses/src/core.ts` |
| Change the version a build reports | `apps/scripts/version.ts` and [versioning](../docs/development/versioning.md) |
| Check a screen in a real browser | `apps/.agents/skills/verify-lina-app/SKILL.md`; run its commands in `apps/` |

## CONVENTIONS

- **Colours and sizes come from tokens.** `npm run tokens` writes the web stylesheet and the prototype's copy. The native apps read the JSON when they compile.
- **A change that people see** gets the `ui` label, an updated feature file in `apps/.agents/skills/verify-lina-app/features/` and a look in a real browser.
- **The glasses share code with the web app.** They import `apps/client/src/`, and also `apps/web/src/data/select.ts` (the synthetic scene) and `apps/web/src/screens/talk.tsx`. A change to shared data or models can start the glasses job in CI (`scripts/ci/classify_changes.py`).
- **`npm test` runs the glasses unit tests but not the simulator.** `npm run test:glasses` runs `apps/glasses/src/lens.sim.ts` against the maker's simulator.
- **One version.** `apps/package.json` and the root `Cargo.toml` carry the same version. `apps/scripts/version.test.ts` checks it.

## ANTI-PATTERNS

- **Never copy a token value into code.** `npm run check:design` fails on a literal colour or font outside the tokens, on an undefined `var()` and on a stylesheet that differs from the JSON.
- **Never put personal data in a tracked file.** Take fixtures from `apps/web/src/fixtures/synthetic.ts`. `npm run check:personal` scans tracked files for home paths, host names, email addresses and personal accounts.
- **Do not edit `contracts/openapi/goals.yaml` while `npm test` runs.** Its last step, `apps/scripts/renamed-field-fails.mjs`, renames a field in that file, expects the build to fail and writes the old text back. If the run was killed, check `git diff` on that file.
- **No focused or snapshot tests.** `scripts/ci/check_anti_slop.py` fails on `.only` and on snapshot assertions in the TypeScript unit tests.

## COMMANDS

From the repository root:

```sh
npm --prefix apps test
npm --prefix apps run build
npm --prefix apps run build:glasses
```

The other `npm run` commands in this guide run in `apps/`.
