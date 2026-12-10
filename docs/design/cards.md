# Cards in the app

What the app draws around the text an agent writes on a card (lina#1307). What an agent writes in each slot is in
[the base text](../../library/base/cards-and-questions.md); this page holds the layout, which no agent writes and the
prompt does not carry (lina#1863).

## The frame

- A card is a full-width row in the chat column: a mark on the left, a large title, and one status line under the
  title. The status line carries the agent's small face. A tap anywhere on the row opens the card.
- The mark is a checkbox, a solid empty circle, on a to-do the person ticks, a dashed circle on a question, a progress
  ring in the agent's colour on an agent's work, and a green check on a done card, whose title is struck through. A
  report has a document mark.
- A question has one mark everywhere, the dashed circle, on its card in the chat and on its row in the list, whether or
  not it has become a to-do. The dashed circle is not a control, and it fills with the check when the question is
  answered. Being a to-do only decides whether the question is also listed among the person's to-dos.
- A task is a step inside its goal's card, not a card in the chat. Where a task shows as a row, its mark has three
  states and no figure: not started, going, passed.
- The status line holds the next line, the now line or the result line. On the person's to-do the app may add the due
  day and the keeper agent.
- The ring shows one real figure from the goals record: the goal's tasks that passed verification out of its planned
  tasks. It is empty before a plan exists, and never an estimate. A stuck card keeps its ring where it stands, and no
  badge is added.
- A tap on the checkbox ends only a to-do that is the person's own doing. A decision or an approval ends only by one of
  its options.
- A done card shows its artifact's name as a strip under a divider, and a tap on the strip opens the artifact.
- A report's title and state sit on the row, its state on the status line with the agent's face, and the whole row
  opens the report view.

## Questions

- A question's status line holds the goal's title with the agent's face, or the agent's name when the question belongs
  to no goal. "k of n" stands beside it only when two or more questions wait for one goal; n may grow without remark.
- The options are large tiles the person taps, each with its picture when the options are pictures. The recommended
  option comes first, in the filled style.
- The card has no answer field. What the person types next in the chat is sent as an ordinary message, and the core
  takes it as the open question's free-text answer, so every client behaves the same.
- The person sees one question at a time; another shows only after that one has an answer. An open question stays the
  newest item in the chat.
- While two or more questions remain, a plain "all the rest as recommended" control sits under the options. It settles
  this card and every later one, each into its own answered line. The final card has no such control, and a card
  without a recommended option stays open.

## Two examples

A question:
- Title: Old backups
- Question: Keep the old backups after the move?
- Options: Delete after a week (first, filled), Keep them all
- Reason: The move copies every backup. The old ones fill most of the disk. A week leaves time to check the copies.
- Answered: Deleting them after a week. The move starts tonight.

A done card:
- Title: Invoice import
- Result: The month's invoices are in the ledger.
- Artifact: Monthly ledger

## What this replaced

- Relayed text no longer uses one neutral wording for every agent (lina-app#123): a card's sentence is in the agent's
  own voice.
- A card's face no longer shows the time since start or the kind of worker (#521): time, worker and model are kept in
  the history behind the card.
- A word no longer marks the recommended option: it is shown by being first and filled.
- A card is no longer a small slip between bubbles: it is a full-width row with a mark, a large title and one status
  line.
- A question no longer has a free answer field: what the person types next in the chat is the answer.
- A report card no longer has a link: the whole row opens the report view.
- A report card's title is no longer a sentence and its status line no longer tells the person what to do: a short
  noun phrase and a state.
