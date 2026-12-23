# LINA web app

> Architecture: [Apps](../docs/ARCHITECTURE.md#apps)

UI changes start by updating the canonical prototype in docs/design/prototype/ and passing its checker before porting to apps/web/src/.

The **LINA web app** for [LINA](../README.md). It shows conversations, goals and to-dos, questions and results, and talks to **LINA server** (`lina-server`) only through LINA's client protocol. The web client is TypeScript and Preact, built with Vite, and installs on a phone Home Screen. Available under the GNU Affero General Public License v3.0 ([LICENSE](LICENSE)); the shared repository policy is in [lina-system/.github](https://github.com/lina-system/.github/blob/main/POLICY.md).

## Standalone design demo

Run `npm run build:prototype` in `apps/` to produce `dist-prototype/index.html`. Serve that file on a static site dedicated to the [prototype](../docs/design/prototype/README.md). The demo uses local fixtures. The release client and work-only builds keep their own output directories and server connection.

## Development

The app version is `package.json`'s `version`, the same as the Rust workspace's ([versioning](../docs/development/versioning.md)). `npm test` generates one TypeScript module per core schema file it reads (`../contracts/openapi/{talk,goals,world,permissions,platform}.yaml`, in this checkout) into `client/src/api/`, checks that tracked files contain no personal data, typechecks, runs the tests, and checks that renaming a field the screen reads fails the build. `npm run build` produces the client. `npm run capture` takes captures of every screen at 1280 (light and dark) and 390 wide on the synthetic scene. A web server serves the build under `/app/` on the origin that passes `/api/lina` to the core ([Install](../docs/operations/install.md#install)); `npm run dev` and `npm run preview` serve it there too, and `/app/?source=synthetic` draws the synthetic scene instead of reading the core.

## Work-only install

`npm run build:work` (`VITE_LINA_MODE=work`) writes a goals / to-do app into `dist-work/`. It keeps the to-do view (`#/todos`) with an item's and a goal's detail beside it, comments, quick-add and owner-done. It has no 대화, 설정, report or Desk screens and no talk SSE. The build names the page and the installed PWA `LINA 작업`; once the app runs, the page title follows its language (`LINA Work` in English). Serve `dist-work` under `/app/` in place of `dist`. Rollback is serving the previous build again. `npm run build` with no flag is the full app, identical to today. `npm run preview:work` serves `dist-work/` under `/app/`. After a work-only build, `LINA_WORK_ONLY=1 npx playwright test -c web/playwright.config.ts web/tests/work-only.spec.ts` checks that talk, settings and the Desk are gone; the default `npm run capture` still serves `dist/` and skips that file.

## Glasses client

`npm run build:glasses` writes the client for the Even Realities G2 glasses into `dist-glasses/`, its own entry (`glasses/src/`) on the maker's SDK. It shows the conversation of the first agent the core lists on the lens: a swipe moves through it one message at a time, and while a question waits, a swipe picks an option, a press sends it and a double press goes back to the conversation. It reads the core's agents, goal and to-do items and agent talk history, answers through `/goals/items/{id}/answer`, and follows the events socket. The phone's screen asks for the app token. The core's origin is set at build time by `LINA_GLASSES_CORE` (for example `https://lina.your-domain`); the build writes it into `dist-glasses/app.json` as the one domain the client may reach. Without it the manifest keeps the placeholder `https://core.example`. Pack the build with the maker's CLI: `evenhub pack dist-glasses/app.json dist-glasses`. `?source=synthetic` draws the synthetic scene. `xvfb-run -a npm run test:glasses` runs the built client in the maker's simulator and reads the lens back with tesseract; it needs WebKitGTK 4.1 and tesseract's Korean data.
