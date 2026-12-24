# Scenarios

The scenario catalog lists saved and official scenarios and opens one scenario's page. No scenario service exists yet (lina#852), so the shipped screens say `없음`.

## Platforms

- `web`: shipped without data.
- `mac`: planned (M2).
- `iphone`: planned (M2).

## Intended behavior

- The catalog is `#/scenarios`. While the read is open it says `불러오는 중`. Without a service it says `없음` and shows no search field, no row and no example.
- The empty state is one raised card with an icon and a centered title. From 900 px wide it fills a centered 520 px column, and Back and the page title stand at the left edge of the page. Beside an open item, and on a phone, it fills its column.
- When a service returns scenarios, `내 시나리오` comes before `공식`. Each heading carries its count, and each row shows the name, the inputs on one line and a chevron. With no saved scenario the card says `저장한 시나리오 없음` above the official list. Search ignores letter case. With no match it says `결과 없음` under a search icon, without a card, and `검색어 지우기` brings the rows back and returns to the field.
- One scenario is `#/scenarios/<id>`. Without a service it says `없음` and `대화로 시작` stays off.
- Back from the catalog opens `나`. Back from a scenario opens the catalog.

## Sub-features

- `scenarios-open` the row in `나` opens the catalog
- `scenarios-unbuilt` the catalog without a service
- `scenarios-detail` a scenario's address without a service
- `scenarios-back` Back from the scenario and from the catalog

## How to get to it (user POV)

- The `시나리오` row in `나`.
- Addresses `/app/#/scenarios` and `/app/#/scenarios/<id>`.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The page is `/app/?source=synthetic`, which has no scenario service either.

- **Open.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive scenarios`. On `#/me` press `시나리오`: the address is `#/scenarios`.
- **Unbuilt.** `screen-scenarios` reads `없음` and holds no link and no search field. The card is 520 px wide at 1280 and 358 px at 390.
- **Detail.** `#/scenarios/one` reads `없음`, and `대화로 시작` is disabled.
- **Back.** `뒤로` opens `#/scenarios`, and `뒤로` again opens `나`.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/scenarios/scenarios-1280.{png,aria.yml,json}` and `scenarios-390.{png,aria.yml,json}`.

## Gotchas

- No address shows the filled list, because neither source returns scenarios. The unit test in `web/src/unbuilt.test.tsx` feeds entries through the source; the prototype draws the filled list from its fixtures.

## Not goals

- No creating or importing a scenario; authoring has no service (lina#897).
- No example scenarios built into the app.
