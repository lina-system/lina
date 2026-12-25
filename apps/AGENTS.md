# LINA apps

`apps/client/` holds the API client, data and words that every client shares. `apps/web/` is the web app, `apps/glasses/` the glasses client and `apps/native/` the native apps. The [README](README.md) covers builds, and [Contributing](CONTRIBUTING.md) covers tests.

## Before you edit

- **Screens start in the prototype.** Change `docs/design/prototype/` and pass its checker before you port the change to `apps/web/src/` ([design notes](../docs/design/README.md)).
- **Colours and sizes come from tokens.** Edit `docs/design/tokens.json` and run `npm run tokens`. `npm run check:design` fails on a copied value.
- **Words have two languages.** Text a person reads goes through `say` in `apps/client/src/language.ts`. Add its English line to `apps/client/src/words-en.ts` in the same change.
- **Never edit `*.generated.ts`.** Change the schema in `contracts/openapi/` and run `npm run generate` (`.agents/skills/api-contract/SKILL.md`).
- **No personal data in fixtures.** Use `apps/web/src/fixtures/synthetic.ts`. `npm run check:personal` scans tracked files.

## Checks

```sh
npm --prefix apps test
npm --prefix apps run build
```

A change that people see also gets the `ui` label and a look in a real browser with `apps/.agents/skills/verify-lina-app/SKILL.md`.
