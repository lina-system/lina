# The chat window

> Architecture: [Client-core UX contract](../ARCHITECTURE.md#client-core-ux-contract)

Layout and rendering rules for an agent's chat in `lina-app`, at every window size. Card contents and controls are in
[cards.md](cards.md). The styles are in `app/src/chat.css`; `app/tests/chat-layout.spec.ts` checks the rules on the
drawn page.

## Column

- One message column, centred in the space between the sidebars, at most 760 px wide. When the right panel opens, the
  column centres again in the space that is left.
- The thread keeps a scrollbar gutter on both sides, so a drawn scrollbar does not move the column off centre.

## One left edge

- Everything an agent turn produces starts at the column's left edge: text, tables, code, tool steps, question cards
  (open and answered), task chips, approval cards (open and settled).
- On a wide window, the agent's face hangs in the gutter left of the column, and the name sits beside it on the first row.
- On a phone, the face and the name sit on a row above the turn, and the content below starts at the same x as the face.
- The name row is 28 px tall and holds the name and the time of the reply. The owner's messages show no time; the day
  label dates them.
- A turn that continues after a card does not repeat the face and the name.

## Widths

- Text, tables, code, question and approval cards, and the composer span the column.
- The tool-steps summary is as wide as its content, at the same left edge.
- Other cards keep their own width, at the same left edge.
- The owner's messages are bubbles on the right, at most 75% of the column.
- The pictures of an owner's message are 120 px squares (96 px on a phone), cropped to fill, in a row under its words at
  the right edge; its references are chips in a row under them. Both wrap inside the same 75%. A picture that is still
  loading, or that cannot be loaded, holds its square, so the thread does not move when it arrives.

## Spacing

Spacing has three steps, measured from box to box: 16 px when the speaker changes, 7 px between related blocks, 2 px
inside one answer.

| Between | Space |
| --- | --- |
| The owner's message and the agent's turn, a day label and a turn | 16 px |
| A turn and the card after it, two messages in a row from the same speaker | 7 px |
| The name row, the tool steps and the text of one answer | 2 px |
| Paragraphs inside a reply | 8 px |
| A table or code block and the text around it | 7 px, and 16 px between two of them |

What is read, the owner's message and the agent's reply, is 16 px at every width with 25.28 px lines and letters 0.32 px
closer (`--text-read`); code and tables keep their own spacing. From text edge to text edge that gives 34 px from a
question to the answerer's name, 9 px from a tool step to the answer and 10 to 11 px from an answer to the card after
it; the engines differ by under 1 px.

## Corners

| Radius | Used by |
| --- | --- |
| `--r-card` (20 px) | Cards in the chat and the composer |
| `--r-item` (16 px) | Item cards that keep their own width: goals, outputs and files |
| `--r-bubble` (14 px) | The owner's bubble |
| `--r-box` (12 px) | Tables and code |
| `--r-pill` | Chips and the buttons of a card |

## Composer

- The composer is one surface the column's width, floating 16 px above the bottom of the window (8 px above the bottom
  strip on a phone).
- A slim progress row runs across its top when an agent works on a goal: the goal's name and, once it has a plan, its
  verified tasks out of its planned ones (`13/42`). Never the goal's sentence. Below it, the text field and a 44 px send
  button share one row.
- A picture button, 44 px, stands at the left of the text row. Pictures the owner pastes, drops or picks show above the
  text row, inside the composer, as one row of 56 px previews with the references chosen with `@` after them as chips.
  The row scrolls sideways, so the composer grows by one row at most; the thread's end padding follows the composer's
  height. Every preview and chip has a remove button, a small mark with a 44 px touch area. A drop onto the composer
  outlines it in the accent colour.
- Typing `@` opens a list 8 px above the composer, as wide as it, with the files and the address that can be named: at
  most six rows of 44 px, scrolling inside. It is a solid surface, not glass, and it is drawn over the thread, over the
  docked approval card and over the button back to the latest (which hides while it is open), never over the composer.
  The chosen row is filled; the chip it adds goes to the attachments row and the `@word` leaves the text.
- A goal's card in the agent's chat has `인용`. Pressed, the next message from the same composer goes to that goal
  (`POST /goals/items/{id}/talk`), once; pressed again, it no longer does. Only an open goal's card in the thread has
  it: not a question or approval card, not the docked card, not a card in a list, the feed or a detail, and the goal's
  detail has no button for it. A message not answered is sent again under the same id, so the goal takes it once, and it keeps its line and its resend when the chat is left for another agent and opened again; the same words sent twice are two messages. A row right above the text field says `보낼 곳` and the goal's name, with a
  mark that takes it back. While it is set it takes the progress row's place, so the composer names one goal only;
  the progress row comes back once it is sent or taken back, and the panel button still opens the activity. Nothing else points the composer at a goal: not the progress row, not a new question, not
  the goal open in the panel, not a source quoted into the composer (that quote stays apart from the target). Sent, cleared, or on leaving the agent's chat, the composer writes to the agent again; a
  refused send brings the words and their goal back to an empty field and never sends them to the agent instead.
