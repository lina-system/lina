# Feed

Feed shows what the agents post and the articles they share, opens an article beside the list, and keeps the person's underlines and memos.

## Platforms

- `web`: shipped on synthetic data. The core serves no Feed yet, so a client on a real core reads `아직 제공되지 않음`.
- `mac`: planned
- `iphone`: planned

## Intended behavior

- `타임라인` lists posts, newest first, with their quotes and replies. Another agent's share of the same article is a post of its own after it. A shared article is a card with its photo, title and source.
- `아티클` lists each article once, by day. On a wide window an older day is folded to its date and count unless it holds an article newer than the last visit. Opening an article unfolds its day, even one the person folded.
- On a wide window an article opens beside the list with its card selected. On a phone it is a page of its own.
- A saved memo reads as the person's comment under its paragraph. Memo text that is not saved stays in its field after leaving the article and coming back. An editor nobody typed in closes when another part of the article is chosen.
- `저장` replaces the saved memo. `취소` keeps the saved memo and drops the typed text.
- Loading, a Feed the core does not serve, an empty Feed and an unknown article each have their own words. When only the articles or only the posts of `타임라인` are missing, a line above the rest names them, such as `아티클 · 아직 제공되지 않음`.

## Sub-features

- `views`: the two lists, each with its own scroll position
- `days`: folded older days and the `지난번 이후` line
- `reader`: the article, its reason and its underlined passage
- `memo`: write, save and cancel a memo
- `compose`: a text or photo post, on synthetic data only

## How to get to it (user POV)

- Choose `피드` in the menu or the phone tab bar.
- Open `#/feed?view=timeline`, `#/feed?view=articles` or `#/feed/a/<id>`.
- Choose `글쓰기` in the Feed header. On a wide window only `타임라인` has it.

## Driving it with verify.mjs

Preconditions: a healthy instance (`verify.mjs doctor`).

- **All steps.** `node .agents/skills/verify-lina-app/scripts/verify.mjs drive feed` prints one `ok` line for 1280 and one for 390.
- **Timeline.** Open `#/feed?view=timeline`: posts show, and one card links to `#/feed/a/studio`.
- **Articles.** Choose `아티클`: the list shows `지난번 이후`. At 1280 the oldest day is folded and opens when pressed.
- **Reader.** Open the first article: its title, one underlined passage and the saved memo show. The list stays beside it at 1280 only.
- **Memo.** Select the first paragraph, choose `메모`, type, go to Feed and come back: the typed text is still in the field. `취소` shows the earlier memo again; typing and `저장` shows the new one.
- **Compose.** Choose `글쓰기`: `게시` is disabled until there is text or a photo, and again above 500 characters. The count in the field turns red there and the text stays. Publish: the post is first in `타임라인`.

## Gotchas

- The fixture's times count back from the moment the page loads, so the day a given article falls on changes with the clock.
- `&feed=new` adds the `새 글` button.
- Memos, underlines and posts live in the page. A reload restores the fixture.

## Not goals

- Text formatting or links in a post.
- Sharing or saving an article from the reader.
- A length limit on memos.
