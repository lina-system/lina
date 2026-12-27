# Desk

Find a file in the Desk and follow it to the work that produced it. A direct link reveals the file in its folder.

## Platforms

- `web` shipped on wide and phone screens.
- `mac` planned.
- `iphone` planned.

## Intended behavior

- An open tool reads its records and access again on the live stream, including after a full resync. Unsaved text keeps the version it started from until a conflict is shown. A refused app token hides the text until the same token is entered again. Sign-out, another token or lost access to the tool or its source clears it.
- In a window an open tool has one bar: `도구` and the folder of the files it compares, its name, `보기` with how much it holds, `같이 쓰기` and Close. A tool that hides file names shows no folder. Escape closes the sharing panel before the tool.
- A tool whose read was lost says `읽기 실패` with a retry, and one already open keeps its rows. `열 수 없음` stands alone, for a tool that is gone or that the core cannot read.

- A direct link opens the folders that contain the file. Closing the preview leaves those folders open.
- Search finds file names, file contents and Brain pages. Each result includes its repository and path.
- The file list: a head of sort words with no fill, then one row per file with its name, who changed it (a face and the name), the date, the size and the kind; a Desk 660 px wide or less folds each row into two lines.
- In a window the four newest files stand above the list as cards with a picture of their kind, and a folder row says how many folders and files it holds. Opening a folder replaces the cards with the way to it; each step leads back. A filter lists the matching files under the folder each stands in. Its menus take the keys of a native select: arrows, Home, End, letters, Enter and Escape.
- In a window `파일 올리기` puts one file in the inbox. A name already there is refused with `같은 이름의 파일 있음`, and nothing is replaced.
- In a window an open file or tool leaves the Desk a 340 px column: the file tree and the tools, with search and the filter as buttons beside the title. The file fills the rest under one bar: its folders, name, size and kind, then its actions, with `닫기` last. Closing it returns to the list at the same place.
- A file shows its folders above its name and, after its size and kind, `초안` or `최종본`. Under `연결` it lists its related work, runs and citing Brain pages, one row each. It links to tools that can read it and checks access again when opening a tool.
- In a window 1200 px or wider the compare sets the two versions side by side under `변경 전` and `변경 후`. Under the file `판 기록` lists each version with the title of the run that made it, who saved it, when, and `복원` on the earlier ones, the compared one included. A text file with ten versions or fewer also shows the lines each version added and removed; the first has nothing before it, so it shows none.
- In a window a Markdown file opens as a card with its author and date, `미리보기` and `코드`, and buttons to copy, download and open it in a new window as plain text.
- A file with a history shows every version as a button, oldest first, the newest reading `vN 현재`, and a line naming the one shown (its number, who saved it, when). An earlier version opens a compare with the newest: a count of lines added and removed, then the lines with `+` or `-`. The actions under it are `vN 복원` (it restores as a new version) and `비교 닫기`, and a download for each of the two versions; with no compare open they are, in a window's bar or under the versions on a phone, `편집` or `새 버전 올리기`, `최종 승인` on a draft, and `vN 받기`.
- An unsaved text, a chosen replacement and an open compare are still there after a visit to another screen. If the file changed meanwhile, the draft stands under the latest text with `내 초안은 vN 기준`, and a compare keeps its lines under `vN 기준 비교 · 새 버전 vM 있음`; its restore waits until `현재 버전과 비교` is pressed. `취소` on a chosen replacement asks first, with `계속 편집` and `파일 버리기`. A file the core refuses this person drops its edit.
- Selecting a result from a goal or linked to-do opens that run's file. Its `데스크에서 열기` button opens the Desk file, which links back to the same work.
- A file with no preview shows its name, size and reason. Retry requests the file again when its address is missing or the read fails.
- When the download service reports an expired address, Retry requests a new one. A refused address or an unexplained 403 stops the download without requesting another address. A refused app token returns the user to sign-in.

## Sub-features

- `inbox` opens a PDF.
- `folders` reveals a nested text file.
- `retry` reads a large file again.
- `context` finds a contract and follows its links to a Brain page, a goal and a linked to-do.
- `versions` lists a file's versions and compares an earlier one.

## How to get to it (user POV)

Choose `데스크` on the wide rail or the phone's floating tab bar, or follow a file link under `#/desk/`.

## Driving it with verify.mjs

Preconditions: `verify.mjs doctor` reports a healthy synthetic instance.

Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive desk`.

- **Pinned tool.** On the Desk, press the star beside `Review queue`. In a window a `핀 고정` button appears in the rail and its menu opens the tool; on a phone the tool stands on the `나` page. Reload, open it, then press the star again: the shortcut goes and the Desk row stays. Search for `Review` finds the tool with its place and agent.
- **Draft.** Open Review queue from the Desk and type a draft. Go back and reopen the tool. Check that the draft remains. `web/tests/view-refresh.spec.ts` also opens it from chat and a goal, saves from a second browser page, reconnects after a 501-position gap and releases an older read last.
- **Inbox.** From `홈`, choose the `데스크` tab. Select `quote.pdf` in the inbox and check that a PDF page appears.
- **Folders.** Open `#/desk/studio/notes/mix/take-1.txt`. Check for `vocal -3 dB`. Use Back before the title to return to `데스크`. Check that the preview closes and `take-1.txt` remains visible in its folder.
- **Retry.** Open `media` and select `session.wav`. Retry and check that the missing address message returns.
- **Context.** Search for `Backup schedule` to find `brain/client.md`. Search for `contract.pdf` and distinguish `home` from `inbox`. Open `inbox/G3/contract.pdf`, check its final mark and follow the link to the citing page. From the file, visit the goal and the linked to-do in turn. In each detail, select the second result and follow its original file link back to the inbox PDF.

- **Versions.** Open `#/desk/studio/notes/mix/take-1.txt` with `&desk=versions` (the synthetic Desk then keeps a history for `take-1.txt` and `plan.md`). Check the buttons `v1`, `v2`, `v3 현재`. Choose `v1`: the compare reads `v1 → v3 · 추가 2줄 · 삭제 2줄` and `v1 복원` shows. `비교 닫기` takes the compare away.
- **Return to an edit.** Press `편집`, type, visit `#/goals/G1` and go back: the text is there. `web/tests/desk-edit-recovery.spec.ts` follows this, and against a faked core also a file that another client changed meanwhile and a replacement that is let go.
- **One version.** In that compare, follow `v1 열기`. The address ends in `?commit=...`, the text reads `vocal -2 dB`, and a reload keeps both. `최신 보기` leads to the current file and Back returns to v1. An address whose commit is gone shows `찾을 수 없음` and no text. In `#/goals/G1` with `&desk=versions`, the result `changes.md` reads `v1 · 새 버전 있음` and opens v1. `web/tests/desk-revision.spec.ts` follows the address part.
- **Folder and filter.** On a wide `#/desk`, open `studio` and check the way above the list; `데스크` in it brings the recent files back. Filter by `TXT` and check the heading `studio/notes/mix · TXT 1개`.

## Gotchas

The synthetic audio file has a size but no address. Use a playable file to check the waveform.

## Not goals

This drive does not edit files, restore a version or change access. The file view tests cover a tool losing read access after its link appears.
