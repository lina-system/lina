# KORAIL: read planned KTX trains

**Status:** Unavailable: `permission_unconfirmed`. It can be turned on when KORAIL's permission for this use is on record and the results agree with a real workbook.
**Reviewed:** 2026-12-23

## Source and licence

| Question | Finding |
| --- | --- |
| Upstream and commit | [NomaDamas/k-skill](https://github.com/NomaDamas/k-skill/tree/4e3bb066c8bce18d88e414d8606b8b24077e172d) at `4e3bb066c8bce18d88e414d8606b8b24077e172d` |
| Files read | `docs/features/railway-timetable.md`; in `railway-timetable/`: `SKILL.md`, `instruction.md`, `skill.json`, the three files of `references/`, `scripts/railway_timetable.py`, `scripts/ktx_backend.py`, `scripts/ktx_timetable.py` and both lock files; `scripts/test_railway_timetable.py`; `package.json`; the three licence files below |
| Dependencies and versions | Python 3.11 or later, `openpyxl` 3.1.5 and `et-xmlfile` 2.0.0, pinned with hashes in the lock files. The guide starts them through `npx -y @nomadamas/k-skill@0`, which takes the newest 0.x release at runtime. |
| Licence, and parts under another licence | The repository default is [MIT](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/LICENSE), "Copyright (c) 2026" with no name. The [proxy](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/packages/k-skill-proxy/LICENSE) (0.12.1) and the [dashboard](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/infra/k-skill-proxy-dashboard/LICENSE) are AGPL-3.0-only. The railway procedure uses neither of them. |
| Change history | Two commits touch the skill up to the pin: `98b7ee80ba` (2026-09-05) reduced several operators to KORAIL's timetable, and `b1d9915a40` (2026-09-15) added the CLI's update command. The first also wrote the guide. |
| What LINA reuses | Facts only: the public page, that the file is an `.xlsx`, and the headings `열차번호`, `편성` and `비고`. LINA's reader is its own code with no dependency. No upstream text or code is in this repository, so no notice is due. |
| Official data source | The board [열차운임/시간표](https://www.korail.com/ticket/reserve/train-timeTable) on `www.korail.com`, which KORAIL's site links from [열차시간표·노선도](https://info.korail.com/info/contents.do?key=857). On 2026-12-23 its newest KTX entry was "KTX 시간표(2026. 11. 1. 기준)", posted 2026-09-16, with an attachment stored under 2026-10-13: a file can be replaced under the same title. |
| Upstream's own limit on use | Its [disclaimer](https://github.com/NomaDamas/k-skill/blob/4e3bb066c8bce18d88e414d8606b8b24077e172d/railway-timetable/references/DISCLAIMER.md) keeps the skill to personal, non-organisational lookups and rules out systematic or bulk collection, building a database, getting around access controls and disturbing the service. LINA reuses no part of the skill, so this limit is not the one that decides, and it grants nothing for KORAIL's data. Whether a product may make this lookup is the first open question. |
| Terms of the data and permitted use | **Unconfirmed.** See below. |

### What the official terms say

| Page, read 2026-12-23 | What it says | Why it does not settle this use |
| --- | --- | --- |
| [저작권정책](https://info.korail.com/info/contents.do?key=924) and [열차시간표·노선도](https://info.korail.com/info/contents.do?key=857) | 본 저작물은 "공공누리 제4유형 : 출처표시 + 상업적 이용금지 + 변경금지" 조건에 따라 이용할 수 있습니다. | Type 4 allows use with attribution and forbids commercial use and changes. LINA is a product, and showing selected rows may count as a change. |
| The timetable board itself | No licence mark was found on the page or in its file list. | It does not say whether the notice on `info.korail.com` covers its files. |
| [공공데이터란?](https://info.korail.com/info/contents.do?key=761) | 공공데이터는 누구나 이용가능하고, 영리 목적의 이용을 포함한 자유로운 활용이 보장됩니다. | It speaks of data KORAIL provides as public data. The same page also carries the type 4 notice. |
| [열차운임 및 시간표(열차 및 전철)](https://www.data.go.kr/data/15052169/fileData.do) on data.go.kr | 이용허락범위 제한 없음 | The entry is "20210504", 1회성 데이터, and links to an address on KORAIL's former ticket site. It does not name the current workbook. |

`robots.txt` on `www.korail.com` does not disallow the board or its files. That is no licence.

## Data and control

| Question | Finding |
| --- | --- |
| Recipients and the fields each receives | `www.korail.com` alone: one GET of the pinned file's address, with no query, cookie, sign-in or referrer. It learns the network address and that the file was read. Stations, date and times stay on the machine. |
| Proxy | No service proxy. A run's traffic passes LINA's own [outbound gate](../../docs/core/nodes.md#worker-outbound-gate). |
| Personal data, retention and masking | The request holds none. The stations and date are the person's travel plan: they stay in the run's `timetable.json` in core storage, and in no example or source record. |
| Authentication | None. |
| Cost | None. |
| Approval | None for a read. Opening KORAIL's booking page is a separate action that the person starts. |
| Behaviour on failure | One attempt within 30 seconds. `timeout`, `unreachable` and `unreadable` are separate results, and none is reported as "no trains". |
| Behaviour when access is revoked | `unavailable` in the kit's manifest makes the core refuse new tasks and queued runs. `permission` in [source.json](../skills/timetable-lookup/references/source.json) makes the lookup stop before it connects. |

## Guide compared with the real procedure

The guide's limits hold in the code: it reads KORAIL's board, downloads a workbook, and has no sign-in, booking or repeat call. LINA differs where the code goes further than the evidence.

| Upstream code | LINA |
| --- | --- |
| Reads the board and takes the newest file whose title date is not after the requested day. The end of the period is unknown, so any later day counts as covered. | Reads one file pinned by address and SHA-256, with both ends of its period in the reviewed record. |
| `월~금` becomes Monday and Friday only, since the range sign is dropped. | Reads it as a range. |
| An unknown or empty note counts as running on the day. | `unreadable`: the file does not say. |
| A time of `00:00` is dropped without a word. | `unreadable`: it could be midnight or an empty formula. |
| "역" is removed anywhere in a name. | Removed only at the end. |
| A missing 비고 column is ignored. | `unreadable`. So are a missing heading inside a table, a column of a searched station without any time in a table that runs in the searched direction (even one of one train), anything but a time or an empty mark under a station, a time under no station, times, a day note or a train type in a row without a train number, times against the order of the stations, and a formula without a stored value. |
| Every failure is one error text and exit code 2. | Each cause is its own result. |

## Tests and real data

- **Synthetic.** `toolbox/skills/timetable-lookup/scripts/lookup.test.mjs` covers the 08:10 and 10:20 trains, station order, days, both ends of the period, each failure, and what a controlled receiver gets.
- **Real workbook: NOT RUN.** The terms do not confirm the use, so no KORAIL workbook was downloaded. Its sheet layout, day notes and empty-time marks are known only from the upstream code. The strict reader may refuse a real file until this is checked.

## Turning it on

One pull request, after the first question is answered:

1. Record the permission here with its address or letter.
2. Compare at least one route in each direction, on a weekday and a weekend day, with the real workbook, and fix the reader where they differ. See whether one train number can stand on two sheets with different times: the reader gives both. Compare the headings by eye: the reader cannot notice station headings that are swapped or renamed, a column deleted together with its heading, a column whose times slid up a row, a column of station times, notes or types that slid down and lost its last value, or a table below another whose whole heading row is gone, and may then miss trains or give them for the wrong direction. It refuses a label to the left of the headings, a visible sheet without a timetable, a blank column inside a table, a time stored as `0`, a time without a train number, a footnote or section title in the 비고 or 편성 column, a separator row of `-`, a number with a decimal part above or beside a table, and marks such as `↓` for a train that passes: see whether the real file has them.
3. In `source.json`, set `permission.status` to `confirmed` and fill `workbook`: `title`, `url`, `sha256`, `reference_date`, `effective_from` and `effective_to`.
4. Remove `unavailable` from the kit's manifest and list the kind in the `plan` tool's schema.
5. Run one goal through a worker behind the outbound gate.

Each new KORAIL timetable then needs steps 2 and 3 again.

## Open questions

1. May LINA, a product under the Sustainable Use License, download KORAIL's published KTX workbook and show its user rows selected from it, with attribution? Which terms cover files on the `www.korail.com` board?
2. When does a published timetable stop applying? The title gives only its first day.
3. Would KORAIL's API [열차운행정보](https://www.data.go.kr/data/15125762/openapi.do) serve better? Its page lists planned departures and arrivals under "이용허락범위 제한 없음". It needs an account and a key, and it was not reviewed: a call may carry the date or stations, which this lookup keeps on the machine.
