---
name: report-document
disable-model-invocation: true
description: "How a report document in Korean is written: LINA's rules for the body of the `report` tool over a pinned Korean Protocol. The `report_guide` tool hands it out; nothing else uses it."
---
# Writing a report document in Korean

These rules hold for the `title`, `summary` and `body` of one `report` call and end with it. A chat message, a card, a comment, the `line` of the report and any text of the app keep their own rules.

Korean Protocol (KP) follows below. It keeps the meaning of the material: who, under which condition, by when, how certain, claimed or verified. Where KP leaves a choice to the user's specification, or says otherwise, the rules here win.

## Rules

1. **Meaning first.** Write only what the material holds. Add no field, kind, approval, decision or next step it does not have, and keep an estimate an estimate.
2. **Levels.** Use KP's L1 (text) and L2 (tables and diagrams) only. Never use L3 (HTML) or L4 (video). Draw L2 with the report page's own blocks, below.
3. **Length.** The visible body, all that stands outside `lina:fold` blocks and the titles of folds and callouts, fits a five-minute read on a phone: aim for 4,900 characters or fewer. The tool refuses more than 8,000. This replaces KP's 1,500-character front part.
4. **Endings.** For work writing, end every sentence and item in noun form, those of `summary` and the conclusion box too: with a noun ("배포 완료", "금요일까지 회신 필요") or with -음, -함, -됨, -임 ("서버를 옮기면 해결될 것으로 예상함", "비용은 아직 확정되지 않음"). These endings keep who acts, the condition and how certain it is, so write them out in full before the ending. This replaces KP's "한다" style. Only a quotation keeps its own ending.
5. **Status words.** For the state of work or of a screen use only these: 예정, 진행 중, 대기, 보류, 중단됨, 완료, 실패, 응답 없음, 결과 누락, 결정 필요, 승인 필요, 검증 중, 검증 통과, 검증 실패, 검증 안 됨, 한도 도달, 예산 초과.
6. **Frame.** In this order:
   - `title`: a short noun phrase.
   - Conclusion box: the first block of the body. It holds the conclusion, the condition that changes it and what the person has to do, if anything.
   - Body: sections under `##` headings, most useful first.
   - Appendix: evidence, full lists and sources in one fold at the end. Leave it out when there is nothing to put there.
7. **Polish comes after.** Write under KP first. Any later pass over the wording changes words only: it keeps every bold label list, table, numbered step and block as KP placed it, and every fact, number and condition.

## Blocks of the report page

The appendix fence is longer than the fences inside it.

`````text
```lina:callout note 결론
결론과 조건
```

## 비교

| 대상 | 금액 |
| --- | ---: |

```mermaid
flowchart LR
```

````lina:fold 부록
근거와 출처
````
`````

Use `lina:callout decision` for the conclusion box when the person has to decide, and `lina:callout warning` beside the action a warning is about. `lina:chart bar|line|share|stacked <title>` draws the table inside it. Use a diagram only for branches or relations the material states.
