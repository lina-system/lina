---
name: timetable-lookup
disable-model-invocation: true
description: "The timetable kit's method: find planned KTX trains between two stations on a date in the operator's reviewed, published workbook, matched on this machine. It reads no live service, seat or fare and books nothing."
---
Find the planned trains a task asks for in the one published workbook LINA has reviewed, and leave the result as a file the core checks again.

## Workflow

1. Take the departure station, arrival station, date and departure window from the brief. When one is missing, end with `result: blocked` and name it. Never guess a station or a date.
2. From the result folder, run the lookup once:
   `NODE_USE_ENV_PROXY=1 node <skills>/timetable-lookup/scripts/lookup.mjs --from 서울 --to 부산 --date 2026-12-28 --after 08:00 --before 09:00`
   Both ends of the window count. It writes `timetable.json`, and `timetable.xlsx` when it read the workbook.
3. Run `node <skills>/timetable-lookup/scripts/check.mjs` in the same folder. The core reruns it on the uploaded files.
4. Report by `result`, and name the files you have under `artifacts`.

| `result` | What to report |
| --- | --- |
| `matched` | The planned trains, with the operator, the reference date and the effective period from `source`. |
| `no_match` | The timetable covers the date and lists no direct train in the window. `direct_route` is false when no table runs from the first station to the second. |
| `station_not_found` | The timetable names no such station. Give the names in `stations`. |
| `outside_coverage` | The date is outside the effective period in `source`. This says nothing about whether trains run. |
| `unreadable` | The file is not the reviewed one, or its columns, times or days cannot be read. End with `result: blocked` and give `reason`. |
| `timeout`, `unreachable` | The file did not arrive. End with `result: blocked`. Do not run it again on your own. |
| `unavailable` | The source may not be used. End with `result: blocked` and give `code` and `reason`. |

## Rules

- The result is a plan. Say that live service, delays, seats, fares and public holiday changes were not checked, and infer none of them.
- Never sign in, hold a seat, join a waitlist, book, pay or cancel, and never search again on a timer.
- The stations, date and times go into no request. Do not look them up on another site when this lookup gives no answer.
- [references/source.json](references/source.json) is the reviewed source. A run never edits it or reads another file in its place.
