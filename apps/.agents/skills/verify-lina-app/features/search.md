# Search

## Platforms

- Web on desktop and phone.

## Intended behavior

The search field finds agents by name and asks the core for matching work. It accepts part of a Korean word. The results are one list. Each row has an icon, the title and a second line that starts with its kind. Within a kind the best match comes first. Choosing a row opens that item. Going back restores the search query and results.

## Sub-features

- Goals, personal to-dos, ideas, tasks, cards, results and files each name their kind on the second line.
- A run opens its task history. A report opens the report. A file opens the artifact from that run. An idea opens its shared page.
- Matching conversation messages come last as `대화` and open the message in its chat.
- A new search replaces the previous one. A failed search shows an error. A successful search with no matches shows `결과 없음`.

## How to get to it (user POV)

Choose `검색` on the wide rail or beside the phone's floating tabs to open full-screen search. Desktop also supports Command+K and Control+K. In a phone conversation, use `검색` in the header.

## Driving it with verify.mjs

Preconditions: `verify.mjs doctor` reports a healthy synthetic instance.

Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive search` from `app`.

1. Open search with Command+K at 1280 or the `검색` button beside the tabs at 390. Check that the input has focus.
2. Search for `백업` and open the completed task `백업: 지난 기록 살펴보기`.
3. Search for `검색` to open `검색 속도 개선`. Repeat to open the card `자주 쓰는 검색어 열 개 확인 필요`.
4. Search for `문구 확인` and open the personal to-do `공지 문구 확인`.
5. Search for `백업` again. Check the goal, both tasks, the run summary and `백업 기록 요약`, each with its kind on the second line. Capture the list.
6. Search for `기록 요` and open the file `백업 기록 요약`. Check that the file view opens. Use browser Back and check that the search address, `기록 요` and the file row return. Choose `뒤로` beside the search field and check that search closes and the `검색` button is visible again.

## Gotchas

The input and the agent names can appear before the work results. Wait for the matching row. The default scene has no shared idea page.

## Not goals

The search field does not edit work or send a message.
