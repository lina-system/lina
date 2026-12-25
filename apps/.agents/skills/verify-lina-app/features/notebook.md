# Agent notebook

## Platforms

Desktop side panel and full-screen phone page.

## Intended behavior

Each agent has a list of ideas and verdicts. An idea opens its prediction and measured results in the same frame.

## Sub-features

- The list starts with a count by verdict. Each idea shows its opening time, its most recent verdict time and its verdict as a word.
- An idea reads as a document: its title, its verdict and times, the prediction, the tries, then drop and reopen.
- Tries show the method, result, source, and reason for trying again in chronological order.
- Drop and reopen prepare a message with the entry ID. The person decides when to send it.

## How to get to it (user POV)

Open Pesk's chat, open the agent panel, and choose `실험 노트`.

## Driving it with verify.mjs

1. Open the notebook and capture the three verdicts.
2. Open `주간 묶음 발송` and choose `다시 열기`. Check the draft in Pesk's chat.
3. Return to the notebook and open `이미지 크기 줄이기`. Check the prediction, both measurements, and the reason for the second try. Capture the detail.

## Gotchas

Only the first synthetic agent has entries. Other agents show `기록 없음`.

## Not goals

The read API cannot change a verdict. The synthetic chat does not execute notebook tools.
