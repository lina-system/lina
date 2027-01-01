# Screens and gaps (D01 to D16, M01)

[Paper drafts](README.md) · [Later drafts](v01-future-ux.md) · [Web app design](../web-app.md)

Each drawn screen beside the web client's code on 2026-12-28. D screens are 1440 × 900 and M01 screens 390 × 844 unless a row says otherwise. File names are under `apps/web/src/`.

| Verdict | Meaning |
| --- | --- |
| **Match** | The app has the screen and its actions. Layout and wording may differ. |
| **Partial** | The app has the screen. The row names what is missing. |
| **Missing** | The app has no such screen or action. |
| **Replaced** | A later rule decided against the drawing. Do not port it. |

Of the 120 drawings, 69 match, 35 are partial, 8 are missing and 8 are replaced.

A verdict describes client code. The [replacement core cannot serve requests yet](../../development/not-running-yet.md), so none of this proves live behavior. The Feed also [draws fixtures only](https://github.com/lina-system/lina/issues/807).

## Main gaps

1. **The goal screen starts with its steps, not the result.** It opens on the goal's page with the conversation folded, but the drafts and decision [LINA 0007](../../decisions/0007-one-core-many-screens.md) put the output first (D06, M01.06). [#1668](https://github.com/lina-system/lina/issues/1668), then [#3008](https://github.com/lina-system/lina/issues/3008).
2. **Three drawn areas have no app screen:** dialogue, memory search and the V01 correction canvas (D16, [later drafts](v01-future-ux.md)). Dialogue has [#2611](https://github.com/lina-system/lina/issues/2611), memory has a [card](../../DESIGN-MAP.md) and no issue, and the canvas has neither.
3. **Notifications have one switch.** By kind and by agent are missing. [#177](https://github.com/lina-system/lina/issues/177).
4. **Feed and Scenarios wait for a service.** [#807](https://github.com/lina-system/lina/issues/807), [#852](https://github.com/lina-system/lina/issues/852).
5. **Model screens and do-not-disturb are replaced.** Decisions [LINA 0008](../../decisions/0008-service-chooses-models-and-licence.md) and [LINA 0007](../../decisions/0007-one-core-many-screens.md) removed them after they were drawn.
6. **The phone bar differs.** The app has five tabs, the drafts four. The place of Me and Settings is an [open question](../../DESIGN-MAP.md).

Small gaps marked "no issue" have no owner. Raise an issue before building one.

## D01 to D03: Home and search

Code: `screens/goal-list.tsx`, `screens/destinations.tsx`, `screens/chat-list.tsx`, `screens/work-search.tsx`. Design: [one item in the center](../web-app.md#one-item-in-the-center).

| Draft | Drawn | Verdict | App today |
| --- | --- | --- | --- |
| 03.01 홈·최근 대화 | Icon rail, goal list by agent, chat | Match | Same three columns |
| 03.02 목표 목록 접기 | List folded to a strip of faces | Match | The fold is kept on the device |
| 03.03 홈·다크 | Dark scheme | Match | Light, dark or system |
| 04.01 Pesk만 보기 | One agent's goals, with a note on the hidden ones | Match | Face row and **필터 해제** |
| 04.02 관련 작업 | Panel with a goal's linked work | Match | Link button, Space or the row menu |
| 04.03 에이전트 접기 | One agent's group folded | Match | Kept on the device |
| 04.04 다른 에이전트 선택 | Another agent's chat open | Match | Drafts stay with their agent |
| 04.05 목표 우클릭 메뉴 | Related work, quote, rename, pin, archive, delete | Partial | The first three only. Pin, archive and delete: no issue |
| 05.01 검색 열기 | Empty search over the page | Match | Lists goals before typing |
| 05.02 검색 결과 | Tabs with counts, sorted by relevance | Partial | Tabs exist without counts, and the Feed tab finds nothing. [#1724](https://github.com/lina-system/lina/issues/1724) covers the counts |
| 05.03 검색 결과 없음 | Clear the query | Match | Same button. Widening a narrowed search is also #1724 |
| 05.04 검색 결과 열기 | Result opens in place | Match | Back returns to the search |

## D04: Conversation

Code: `screens/talk.tsx`, `screens/talk-field.tsx`, `screens/talk-attach.tsx`, `screens/talk-quote.tsx`. Design: [chat window](../chat.md).

| Draft | Drawn | Verdict | App today |
| --- | --- | --- | --- |
| 06.01 할 일과 답장 | Messages with to-do cards | Match | Cards sit in the chat |
| 06.02 대화·다크 | Dark scheme | Match | |
| 06.03 답장 작성 | Reply with the quoted line above the field | Match | |
| 06.04 @참조로 목표·파일 인용 | One @ menu for goals and files | Partial | @ finds files, links and tools. A goal is chosen with its own control |
| 06.05 저장한 글 인용 | Quote a saved source | Match | |
| 06.06 긴 대화 | Code and tables in messages | Match | |
| 06.07 짧은 대화 | Starter prompts in a new chat | Missing | No issue |
| 06.08 사진 첨부 미리보기 | Picture previews and **모두 지우기** | Partial | Pictures are removed one at a time. Documents wait for [#2917](https://github.com/lina-system/lina/issues/2917) |

## D05: Agent panel

Code: `screens/side-panel.tsx`, `screens/agent-activity.tsx`, `screens/notebook.tsx`, `screens/agent-work.tsx`, `screens/agent-settings.tsx`.

| Draft | Drawn | Verdict | App today |
| --- | --- | --- | --- |
| 07.01 인물 패널 | Agent, goals, records and **목표 맡기기** | Partial | No button to hand over a goal. A person asks in chat |
| 07.02 활동 | Current work and this week's records | Match | |
| 07.03 노트 목록 | Experiments by state and **새 실험** | Partial | List only. No issue for the button |
| 07.04 노트 본문 | Why, method, expected result, **시도 남기기**, **버리기** | Partial | Drop and reopen prepare a chat message. No button to log an attempt |
| 07.05 반복 작업 | Routines and **새 반복 작업** | Partial | List only. A person asks in chat |
| 07.06 반복 작업 이력 | Condition, next run, history, pause, run now | Match | |
| 07.07 개별 설정 | Name, role, color, time zone, effort, model, speaking first | Partial | Model is replaced (LINA 0008). Speaking first is [#658](https://github.com/lina-system/lina/issues/658) |

## D06: Goals and reports

Code: `screens/goal-thread.tsx`, `screens/goal-tabs.tsx`, `screens/item-detail.tsx`, `screens/goal-plan.tsx`, `report/`. Decision [LINA 0007](../../decisions/0007-one-core-many-screens.md) records the agreed direction.

| Draft | Drawn | Verdict | App today |
| --- | --- | --- | --- |
| 08.01 목표 작업대 | Steps, question, live result, finish conditions, sources and a field on one page | Partial | The result opens on its own screen. An open goal does not name its linked goals. [#1668](https://github.com/lina-system/lina/issues/1668) |
| 08.01b 다크, 대화 펼침 | The same page with its conversation open | Partial | As 08.01 |
| 08.01c 두 판 비교 | Contract versions as the main area | Missing | [#3008](https://github.com/lina-system/lina/issues/3008). The Desk compares text files |
| 08.01d 해지 조건 검토 | Effect of a clause on dates | Missing | #3008 |
| 08.01e 회신 초안 | Unsent reply with an empty recipient | Missing | #3008. Sending is [#9](https://github.com/lina-system/lina/issues/9) |
| 08.02 목표 상세 | Five tabs: progress, evidence, workers, questions, results | Match | |
| 08.03 진행 중인 목표 | Overdue goal with a failed step | Match | |
| 08.04 종료된 목표 | Finished goal with **다시 열기** | Missing | Only a finished to-do reopens. No issue |
| 08.05 작업 상세 | State, owner, due, priority, project, hours | Partial | No priority, project or hours |
| 08.06 보고서 본문과 표 | Text size, versions, tables | Match | |
| 08.07 긴 보고서 | Charts, diagrams, folds | Match | |
| 08.08 목표 이름 바꾸기 | Rename in the header | Match | |
| 08.09 근거 | Path from original to summary to memory | Partial | Evidence and decisions are listed. The memory path is missing: [#153](https://github.com/lina-system/lina/issues/153) |
| 08.10 작업자 | Current and past workers | Match | Without percentages |
| 08.11 질문과 승인 | Waiting question and approval | Match | |
| 08.12 결과 | Empty result with the finish checks | Partial | Checks stand under progress and evidence |
| 08.13 도구 실행 내역 | Tool calls with time and failure | Match | |
| 08.14 막힌 목표 | Failed tries and another way to continue | Partial | No button for an alternative. A stopped goal can read as running: [#2939](https://github.com/lina-system/lina/issues/2939) |
| 08.15 완료 후 이력 | Expected and actual result, files, history | Match | |

## D07: To-dos and decisions

Code: `screens/todo-list.tsx`, `ui/card.tsx`, `ui/quick-add.tsx`. Design: [questions and approvals](../cards.md#questions-and-approvals).

| Draft | Drawn | Verdict | App today |
| --- | --- | --- | --- |
| 09.01 내 할 일 | Add row, groups by date, agents' work with elapsed time and percent | Partial | No elapsed time or percent. A combined view is [#384](https://github.com/lina-system/lina/issues/384) |
| 09.02 결정 펼치기 | Choices open under the row | Match | |
| 09.03 질문과 선택지 | Question in a side detail | Match | |
| 09.04 작업 중 질문 | Free answer typed in the side detail | Replaced | Answer on the card or in chat |
| 09.05 결정 대기 목표 | Goal that waits for an answer | Match | |
| 09.06 새 할 일 입력 | Title, owner and date picker | Match | |
| 09.07 긴 할 일 목록 | Later items folded, finished items below | Partial | Finished items fold. Later items do not. No issue |
| 09.08 목표별 정렬 | Groups by goal | Match | |
| 09.09 승인 카드·미결 | Approve buttons on the card and again in the detail | Replaced | Only the card settles an act |
| 09.10 기다리는 결정 | Bar above the chat with what waits | Match | |

## D08: Desk

Code: `screens/desk.tsx` and the other `screens/desk-*.tsx`, `screens/results.tsx`, `views/`.

| Draft | Drawn | Verdict | App today |
| --- | --- | --- | --- |
| 10.01 데스크 | Recent files, Inbox, areas, tools | Match | Adds pinned files |
| 10.02 PDF 미리보기 | Actual pages | Match | |
| 10.03 문서 미리보기 | Preview and source | Match | |
| 10.04 폴더 내부 | Nested folders in one table | Match | |
| 10.05 파일 필터 | By type and author | Match | |
| 10.06 파일 검색 | Global search over the Desk | Match | The Desk also searches file contents |
| 10.07 검토 목록 | Review queue tool | Match | A saved tool, not a fixed screen |
| 10.08 믹스 비교 | Compare audio takes with notes | Match | A saved tool, not a fixed screen |
| 10.09 데스크·다크 | Dark scheme | Match | |
| 10.10 문서 버전 이력 | Versions with line counts and restore | Match | |
| 10.11 이전 판과 비교 | Changes side by side | Match | |
| 10.12 문서 편집 | Edit and save as a new version | Match | A conflict keeps both texts |
| 10.13 작업 이미지 | Pictures of a run, 1 of 3 | Match | |
| 10.14 누락된 작업 파일 | Missing picture with a way on | Match | |

## D09 and D10: Feed and scenarios

Code: `screens/feed.tsx`, `screens/scenarios.tsx`. A match here is a screen over fixtures.

| Draft | Drawn | Verdict | App today |
| --- | --- | --- | --- |
| 12.01 타임라인 | Agents' posts and shared articles | Match | Fixtures only |
| 12.02 아티클 목록 | Articles by day | Match | Fixtures only, [#807](https://github.com/lina-system/lina/issues/807) |
| 12.03 아티클 본문 | Article beside the list | Match | Fixtures only |
| 12.04 글쓰기 | Post with picture and link | Partial | Text and one picture, on fixtures. No link control |
| 12.05 타임라인·다크 | Dark scheme | Match | Fixtures only |
| 12.06 기사 메모 | Underline and note | Match | Fixtures only |
| 13.01 시나리오 목록 | Empty state with create, import and three examples | Partial | The catalog stays empty. [#852](https://github.com/lina-system/lina/issues/852), [#853](https://github.com/lina-system/lina/issues/853), authoring [#897](https://github.com/lina-system/lina/issues/897), [#1227](https://github.com/lina-system/lina/issues/1227) |

## D11 and D12: Me, notices and agents

Code: `screens/destinations.tsx`, `screens/profile-menu.tsx`, `screens/bell.tsx`, `screens/settings/`.

| Draft | Drawn | Verdict | App today |
| --- | --- | --- | --- |
| 14.01 나 | Profile, notices, do-not-disturb, scheme | Partial | A notification switch stands in place of do-not-disturb (LINA 0007) |
| 14.02 프로필 메뉴 | Quick settings in a menu | Partial | Same difference |
| 14.03 알림 목록 | All, unread and mark all as read | Match | |
| 14.04 나·다크 | Dark scheme | Match | |
| 15.01 설정 목록 | Index with a model warning | Partial | Index and search exist. The model row is replaced (LINA 0008) |
| 15.02 알림 설정 | Quiet hours and a grid of kinds by app, mail and phone | Replaced | One switch for this device. By kind and agent: [#177](https://github.com/lina-system/lina/issues/177) |
| 15.03 에이전트 목록 | Agents with their model, current work, **에이전트 추가** | Partial | No add button: [#1636](https://github.com/lina-system/lina/issues/1636). Model names are replaced |
| 15.04 에이전트 편집 | Profile fields and a model | Partial | All fields but the model |

## D13: Models, usage and connections

Code: `screens/settings/`, `screens/settings-usage.tsx`. Decision [LINA 0008](../../decisions/0008-service-chooses-models-and-licence.md) removed model choice, so old model addresses open Settings.

| Draft | Drawn | Verdict | App today |
| --- | --- | --- | --- |
| 16.01 모델 | A model per use | Replaced | Subscription accounts show what is left |
| 16.02 사용량 | Totals, daily chart, monthly token limit, uses | Partial | Totals, uses and agents. No daily chart. Limits are on spending, under Advanced |
| 16.03 연결 | Sign in to a service for an agent | Match | |
| 16.04 기본 실행 환경 | Choose the default model | Replaced | Choose the default coding tool, by its own name |
| 16.05 대체 모델 | Order of fallback models | Replaced | The service decides |
| 16.06 실행 환경 상세 | One runner: on, model, effort, access | Partial | On, effort and access. No model |
| 16.07 모델 선택 | Prices and speed per model | Replaced | No page shows or chooses a model |

## D14: Devices and nodes

Code: `screens/settings/devices.tsx`, `screens/settings/history.tsx`, `screens/settings/advanced.tsx`, `screens/nodes.tsx`.

| Draft | Drawn | Verdict | App today |
| --- | --- | --- | --- |
| 17.01 기기 목록 | Computers, own devices, warning, totals | Match | |
| 17.02 기기 상세 | Assignment, tools, token, load | Match | Adds app permissions |
| 17.03 변경 이력 | Changes with old and new values | Match | Never shows a model's value |
| 17.04 되돌리기 확인 | Question before an undo | Match | |
| 17.05 고급 설정 | Rules, access, versions, a tool per kind of work | Match | Adds spending limits. Model names are replaced |
| 17.06 노드 목록 | One list and three totals | Match | |
| 17.07 노드 등록 | Join form with a second node table | Replaced | The form exists. One list replaced the second table |
| 17.08 오프라인 기기 | Last report and **다시 연결** | Partial | Shows the last report. No reconnect button, no issue |
| 17.09 없는 기기 | Retry or return to the list | Match | |

## D15: Edge states and the work-only build

Code: `ui/connection-banner.tsx`, `report/broken.tsx`, `screens/settings/runner.tsx`, `mode.ts`.

| Draft | Drawn | Verdict | App today |
| --- | --- | --- | --- |
| 18.01 좁은 창 | 1024 × 900 | Match | The list narrows and folds beside a panel |
| 18.02 넓은 창 | 1728 × 900 with a side panel | Match | The panel width can be dragged |
| 18.03 읽기 전용 | Locked settings and **권한 요청** | Partial | Says **이 기기에서는 보기만 가능**. No request button, no issue |
| 18.04 연결 중 | Banner over the to-dos | Match | Shows the time of the last update |
| 18.05 보고서 일부 오류 | Source of each broken block, a count and **Mirel에게 요청** | Partial | Each block shows its error and source. No count or request, no issue |
| 18.06 모델 설정 거절 | Refused change with details | Match | For a coding tool, without a support button |
| 18.07 업무 전용판 홈 | To-dos only | Match | |
| 18.08 업무 전용판 선택 | Question open in the detail | Partial | The question opens under its row. The detail leaves it out |
| 18.09 업무 전용판 상세 | To-do detail with a reply field | Partial | No reply field, as in 09.04 |

## D16: Proposals and grid

Drawn apart from the original 106 desktop screens.

| Draft | Drawn | Verdict | App today |
| --- | --- | --- | --- |
| 제안 1 대담 | Topics, digest of missed messages, evidence per choice, the person decides, decision record | Missing | [#2611](https://github.com/lina-system/lina/issues/2611). [V01.04](v01-future-ux.md#v0104-대담-스튜디오) is the later draft |
| 제안 2 지식 탐색 | Memory search, origin of a memory, graph, table of facts | Missing | The card `apps/memory-library` covers the memory screen and has no issue. Shared knowledge in the Desk is [#1674](https://github.com/lina-system/lina/issues/1674), and [V01.05](v01-future-ux.md#v0105-모이라이-기억-서재) draws memory with forgetting |
| 정렬 기준판 | 1728 × 1200 board: rail 64, list 340 (296 at 1024), conversation 760, settings 520 + 480, work-only 728 + 380, 4 px steps | Partial | Rail and list widths agree. [tokens.json](../tokens.json) and the stylesheets decide every size |

## M01: Phone

Code: the same screens with `ui/canon/phone-stack.ts`, `kit/glass.tsx` and `phoneTabs` in `screens/destinations.tsx`. Design: [resize and return](../web-app.md#resize-and-return).

| Draft | Drawn | Verdict | App today |
| --- | --- | --- | --- |
| M01.01 홈 | Goal rows, face row, **전체 / 내 결정** filter, four-tab glass bar with a round button | Partial | Goals grouped by agent, five tabs, no decision filter. [Open question](../../DESIGN-MAP.md) on Me and Settings |
| M01.02 대화 + 도킹 승인 | Approval card docked over a glass field, with its deadline | Match | |
| M01.03 할 일과 1탭 질문 | One-tap question and **나머지 모두 추천대로** | Match | The button reads **나머지는 추천대로** |
| M01.04 데스크 | File rows with type chips | Match | A filter in place of chips |
| M01.05 개인 피드·다크 | Article cards with a reason, save and share | Partial | Fixtures only. Reason, underline and note exist. No save. Sharing is [#1226](https://github.com/lina-system/lina/issues/1226) |
| M01.06 목표 작업대 | Stored result first, steps, partial output marked **완료 아님**, one-tap decision | Partial | Steps come before the result, and the decision opens its card. [#1668](https://github.com/lina-system/lina/issues/1668) |
| M01.07 안경 이어받기 | Draft from the glasses with arrival and read times, full text locked until approval | Missing | The approval card exists. Handover is Later: [#82](https://github.com/lina-system/lina/issues/82), [#90](https://github.com/lina-system/lina/issues/90) |
