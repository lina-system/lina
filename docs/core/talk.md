# Conversation turns in the new core

> Documentation map: [Core](../README.md#core)

This page is about the replacement core in `crates/`. Psyche's [conversation page](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md)
describes the original one. The routes are in [`contracts/openapi/talk.yaml`](../../contracts/openapi/talk.yaml), the code in
`crates/lina-api/src/engine/turns.rs` and `waiting.rs`.

One conversation makes one reply at a time. Each message is stored and shown as soon as it comes, before anything is decided about it.

## Messages that belong together

A reply begins once no further message has come for the quiet time. It answers every message that came until then, in
their order. The first of them opens the turn. The others show its id in `steered_into`, and their streams end with the
delivery `steered` once that reply begins.

| Setting of `lina-core up` | `lina_api::Config` | Default | |
| --- | --- | --- | --- |
| `quiet_seconds` | `quiet` | 2 | How long no further message may come. Each new one starts the time again. |
| `quiet_limit_seconds` | `quiet_limit` | 10 | The reply begins this long after the first message at the latest. |

A message with `after_this: true` always opens a turn of its own. Messages that came through two Telegram bots are not
put together, because a reply goes to one bot.

## A message during a reply

The model is asked beside the reply whether the message is about the same request.

- **It is.** The running reply stops at once, and one reply begins again with all messages. What the stopped one had
  written does not count. The model is told to look at what it had already done before it does it again. If something
  of the stopped reply may still run, nothing begins again and the turn fails with `outcome_unknown`.
- **It is not,** or the question got no answer. The message waits for a reply of its own, and the running one goes on.

The question is about each message by itself, also when it waits together with others, and again after an edit. Only
messages that came after the one being answered are asked about.

The stream of a reply that began again sends no more pieces. Its `assistant.completed` has the whole answer.

A correction through `/correct` replaces the latest message only. The other messages of the same reply still hold, so the new reply answers them too.

## Editing a message that waits

`edit/hold` keeps the reply back until `edit/save` or `edit/cancel` with the same `edit_id`. Only a message that no
reply has had yet can be held. Later messages do not wait for a held one, because a client that is gone may never release it. Each of the three can
be repeated without another effect.

## Stop, restart and withdrawal

- A stop that names a message ends the reply that answers it and everything that waits behind it. Without a message it ends everything.
- After a restart, messages whose reply had not begun get it then, with their edits and holds. A reply that had begun is
  taken over if it was complete, and otherwise ended and not run again. One that had begun again, or was about to, is
  always ended, because nobody can tell its runs apart. A message that had joined it and that no reply has had yet gets
  a reply of its own.
- Withdrawing a message also withdraws the replies that answered it, because they can repeat it, also when the core was
  off. The message that opened such a turn goes with its reply. If no reply has had the message yet, the others that
  wait with it still get theirs.

## What is missing

An unrelated message waits. It does not run alongside the reply yet. A correction to work that has already ended does not become work of its own
([#1819](https://github.com/lina-system/lina/issues/1819)).
