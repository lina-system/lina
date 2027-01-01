# The chat window

> Documentation map: [Apps](../README.md#apps)

Layout and rendering rules for an agent's chat in `lina-app`, at every window size. Card contents and controls are in
[cards.md](cards.md). The styles are in `apps/web/src/chat.css`; `apps/web/tests/chat-layout.spec.ts` checks the rules on the
drawn page.

## Column

- One message column, centred in the space between the sidebars, at most 760 px wide and at least 32 px from the pane's
  edges (16 px on a phone). When the right panel opens, the column centres again in the space that is left.
- The thread keeps a scrollbar gutter on both sides, so a drawn scrollbar does not move the column off centre.

## One left edge

- Everything an agent turn produces starts at the column's left edge: text, tables, code, tool steps, question cards
  (open and answered), task chips, approval cards (open and settled).
- The agent's face stands at the start of the name row with the name beside it, and the content below starts at the
  same x as the face.
- Where a wide window's pane leaves 48 px beside a full column (a pane 856 px wide or more), the face hangs in the gutter
  left of the column and the name starts at the column's edge.
- The name row is 28 px tall and grows to 44 px for a phone reply button. The owner's messages show no time; the day
  label dates them.
- A turn that continues after a card does not repeat the face and the name.

## Opening a conversation

- An agent's chat or a goal's conversation opens with the copy this device keeps. The line above the field says
  `최신 내용을 가져오는 중` until the core has answered. Without the core the copy stays, and the line says that the latest
  content could not be read. In a narrow chat the line wraps inside the message box. When the core answers with a
  failure, the copy goes.
- The device keeps the newest 200 messages of each conversation, within one limit for all of them. A reply under way is
  not kept.
- Every kept conversation is dropped and read again each time the core is reached, and when a message changes it. So a
  forgotten message does not outlive the next contact. Forgetting the device and a refused token clear the conversations
  and the lists. A kept conversation belongs to the sign-in it was read under and is shown to nobody else.

## Widths

- Text, tables, code, every card and the composer span the column. A goal or a to-do is a card of its own ([cards.md](cards.md#card-layout)).
- The tool-steps summary is as wide as its content, at the same left edge. In the open list, a call with a recorded
  decision opens to one line: whether it was allowed or not run, and the rule or approval behind it. The app reads the
  decision only then.
- The owner's messages are bubbles on the right, at most 75% of the column.
- The pictures of an owner's message are 120 px squares (96 px on a phone), cropped to fill, in a row under its words at
  the right edge; its files and references are chips in a row under them. Both wrap inside the same 75%. A picture that is still
  loading, or that cannot be loaded, holds its square, so the thread does not move when it arrives.

## Spacing

Spacing has three steps, measured from box to box: 16 px when the speaker changes, 8 px between related blocks, 4 px
inside one answer.

| Between | Space |
| --- | --- |
| The owner's message and the agent's turn, a day label and a turn | 16 px |
| A turn and the card after it, two messages in a row from the same speaker | 8 px |
| The name row, the tool steps and the text of one answer | 4 px |
| Paragraphs inside a reply | 8 px |
| A table or code block and the text around it | 8 px, and 16 px between two of them |

The owner's message and the agent's reply use the [body size](web-app.md#app-adoption) with −0.01em letter spacing.
On desktop that is 15 px with 24 px lines. On a phone it is 16 px with 26 px lines. The composer's field follows
the same scale. Sender names use secondary text at weight 600. The time and reply action use the metadata size.
Code and tables keep their own spacing.

## Corners

| Radius | Used by |
| --- | --- |
| `--r-card` (20 px) | Question and approval cards in the chat, their buttons, and the composer |
| `--r-item` (14 px) | File cards, and the docked approval card on a wide window |
| `--r-bubble` (14 px) | The owner's bubble |
| `--r-box` (14 px) | Tables, code, the list `@` opens, report cards and an answered question's card |
| `--r-pill` | Chips |

## Composer

- The composer is one surface the column's width, under the thread. On a wide window it stands in the page: the thread
  ends 8 px above it and it keeps 22 px to the bottom of the window. It is solid there, the raised surface with a field
  edge that takes the accent colour while the field has the focus. On a phone it floats 8 px above the bottom strip and
  the thread scrolls under it (Glass, below).
- A slim row runs across its top, ruled off from the field. When an agent works on a goal it holds the goal's name in the
  accent colour and, once the goal has a plan, a small ring and its verified tasks out of its planned ones (`13/42`).
  Never the goal's sentence. In a goal's own thread the row says `보낼 곳` and the goal's name as a tag.
- Below it one row holds the tools, the text field and a 44 px send button, which keeps the accent fill. The tools stand
  at the left, 44 px each: the add file button, the quote of a saved source and, as an icon, `목표 지정`. The empty field
  says on one line whose it is: the agent in an agent's chat (`Pesk에게 메시지`), also while a goal is chosen above it,
  and the goal in a goal's thread (`릴리스 노트 정리에 메시지`). A composer 404 px wide or less gives the field a row
  of its own above the tools; a phone window 570 px tall or less keeps a composer with one tool on one row.
- Pictures the owner pastes, drops or picks show above that row, inside the composer, as one row of 56 px previews.
  After them, other files and the references chosen with `@` are chips with a thin edge. The row scrolls sideways, so the composer grows by
  one row at most. Every preview and chip has a remove button, a small mark with a 44 px touch area; a preview's sits on
  its corner. A drop onto the composer outlines it in the accent colour.
- Typing `@` opens a list 8 px above the composer, as wide as it, with the files and the address that can be named: at
  most six rows of 44 px, scrolling inside. It is a solid surface, and it is drawn over the thread, over the docked
  approval card and over the button back to the latest (which hides while it is open), never over the composer. The
  chosen row takes the soft tint; the chip it adds goes to the attachments row and the `@word` leaves the text.
- A goal's card in the agent's chat has `인용`. Pressed, the next message from the same composer goes to that goal
  (`POST /goals/items/{id}/talk`), once; pressed again, it no longer does. Only an open goal's card in the thread has
  it: not a question or approval card, not the docked card, not a card in a list, the feed or a detail, and the goal's
  detail has no button for it. A message not answered is sent again under the same id, so the goal takes it once, and it keeps its line and its resend when the chat is left for another agent and opened again; the same words sent twice are two messages. While a goal is the target its `인용` is filled and its card takes the flat tint. A row right above the text field says `보낼 곳` and the goal's name, with a
  mark that takes it back. While it is set it takes the progress row's place, so the composer names one goal only;
  the progress row comes back once it is sent or taken back, and the panel button still opens the activity. Nothing else points the composer at a goal: not the progress row, not a new question, not
  the goal open in the panel, not a source quoted into the composer (that quote stays apart from the target). Sent or cleared, or left with an empty field, the composer writes to the agent again. A draft
  left behind keeps its goal, and back in the chat nothing goes out until the goals were read again; if the goal has closed,
  the person chooses where the words go. A
  refused send brings the words and their goal back to an empty field and never sends them to the agent instead.
- A draft comes back as it was left, with its cursor or selection, its attachments and its saved page, after another agent,
  a goal, a report or a change of width. A saved page withdrawn meanwhile loses its preview and the question stays. Words for
  a question that closed meanwhile wait for a new choice, or stand on their own line when a newer draft is in the field.
  Drafts stay on the device they were written on.
- `답장` puts a row above the field with the author and the message, which leads back to it in the thread. A choice of goal,
  and its taking back, is said to a screen reader. Escape closes an open list of the composer before any panel. Taking
  back a goal, a saved page or a reply puts the focus in the field.
- The message stays in the thread as the owner's line, with the goal's name under it in small grey type. The name opens
  the goal. The goal's reply is read in the goal, not in the thread (lina#793).
- On a phone the thread scrolls under the composer. Nothing of the thread shows at its rounded corners or in the strip
  below it.
- On a phone the docked approval card with its kind label, the composer, and the button back to the latest are one
  floating layer. What scrolls under it fades out over its top edge (16 px), and the layer keeps 8 px of its own page
  above the docked label. No part of the layer overlaps another.

## Glass

- Only the composer and the docked approval card are glass, and only on a phone, where the thread scrolls under them. On
  a wide window both are solid, and nothing in the app is glass.
- Each pane has a strong blur (24 px), a tint, a thin low-alpha rim and a highlight. Chromium also bends what passes
  behind the pane at its rounded edge (refraction). Safari and iPhone get the blur, the rim and the highlight.
- The page backs the entire floating layer, including the gaps between panes and the strip below the composer.
  Messages scrolling underneath stay hidden even when the browser draws no blur.
- The tint keeps words behind a pane at most 1.5:1 against it, also where a browser draws no blur, and under half of
  the contrast of the composer's progress row, its faintest own words. Text behind never competes with the pane's own.
- Reduced transparency and more contrast turn both panes into the solid surface: no blur, no rim, an opaque fill.
- `apps/scripts/scroll-bench.mjs` measures what the glass costs while the thread scrolls under it (lina#669).

## Approval card

- The chat's newest approval still waiting on the owner docks above the composer: the same width and centre, 8 px above
  it on a wide window and 16 px on a phone, also when messages came after it. On a phone the thread scrolls under it.
  Another agent's approval never takes this chat's dock.
- On a wide window it is a flat panel with its words at the left and its two buttons at the right. In a pane that leaves
  it under 520 px, and on a phone, the two buttons split the card's width under the words.
- Once answered, the approval is drawn settled in the turn where it was asked, and so is a question. Both stand after
  the words with which the agent announced them, and before the person's next message.

## Sending

- A sent message shows no delivery line. Nothing is drawn under it while it goes out except that it is a little fainter,
  and nothing after: a message that was sent looks the same as one from the history.
- Only a send nobody answered is marked. It stays in the thread where it was sent, a touch fainter, with a short grey
  line, `보내지 못함`, and a small text button, `다시 보내기`, 4 px under it at the right edge, 44 px tall. Nothing goes back into the field, which stays
  free for the next message. A refusal by the core is no such mark: it is the red line, and the words return to the field.
- Sending again posts the same message with the same id, so a message that had arrived is never posted twice, and the
  message shows once.
- A message the history already holds, found by the id the contract gives it, is no longer marked: the history's entry is
  the message, and the mark and the button go without a press. The thread never draws a message twice.
- A card a message started is drawn under that message, before the reply.

## Back to the latest

- When the owner has scrolled up, a round button returns to the newest message and counts what arrived meanwhile.
- It is 44 px, the page colour with a thin edge, and sits at the column's right edge, 8 px above the controls: above a
  docked approval card, else above the composer. Its own row keeps it clear of the transcript and composer.

## What waits on the owner

- In an agent's chat one flat line at the top of the thread says how many items wait on the owner and names the first
  (`기다리는 것 4`). It has no box, only a rule under it. It stays at the top while the thread scrolls and opens to one
  line per item, each of which goes to that item's card.

## Right panel

The right panel shows the state of the open conversation's agent ([#1982](https://github.com/lina-system/lina/issues/1982)).
It is the bottom page of that agent's side panel; goals, reports and settings open on top of it.

### Opening and size

- The panel button at the right of the chat's header, or the agent's face and name in it, opens the panel. The close
  button, Escape and the browser's Back close it. Opening and closing keep the thread's place and the draft.
- The panel stands beside the chat, at the window's right edge. It starts 380 px wide (340 px in a window under 1440 px).
  Its left edge drags from 320 px up to the width that leaves the chat 360 px, and the width is kept on the device.
- Its header holds the agent's face and name and one close button. A page opened from the panel has Back, its title and
  Close.
- In a window that cannot hold both widths, and on a phone, the panel is a full page over the chat. A phone page enters
  from the right, and its header has Back in place of Close. The sections keep their order and take the page's width.

### What it shows

The agent's card comes first, then the sections in this order, each under a small heading.

| Part | Content |
| --- | --- |
| The agent's card | The face, the name and the role. Under them, what it does now: the running goal, which opens the goal. With several, the one that changed last. With none, the step of the turn that is going, else `쉬는 중`. Nothing stands there until the goals and the chat's history are read. |
| `오늘 World에서` | One line about the agent's day in World. |
| `요즘 우리` | One line about how things are lately with the owner, from work done together, in the agent's own voice. |
| `취향` | A few of the agent's tastes in one sentence. |
| `목표` | The agent's goals, running ones first, each with its state and time. |
| `기록과 설정` | `활동`, `반복 작업` with how many are on, watching or waiting and the next run, `실험 노트` with its counts, and `에이전트 설정`. |

`반복 작업` opens the agent's routines and watches in the same panel, grouped by kind: the name, the state, the next run, a
switch that pauses and resumes, and under it when it runs or what it watches, its last run and who created it. Pressing one
opens its facts, its controls and its run history.

- A section with no data is not drawn: no heading, no placeholder, no error. A read that fails, is refused on this device or
  is still going counts as no data. One that failed is made again with the next change that arrives. The goals and the
  records keep their own empty and failed lines.
- No screen, button or line here opens the agent's feelings, in words or as a number, gauge, step or name of a mood, and a
  hidden mood is never hinted at. Feelings show in what the agent does. `요즘 우리` is about the relationship and the work done
  together, not a view of the feelings. A time or a count that belongs to the work, such as a schedule, may be shown.
- A schedule is said in plain words (`평일 09:00`). One that has no plain words shows only its next run in the list; its own
  page keeps the schedule as written. A monitor says its measure, threshold and unit with `이상`, `이하`, `초과` or `미만`, and a
  follow-up its date and time.
- In `목표` a goal's ring takes its tile's ink, not the agent's colour ([cards](cards.md)): the agent's colour is hard to see on
  the tile in dark, and every goal here is the same agent's.
- The list, a routine's own page and the count on the first page read one record. A pause or resume changes that record, and
  every place shows it. Who created it is information and does not decide who may change it.
- The panel pauses and resumes a routine. It has no control that ends one. Only one that is on or paused has a switch.
- The tastes sentence is shown as the core sends it. The settings page has no tastes line; it keeps its
  relationship line.

### Read model

| Field | Source | Now |
| --- | --- | --- |
| Name, face and role | `GET /agents`: `name`, `color`, `specialty` | Shown |
| Doing now | `GET /goals/items`: the agent's goals with `state: running`, their `title`; with none, the agent's talk history: whether a turn is going | Shown |
| Day in World | None | Missing: a line about the agent's day, such as `world_day` on `GET /agents/{agent}` |
| Lately with the owner | None. `relationship` on `GET /agents/{agent}` is one of two fixed sentences that say whether shared history exists. It is not the agent's voice and says nothing about recent work. | Missing: a line the agent wrote, such as `lately` on `GET /agents/{agent}` |
| Tastes | `GET /agents/{agent}`: `taste_summary`, absent until a taste is adopted | Shown |
| Routines and watches | `GET /agents/{agent}/automations`: `kind`, `state`, `name`, `when`, `next_run`, `fires`; `POST .../{id}/pause` and `.../resume` | Shown |
| Notebook counts | `GET /agents/{agent}/notebook`: the number of entries, and of those with `verdict: open` | Shown |
| Who created a routine or watch | None. `volunteered` says that the agent offered a check, not who created it. | Missing: the creator, such as `created_by` on `Automation` |

- The app leaves out what is missing. It never fills a missing field with a guess or a fixed sentence.
- No payload the panel reads carries an agent-state number, step or mood name, under any field name, and none
  puts a feeling into words: the core leaves inner state out. A number in these payloads is about the work: a time, a count,
  a cost, an order or a value a monitor reads.
- A free sentence cannot be checked by its type. A new one is shown only when the core code that writes it keeps this rule.

## Goal thread

- A goal's thread uses the same column, spacing and composer. Its header holds the goal's title over one small line: the
  agent's face, the goal's state and when it started (`진행 중 · 2일 전 시작`; no face there on a phone). On a wide window a pencil renames the goal, and the menu beside it leads to the
  goal's progress and results and to its agent's ordinary chat; following either closes it. A phone keeps those two ways
  as icons in the header.
- The pencil or a press on the title turns the header into the goal's name field, beside the way back. A check saves and
  a cross cancels (`저장`, `취소`), as Enter and Escape do, and leaving the field saves a changed name. A refusal shows
  under the header.
- A goal opens on its page, with its conversation folded into one line above the field. Open, the conversation stands
  beside the page on a wide window and in its place on a phone. Sending from the page opens it.
- The page starts with one card of rows ruled apart, each opening its detail: how far the goal is (`진행 2/3`
  with its ring, or its state while no count exists) and what it does now, what waits on the owner in it, the follow-ups
  on it, its steps and its to-dos, and the goals linked to it. Its latest output, finish conditions and sources come
  after the card. A part with nothing in it is absent.
- An approval's row has a lock and reads `승인 필요`; a question's reads `답을 기다리는 질문`. A to-do the core
  takes no answer to, such as a wait for a connection, reads only `할 일`. In dark the ring takes the ink of
  the marks beside it, because the agents' colours are too faint on the dark tint.

## Rendering

- Streamed text appends at the end. Earlier blocks do not move or reflow.
- Cards appear at their final size.
- Messages already in the history do not play an arrival animation when a window opens. Only a message that arrives
  while the window is open fades in, in place.
- The view follows new messages only while the owner is at the bottom. While a reply grows, it follows smoothly and lets
  go as soon as the owner scrolls up. Opening a chat, sending, and the button back to the latest move at once.
- On a phone, a push into a chat or a pop back moves the whole screen sideways only. Reduced motion skips the
  transition.

## Parts

The code of these parts is in `apps/web/src/kit/`; where it comes from is recorded in [../licenses.md](../licenses.md).

- **Tool steps.** The tools an agent used before a reply sit above that reply. The core keeps them in the conversation
  history (`tools` on a history message: step, input, done or failed, time), so a reopened chat draws them as the live
  turn did. They are plain lines of small text, 22 px each, with no box; on a phone a step that opens is 44 px. One
  finished step is one row: mark, name and input, time. The row never wraps: a long input is cut, and the time stays beside it. The marks are grey glyphs with
  no colour of their own, so a failed step says `실패` before its time. Several make a summary row (the first step's
  name, how many more, total time) that opens to one row per step. While a step runs, the row says what is going on,
  how many steps are done, and opens by itself.
- **What is not a step.** The agent's own note on the kind of task (`kind`) is no work and draws no row, live or later.
  A `remember` says `기억함`, and `기억하는 중` while it runs or when it failed. The core refuses a line close to one it
  keeps and asks for the call again, so a refused try is not drawn once a later call of the turn kept the same line.
- **What a search found.** A web search keeps up to three pages it found with its step, and a page read keeps the address
  a redirect took it to (lina#686). They stay with the step in the history, so they are there after a reload. Opened,
  the step shows one line per page under its input: the site and the title (`forum.restic.net · Retry a failed backup`), or the
  address when there is no title, behind a thin line on the left. A step that found pages opens even when it is the
  turn's only step. The pages are written by the web, not the owner: the core marks them untrusted and masks them like
  other tool output, the app draws them as plain text and never as links, and the model is not sent them.
- **Code.** A tinted head row with the language and a `코드 복사` button, then numbered lines. The numbers are not part of
  the text that is copied or selected.
- **Tables.** A tinted header row, lines between the cells, stripes, numbers aligned right, and sideways scrolling inside
  the table's own box.
- **Question chips.** The options of a question are round chips, 36 px tall and 44 px on a phone. The recommended option
  is filled and marked `추천`, and the reason stands under the chips. Pressing a chip answers at once.
- **Approval card.** What it is for in small words, the item under it, who asks and where, then two buttons, approving
  first.
- **Kind label.** Where the core attaches one (`kind_label`, see [cards.md](cards.md#kind-label)), a small flat pill, a
  tint with no edge, sits 8 px above the reply or card it belongs to, at the same left edge. A docked approval keeps
  the label inside its card, with the same 4 px gap as its other lines. A turn without
  one draws nothing in its place.

## Words

The UI text rule applies: data, short labels, real errors and the live status of what an agent is doing. No
explanatory lines, helper text or decorative badges.
