# Shared client code

What the web app and the glasses client share: API types and paths, reading and live updates, the model that screens draw from, and the words people read. It has no package of its own; `apps/package.json` builds and tests it. The native apps do not use it.

## WHERE TO LOOK

| Task | Path |
| --- | --- |
| Name an API type, path or route | `src/api/client.ts` |
| Add a read or a write | `src/data/source.ts` (the `Source` interface), then `src/data/http-source.ts` |
| Decide what a change event reads again | `routesFor` in `src/data/live.ts` |
| Change how reads are cached, ordered or retried | `src/data/store.ts` |
| Change what this device keeps between starts | `src/data/stored.ts` |
| Read or keep the app token | `src/data/token.ts` |
| Turn API items into what a screen shows | `src/model/` |
| Change a sentence, label or date format | `src/words.ts`, `src/time.ts` and the other word tables |
| Add or fix the English text | `src/words-en.ts` |
| See which reads the core does not serve yet | `src/api/unbuilt.ts` |

## CONVENTIONS

- **Every word has two languages.** Korean stands in the table that screens import and passes through `say` in `src/language.ts`. Add the English line to `src/words-en.ts` in the same change. `src/words-en.test.ts` fails on a missing key and on Korean left in the English text.
- **A new word table** also joins `WordTables` in `src/language.ts`.
- **The language is fixed for the life of the page.** Tables are read at import, so a new choice shows after a reload.
- **`Source` has two implementations.** `HttpSource` here talks to the core. `apps/web/src/data/synthetic-source.ts` serves the fixture scene. A new required method needs both, or the typecheck fails.
- **Name schema types once.** `src/api/client.ts` gives the generated types their short names. Import from there where a name exists.
- **An unbuilt read says so.** It answers `unbuilt` with its issue, so the screen can tell it from an empty list. `apps/web/src/unbuilt.test.tsx` checks this.
- **Storage can be refused.** Use the helpers in `src/data/storage.ts`; they return `null` or `false` when the browser blocks storage.
- **Most tests are in the web app.** Look for `apps/web/src/model.test.ts`, `apps/web/src/data.test.ts` and `apps/web/src/live.test.tsx` before you add a test file here.

## ANTI-PATTERNS

- **Never edit `src/api/*.generated.ts`.** Change the schema in `contracts/openapi/` and run `npm run generate` in `apps/` (`.agents/skills/api-contract/SKILL.md`). Commit the result: CI generates the files again and fails on a difference.
- **Never import a word table into `src/words-en.ts`.** `src/language.ts` reads that file before `src/words.ts` has run.
- **Never import anything into `src/work-name.ts`.** `apps/web/vite.config.ts` loads it in Node, where browser code must not run.
- **Do not use a word from `BANNED_WORDS` or let a label speak as an agent.** `apps/web/src/words-ui.test.ts` and `apps/web/src/screen-rules.test.tsx` check `src/words.ts` for both.
- **Never show kept data to another sign-in.** `src/data/stored.ts` ties each copy to the sign-in it was read under. `apps/web/src/stored-talks.test.tsx` holds this.
- **Do not change `foldReason` in `src/model/fold.ts` alone.** The service worker `apps/web/public/sw.js` has its own copy, and `apps/web/src/push-sw.test.tsx` compares the two.