- The message stays in the thread as the owner's line, with the goal's name under it in small grey type. The name opens
  the goal. The goal's reply is read in the goal, not in the thread (lina#793).
- The thread scrolls under the composer. Nothing of the thread shows at its rounded corners or in the strip below it.
- The docked approval card with its kind label, the composer, and the button back to the latest are one floating layer.
  What scrolls under it fades out over its top edge (16 px), and the layer keeps 8 px of its own page above the docked
  label. No part of the layer overlaps another.

## Glass

- Only the composer and the docked approval card are glass. Nothing else in the app is.
- Each pane has a strong blur (24 px), a tint, a thin low-alpha rim and a highlight. Chromium also bends what passes
  behind the pane at its rounded edge (refraction). Safari and iPhone get the blur, the rim and the highlight.
- The thread shows through a pane only blurred and tinted. Around the panes, in the gaps between them, at their rounded
  corners and in the strip below the composer, the page stays: nothing of the thread shows there.
- The tint keeps words behind a pane at most 1.5:1 against it, also where a browser draws no blur, and under half of
  the contrast of the composer's progress row, its faintest own words. Text behind never competes with the pane's own.
- Reduced transparency and more contrast turn both panes into the solid surface: no blur, no rim, an opaque fill.
- `app/scripts/scroll-bench.mjs` measures what the glass costs while the thread scrolls under it (lina#669).

## Approval card

- The chat's newest approval still waiting on the owner docks above the composer: the same width and centre, 16 px
  above it, also when messages came after it. The thread scrolls under it. Another agent's approval never takes this
  chat's dock.
- Its two buttons split the card's width.
- Once answered, the approval is drawn settled in the turn where it was asked.

## Sending

- A sent message shows no delivery line. Nothing is drawn under it while it goes out except that it is a little fainter,
  and nothing after: a message that was sent looks the same as one from the history.
- Only a send nobody answered is marked. It stays in the thread where it was sent, with a short grey line, `보내지 못함`,
  and a text button, `다시 보내기`, under it at the right edge, 44 px tall. Nothing goes back into the field, which stays
  free for the next message. A refusal by the core is no such mark: it is the red line, and the words return to the field.
- Sending again posts the same message with the same id, so a message that had arrived is never posted twice, and the
  message shows once.
- A message the history already holds, found by the id the contract gives it, is no longer marked: the history's entry is
  the message, and the mark and the button go without a press. The thread never draws a message twice.
- A card a message started is drawn under that message, before the reply.

## Back to the latest

- When the owner has scrolled up, a round button returns to the newest message and counts what arrived meanwhile.
- It sits at the column's right edge, 8 px above the floating layer: above a docked approval card, else above the
  composer. It never overlaps the composer.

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

The code of these parts is in `app/src/kit/`; where it comes from is recorded in [../licenses.md](../licenses.md).

- **Tool steps.** The tools an agent used before a reply sit above that reply. The core keeps them in the conversation
  history (`tools` on a history message: step, input, done or failed, time), so a reopened chat draws them as the live
  turn did. They are plain lines of small text, 22 px each, with no box. One finished step is one row: mark, name, input,
  time. Several make a summary row (the first step's name,
  how many more, total time) that opens to one row per step. While a step runs, the row says what is going on, how many
  steps are done, and opens by itself.
- **What a search found.** A web search keeps up to three pages it found with its step, and a page read keeps the address
  a redirect took it to (lina#686). They stay with the step in the history, so they are there after a reload. Opened,
  the step shows one line per page under its input: the site and the title (`forum.restic.net · Retry a failed backup`), or the
  address when there is no title, behind a thin line on the left. A step that found pages opens even when it is the
  turn's only step. The pages are written by the web, not the owner: the core marks them untrusted and masks them like
  other tool output, the app draws them as plain text and never as links, and the model is not sent them.
- **Code.** A head row with the language and a copy button, then numbered lines. The numbers are not part of the text that
  is copied or selected.
- **Tables.** A header row, stripes, numbers aligned right, and sideways scrolling inside the table's own box.
- **Question chips.** The options of a question are round chips. The recommended option is filled and marked with a
  star.
- **Approval card.** What it is for in small words, the item in large words, who asks and where, then two buttons.
- **Kind label.** Where the core attaches one (`kind_label`, see [cards.md](cards.md#kind-label)), a small pill sits
  8 px above the reply or card it belongs to, at the same left edge, also above a docked approval card. A turn without
  one draws nothing in its place.

## Words

The UI text rule applies: data, short labels, real errors and the live status of what an agent is doing. No
explanatory lines, helper text or decorative badges.
