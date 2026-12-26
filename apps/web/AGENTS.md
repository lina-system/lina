# LINA web app

The Preact app that people use in a browser and from a phone's Home Screen. `src/main.tsx` starts it, `src/app.tsx` lays out the frame and `src/router.ts` maps addresses to screens. Data, models and words come from [the shared client](../client/AGENTS.md).

## STRUCTURE

```text
src/screens/   one file per screen or panel; settings pages in settings/
src/ui/        shared controls; canon/ has item actions, menu order and the phone page stack
src/kit/       chat parts, each with a note on where it came from
src/views/     saved tools (views) and their sharing
src/report/    report viewer
src/activity/  worker activity and details
src/data/      source choice and the synthetic source
src/fixtures/  the generated scene and other test data
src/design/    tokens.css and the list of allowed literals
src/test/      unit test helpers and environment
tests/         Playwright specs, core scripts (*.mock.json) and seeds (*.sql)
public/        service worker, manifest, fonts and icons
```

## WHERE TO LOOK

| Task | Path |
| --- | --- |
| Add or change an address | `src/router.ts` |
| Change the chat | `src/screens/talk.tsx`, `src/chat.css` and [the chat window](../../docs/design/chat.md) |
| Change a card | `src/ui/card.tsx` and [cards](../../docs/design/cards.md) |
| Add a state to the synthetic scene | `src/data/select.ts` reads the address, `src/data/synthetic-source.ts` acts on it |
| Change notifications | `src/push.ts` and `public/sw.js` |
| Change the work-only app | `src/mode.ts` and `HIDDEN_IN_WORK` in `src/router.ts` |
| Build test items or open the app in a unit test | `src/test/helpers.ts` |
| Drive a page or fake the core in Playwright | `tests/helpers.ts` |
| Add a screen to the CI captures | `SCREENS` in `tests/capture.spec.ts` |

## CONVENTIONS

- **Screens start in the prototype.** Change `docs/design/prototype/` and pass its checker before you port the change to `src/` ([design notes](../../docs/design/README.md)).
- **`?source=synthetic` shows the app without a core.** Without it, the dev and preview servers pass API calls to `LINA_CORE_URL`, or to the default in `vite.config.ts`.
- **Unit tests read Korean.** `src/test-setup.ts` sets the browser language to Korean. Set `LINA_TEST_CLOCK=HH:MM` to run them at a fixed time of day.
- **A new spec runs at three sizes.** `playwright.config.ts` runs it wide, wide in dark and on a phone; WebKit takes only the files it names. Use `phoneViewport` from `tests/helpers.ts` where the layouts differ.
- **Specs that need a core skip themselves without one.** [Mock gateway](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/mock.md#browser-specs-that-need-a-core) lists the script and setup each one needs.
- **`tests/numbered-reply.spec.ts` and `tests/oauth.spec.ts` do not skip.** They start a core with `cargo test`, so a full Playwright run needs Rust and the test database too.

## ANTI-PATTERNS

- **No text in a component.** Put it in the word tables. `src/words-ui.test.ts` reads every component file and fails on written text, labels and titles included.
- **No literal colour or font in CSS or code.** If one is needed, name it in `src/design/value-exceptions.json` with its count and reason. `npm run check:design` also fails on an exception the code no longer has.
- **Never edit the generated blocks in `src/design/tokens.css`.** `npm run tokens` writes them and the prototype's copy, and the check compares both files.
- **Do not call the core with `fetch` from a screen.** Go through `Source`, or the synthetic scene and the tests cannot answer the call.
- **Do not change notification words in one place.** `public/sw.js` cannot import the app's modules and keeps copies. `src/push-sw.test.tsx` compares them.
- **Do not drop the source note at the top of a `src/kit/` file.** It names the project and licence the code came from; [the licence list](../../docs/licenses.md) has the matching rows.
- **Do not decode images in unit tests.** `src/test/environment.ts` turns the image backend off because it made large pictures very slow. Check pictures in Playwright.

## COMMANDS

Run in `apps/`; the test configs use paths from there.

```sh
npm run dev
npx vitest run --config web/vitest.config.ts web/src/router.test.ts
npm run build && npx playwright test -c web/playwright.config.ts capture --project=wide
```

Playwright serves the last build, so build again after each change.
