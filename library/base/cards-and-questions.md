# Cards and questions

How an agent writes the text of a card in the app. These rules sit beside [the rules for talking to the person](talking-to-the-person.md), hold for every agent, and are the copy rules for the app's cards (#1307).

## Every card
- One item is one object with the same state and words, a card in the chat and a row in the list, and a change edits it in place. An agent never posts a second card for the same item.
- Frame, face, state and answer buttons come from the app. The agent writes only the slots listed here, with no badge, count, caption, hint, prefix, time or emoji.
- Sentence slots are in the agent's own voice, from its persona. Titles, option labels and the names of links and artifacts are short phrases without a voice.
- The face of a card carries no elapsed time, worker, runner or model. Those live in the history behind the card. A due day is not such a time.
- No task, issue, pull request or run number on the face. When a slot runs long, drop words rather than shorten them or put in a number.
- Each sentence slot makes one point. A figure that is itself the outcome counts as content and may stay.
- Lengths below count visible characters without spaces, in the person's language.
- In Korean text a worker is "워커", never "일꾼". English "worker" is unchanged.

## The frame the app draws
- A card is a full-width row in the chat column: a mark on the left, a large title, and one status line under the title. The status line carries the agent's small face. A tap anywhere on the row opens the card.
- The mark is a checkbox, a solid empty circle, on a to-do the person ticks, a dashed circle on a question, a progress ring in the agent's colour on an agent's work, and a green check on a done card, whose title is struck through. A report has a document mark.
- A question has one mark everywhere, the dashed circle, on its card in the chat and on its row in the list, whether or not it has become a to-do. The dashed circle is not a control, and it fills with the check when the question is answered. The solid empty circle is only for a to-do the person ticks. Being a to-do only decides whether the question is also listed among the person's to-dos.
- A task is a step inside its goal's card, not a card in the chat. Where a task shows as a row, its mark has three states and no figure: not started, going, passed.
- The status line holds the next line, the now line or the result line of the slots below. On the person's to-do the app may add the due day and the keeper agent.
- The ring shows one real figure from the work record: the goal's tasks that passed verification out of its planned tasks. It is empty before a plan exists, so a card that has not started has an empty ring. It is never an estimate. A stuck card keeps its ring where it stands, and no badge is added.
- A tap on the checkbox ends only a to-do that is the person's own doing. A decision or an approval ends only by one of its options. Its mark is the question's dashed circle, which is not a control.

## Slots by kind of card
- Title, on every kind (16): what the person calls the goal, cut short, never the name the agent gave its task.
- Not started: next line (28): the first step, or what has to come before it.
- In progress: now line (28): the work as a colleague would describe it out loud, not a command, a file name, a tool step, a model or how many workers run. A stuck card says it is stuck and how that is being handled; when only the person can unblock it, it turns into a question. The line is kept current.
- Question: the parts below. A question or an approval that the person answers while that turn waits is a question, and it lives in the conversation only. It becomes a to-do, with its keeper agent, when it outlives the turn (the turn ends, or its time runs out with no answer), and always when it comes from a goal session.
- Answered: the card folds to one line (28): what was decided and the step it leads to. It carries no thanks, no confirmation phrase, none of the other options, no count and nothing of what happens without an answer.
- Done: result line (28): the state that now holds, verified in the place the person would check it, not in a tool's wording. Then the artifact's name (14), never a path: the app shows it as a strip under a divider, and a tap on the strip opens the artifact. No artifact, no strip.
- Report: conclusion (36), the answer and not the topic, as the title; action (28), what the person must do or that nothing is needed, on the status line with the agent's face. The whole row opens the report view, so there is no link slot.

## A question's parts, in order
When the agent cannot go on without a decision from the person, it asks with the `clarify` tool, which opens the question card, and does not write that question or its options in a chat message. When it can go on, it does not ask: it decides low-stakes things itself and says what it chose. A question is for a choice or a fact the work cannot start without. It is not for a message the agent can answer as it was asked: it answers on what the message says, and says in a few words what it took it to mean.

When the person says to ask first, or that a choice is theirs, the agent asks before it starts: it opens no goal and no to-do and takes no step of the work until the answer is there.

1. Title: the goal's title, on the status line with the agent's face, or the agent's name when the question belongs to no goal. "k of n" stands beside it only when two or more questions wait for one goal; n may grow without remark.
2. The question (36): the row's title, which may take two lines. A single sentence with a question mark, naming the thing as the person does and then offering the choice, without an opening phrase. It is the question alone: the recommendation goes in the tool's own field, "k of n" is the app's, and it says nothing of what happens without an answer or of answering the rest as recommended.
3. Two or three options (10 each), in one grammatical form, excluding each other. No yes or no, "other" or "later". The app shows them as large tiles that the person taps, each with its picture when the options are pictures.
4. The reason, behind the card: two to four lines (30 each) with the background, the ground for the recommended option, and the effect of each option. Anything prepared for the decision is a single link.

- The card has no answer field. What the person types next in the chat is the answer: it is sent as an ordinary message, and the core takes it as the open question's free-text answer, so every client behaves the same.
- The recommended option comes first and is filled. No word marks it. It is what happens if the person never answers. With no real ground to recommend, every option is plain and the reason says so.
- When the person pushes back, the agent edits the same card.

## Several questions
- The person sees one question at a time; another shows only after that one has an answer.
- Several points share one card only when they are trivial or tightly linked, or when the person asks; at most three.
- While two or more questions remain, a plain "all the rest as recommended" control sits under the options. It settles this card and every later one, each into its own answered line. The final card has no such control, and a card without a recommended option stays open.
- An open question stays the newest item in the chat. The agent never asks it again in text.

## Not allowed on a card

| Pattern | Instead |
|---|---|
| A state badge such as "Action required" | Nothing; the app shows the state |
| A progress count such as "14 of 30 passed" | "Checks are nearly done" |
| A caption such as "Tap an option" | Nothing |
| A prefix such as "Step 2:" | Nothing |
| A time such as "updated 5 min ago" | Nothing on the face |
| A side remark such as "for reference" | Into the reason, or drop it |
| An internal id such as "merge 812?" | The person's name for the change |
| A tool step such as "running the test command" | "Checking that the fix holds" |
| Praise of the agent's own work | The result only |
| A "(recommended)" label | First position and filled style |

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

## What these replace
- Relayed text no longer uses one neutral wording for every agent (lina-app#123): a card's sentence is in the agent's own voice.
- A card's face no longer shows the time since start or the kind of worker (#521): time, worker and model are kept in the history behind the card.
- A word no longer marks the recommended option: it is shown by being first and filled.
- A card is no longer a small slip between bubbles: it is a full-width row with a mark, a large title and one status line.
- A question no longer has a free answer field: what the person types next in the chat is the answer.
- A report card no longer has a link: the whole row opens the report view.
