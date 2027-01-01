# Cards in the app

> Documentation map: [Apps](../README.md#apps)

Visual layout and interaction rules for cards rendered by `lina-app`. The [card instructions](../../agents/prompts/base/cards-and-questions.md) define what agents write into each card slot.

## Card layout

- A goal's or a to-do's card is a raised card across the chat column: a leading mark, a title and one small status line. Tapping the title opens the card detail view.
- **An owner to-do in a chat has two forms.** Directly under its agent's words it belongs to them: an outline on the page with no background or shadow. Elsewhere, or when it carries what an agent prepared, it stands on its own raised card with those details. On a wide window its goal follows its title on a small tint, and its due day, counted in days within a week until it is done and then its date, and the face of the agent assigned to it stand at the end of the row.
- **Marks:**
  - Owner to-do: solid empty square with rounded corners (checkbox).
  - Question or approval: no mark in the chat. It is a bordered card of its own that spans the column. A question starts with a small line above its title, behind a question icon (its kind, the agent and the goal; a judgement's kind is `판단`, in orange); an approval's title is the action. Answered, a question folds in place to its title, its reason and the answer on the last line, behind a small check. In the to-do list a question's mark is a dashed circle with a question mark, and an approval's is a lock.
  - Active goal: progress ring in the agent's color ([its tile's ink](chat.md#what-it-shows) in the agent panel) showing verified tasks over planned tasks from `goals.items` (empty before a plan exists, never an estimate; stuck goals hold their current ring without adding a badge). On a wide window a goal with no count shows the goal icon on a tile.
  - Question with no options, in a wide thread: a question icon.
  - Completed card: green check with a struck-through title.
  - Report: document mark; the whole card opens the report view.
- Tasks render as rows inside their goal's detail (not separate chat cards), each behind a mark of its state, with no numeric estimate: not started, running, passed.
- A goal's detail has five tabs under its head: progress (the plan, the due date, the keeper, why and the history), evidence, workers, questions and approvals, and results. One shows at a time, and a tab with nothing in it reads `없음`. The workers tab lists each task's latest run with its agent, its time and its state.
- The progress tab shows a goal's expected line under why. The detail of a done goal is also its [finish report](../core/goals.md#held-judgements-and-linked-goals): the result beside the expected line; under evidence the tasks the core proved apart from those the goal's agent accepted, each with its done condition and its files; and under questions and approvals the decisions with who made each. A decision on a question the person has not been shown stays closed there. In the chat the goal keeps its card's one status line.
- The status line shows the `next`, `now`, or `result` line; owner to-dos may also show the due day and keeper agent.
- A completed card shows its artifact under it as a file card: a folder mark, the name and a chevron. Tapping it opens the artifact.
- A monitor's card shows the monitor's name over the core's line, whole, because the observed value stands inside that line. The whole card is one raised button behind a tinted square with the activity mark, with a chevron at its end. It opens the monitor in the sidebar, above the agent's recurring work.

## Questions and approvals

- **Single active question.** A chat shows at most one open question card at a time; the next question appears only after the current one ends, and its wait starts then. An open question stays the newest item in the chat.
- **Kind line.** Above the title: the word for a question, the agent's name, then the goal's title when the question has one. `"k of n"` appears beside it when two or more questions wait for the same goal.
- **Reason line.** Under its options a question shows its reason as secondary text that wraps in full, the same words as its entry in the to-do list. Once answered it keeps the reason, under its title. A question without a reason in words has no such line, and an approval never has one.
- **Options.** Render choices as round buttons, each under its image when one is supplied. Put a supported recommendation first on an ordinary question, in the filled style and marked `추천`. A judgement preselects nothing: every option is plain, and the reason gives the premise and the cost of getting it wrong. The [recommendation policy](../core/goals.md#outgoing-notifications-and-pacing) also excludes approvals, identity checks, handoffs, and checks of an uncertain send. The current notification writer and validator do not enforce all four cases.
- **An approval in words.** The core turns an approval into words in one place (`core/src/permissions/words.rs`,
  lina#323): what is done (`비밀 정보 공유`), what it is done to (the item's own title, else the command), and what the owner
  judges by (the vault, the addresses, how long a link lasts, the host). It sends them in the approval record (`approval.words`) and
  with an approval in the chat's history. The list of what waits on the owner, the item detail, the glasses and the push
  all show the same line (`words.text`); the chat's card lays the same parts out as title, line and status. No client
  keeps a table of rule codes. Use the masked target list for a page history request, even when it has a short title.
  Include the scope and the checks the core repeats before execution.
- **Deadline to answer.** When the core supplies `approval.data.valid_until` in Unix seconds, the open card shows the
  remaining time. At the deadline the app disables approval and the core refuses an approval from any view with HTTP 409.
  A request without this field has no countdown. A shared link's `expires_in` governs the link.
- **Answers this device can give.** `todo.accepts` lists the options the core takes from the device that asks and, when it
  takes none, the reason as a code (lina#1770). The answer route enforces the same rule, and so does reopening a
  card, but a question that names an act is reopened only from an owner device. No client works it out from the kind of
  card. An ordinary question is accepted from every device. An approval
  without options is accepted from none. `todo.reopen` says in the same way whether this device may open an answered
  to-do again, by the rule of the reopen route.
  An answer that is not accepted stays in its place, dimmed, and does nothing when pressed. It stays in the tab order,
  and its description gives a screen reader the reason. The screen shows no sentence about it. The glasses show the
  question as text and offer no answer.
- **Push design.** Use the approval line as the title for an approval and the question as the title for a question. Only an ordinary question with a recommendation shows it below the title (`추천 · 90일`).
- **Uncertain delivery.** The current [outcome question](../core/goals.md#outward-acts-goalsacts) offers `it was done` and `do it again` with neither recommended. [Issue 177](https://github.com/lina-system/lina/issues/177) calls for actions that establish what happened. A retry request alone does not establish delivery or authorize another send.
- **Deterministic completion rules:**
  - Owner to-dos complete by tapping the checkbox, or by a numbered chat reply from an authenticated owner client whose number points into a list sent to the owner. An ordinary message or an evidence line can update the context without checking off the item.
  - Clarification questions (`clarify`) complete by tapping an option tile, by a chat message sent as a reply to the card, or by a message whose whole text is a label or number unique to that card among open cards (a card with options has no inline text field). A question without options has a field of its own on its card, in the opened to-do row and on its detail, so it can be answered wherever it is read (lina#2926). Any other chat message ends the question's wait, unless the question is on hold: it goes ahead on its recommendation, and the agent reads the message knowing that.
  - Approval-floor cards complete **only** via an explicit approve or reject tap on the card itself; ordinary chat messages never count as approval. While [the passkey check](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md#the-passkey-check-on-approvals) is on, an approve also needs a passkey.
- **One approval, one call.** When the person taps **Approve**, the core saves the answer, the conversation, a digest of the tool name and arguments, and the card summary together. The approval survives a restart and expires 24 hours after the answer. The core checks the current rules on every retry. The approval covers only the same call and summary in that conversation.
  The core records the retry and spends the approval in one transaction before execution. A later turn can reuse the ID of the matching approval card. The core keeps the card and records the retry separately. If the ID belongs to an executed call or the transaction fails, the retry stays blocked and the approval remains available. Once the transaction commits, another attempt needs a new approval even if the core stops before the call finishes.
- **A yes to a question about an act.** A clarification question may name the act it asks about (`act`: a terminal command, or a tool and its target) and the choice that says yes (`yes`). That choice, tapped or typed as a chat reply, grants the act once in that conversation, as an approval card's approve does, so the act runs without a second card. Only a yes from an owner device grants it. From any other client, a message in Telegram included, the answer counts, and the act asks on its own card. Reopening the question takes back a yes whose act has not run yet, and needs an owner device too. Another answer from an owner device to a later question about the same act takes it back as well. A different command or target follows the rules as before. An act on the [approval floor](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/core/src/permissions/floor.rs) never takes this grant, apart from the three codes named below the table: it asks on its own card right before it runs. While the passkey check is on, no act takes it.

  | Ground | Card codes |
  | --- | --- |
  | Direct billed spending | `payment` (a run's checkout), `spend_budget`, `spend_standing` (a monthly allowance for a service), `spend_limits` (the daily and monthly caps), `spend_call` (one paid call), `spend_review` (a goal that paused on its cost) |
  | Delivery to other people or public channels | `mail_send`, `secret_upload`, `secret_share`, `data_send` (content of this machine sent to an address: a file, or what the shell puts in the data), `package_publish` (`npm publish` and its kind, `cargo publish`, `twine upload`, `gem push`, `docker push`), `remote_copy` (`scp` or `rsync` to another machine), `message_send`, `post_publish`, `comment_post`, `order_place`, `mcp_write` (a tool of an MCP server that is not marked read-only) |
  | Acts a backup cannot undo | `git_force_push`, `git_remote_delete`, `repo_delete`, `cloud_delete` (`aws`, `gcloud`, `gsutil`, `az` or `doctl` deleting), `secret_delete`, `sql_drop`, `sql_truncate`, `sql_delete`, `format_filesystem`, `block_device`, `unkept` (a command the core can keep no copy for), `write_unkept` (the same for a file tool's write), `git_config_write`, `delete_for_good` |

  Every approval card names a code. A code off this table is `mcp_connect` or `goal_resume` (resuming a goal the person stopped), which stay as reserved cases, or one of the cards a later part of [issue 607](https://github.com/lina-system/lina/issues/607) removes (`PENDING` in `floor.rs`). Until a later part of that issue, a yes to a question still grants the act of three codes in the table, unless the passkey check is on: `mcp_write`, `git_config_write` and `write_unkept`.
- **Bulk recommendation.** While two or more ordinary questions eligible for the shortcut have recommendations, an `"all the rest as recommended"` control appears under the options and settles each eligible question into its own answered line. A judgement and a question on hold are the exceptions: the control on another card never settles either, and a judgement's card never offers it. Approvals and cards without a recommendation also stay open.
- **Nobody answers.** For an ordinary question with a recommendation, the default can take effect without an answer in a chat after five minutes (`LINA_QUESTION_WAIT_SECS`) or on the next unrelated message, whichever comes first. The timer starts when the card appears. A goal session proceeds at once. A default records no choice by the user. An explicit hold on the work is separate from this timer and stays in effect. The card then stays a question: under its title a short label says what was taken and that it was by default (`기본값 · 아침`), and its options stay tappable, the recommended one filled (lina#709). The to-do read says so in `todo.went_ahead`. A goal's question that went ahead is not counted among what waits on the person and is not pushed (lina#787); its card in the chat, and the question on the glasses, stay answerable. A different option tapped later is taken as a correction, and the card then folds to the person's choice. Judgements, approval-floor cards, account matching, and [held decisions without a default](../core/goals.md#held-judgements-and-linked-goals) wait for the person. The rule table is in [docs/core/goals.md](../core/goals.md#questions-nobody-answers).
- **On hold.** The person can put an ordinary question on hold and lift the hold again (`POST /goals/items/{id}/hold`, owner device; `todo.on_hold` in the to-do read). While it is on hold the question never goes ahead on its recommendation: not on a later message, not after five minutes and not after a restart. Only an answer, lifting the hold, or asking it as a judgement, which waits for the person anyway, ends it. If the person stops the turn that asked, the question is withdrawn, also when it is on hold. An answer is a tap on the card, a reply to it, or the asking agent recording what the person's own words of that turn decided. A label or number typed in the chat counts for the other open cards alone. The chat can show the next question meanwhile. `"all the rest as recommended"` on another card leaves it open. No app has a control for it yet. A chat message can set one too, when the whole message is one of a few fixed phrases such as "I'll decide later" or "나중에 정할게" and it replies to the card, or the question is the only `clarify` card open in the chat and no approval card is open beside it. A longer message, "hold on", a message with a file or a forwarded text, or a reply to any other message sets none, and the question goes ahead as before. The same decision asked for another task or goal while a card for it is on hold opens on hold too, and that new card notifies the person once, like any new card. Each card has its own hold: after one is lifted, the others stay on hold and keep waiting on the person, and an answer on any of the cards ends them all. Words the asking agent records end that one card only. The phrases are `HOLDS` in `core/src/talk/questions.rs`. Approvals and judgements need no hold, because they never go ahead by default.

In the [proposed opportunity workflow](../core/goals.md#preparing-an-opportunity), the comparison is optional. Displaying it creates no question, personal checkbox, or approval.

## Kind label

The core attaches the composed kind label only where the agent commits. The client shows it as received, except on a reply whose turn made no call but the agent's note of the kind: nothing was done, so it draws no label.

- **Place.** At the agent's left edge, directly above the reply, goal card or approval-floor card it belongs to. A docked approval keeps the label inside its surface, aligned with the text.
- **Shape.** A small flat pill on one line: the action phrase in short secondary text on a tint, with no border. It looks the same for every label, with no icon or color of its own.
- **No picker.** The label is display only. Nothing on it opens a menu or changes the selection.
- **Turns with a label:**
  - "Fix the login bounce": the agent starts work, and `Work on code` sits above its reply.
  - "Move the old backups to the NAS": the agent opens a goal, and `Proceed with operations` sits above the goal card.
  - "Send the draft to the landlord": the agent shows an approval-floor card, and `Proceed with a draft` sits above the card.
  - "Tidy up the downloads": the agent reads it one way and states that reading in one line, and `Organize` sits above its reply.
- **Turns without a label:** a plain answer ("What time is the build?"), an explanation, a catch-up, or a discussion.
- **Phrases.** The methods, targets, and label pieces are in [Psyche's workflow index](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/workflows/index.yaml). The rules the core applies are in [kinds.md](../core/kinds.md).

## Examples

Question card:
- Title: Old backups
- Question: Keep the old backups after the move?
- Options: `Delete after a week` (first, filled), `Keep them all`
- Reason: The move copies every backup. The old ones fill most of the disk. A week leaves time to check the copies.
- Answered: Deleting them after a week. The move starts tonight.

Completed card:
- Title: Invoice import
- Result: The month's invoices are in the ledger.
- Artifact: Monthly ledger
