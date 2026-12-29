# lina-telegram

Carries one Telegram bot's messages and approval buttons between its owner and the core.
The core keeps the ledger, the schedule, the approvals and the content. The replacement core
offers the bridge's routes only in its [local demo](../../docs/development/not-running-yet.md).

## Run

```sh
lina-telegram --bot-api http://127.0.0.1:8081 --bot-token-file <file> \
  --core http://127.0.0.1:<port>/api/lina --core-token-file <file> \
  --owner <Telegram user id> --offset-file <file> \
  --language ko --utc-offset +09:00
```

- Run one process per bot, each with its own offset file. Approval ids too long for a button are kept beside it in
  `<offset file>.approvals`. Buttons already sent need that file.
- The bridge has no TLS and refuses an address outside this machine. It cannot call `https://api.telegram.org`.
  Use the [local Bot API server](https://core.telegram.org/bots/api), which speaks
  plain HTTP, or a local proxy that adds TLS. Let either one listen only on `127.0.0.1`.
- Only the owner's private chat counts. Updates from anyone else are dropped.
- Approvals, notices, command answers and the core's own alerts, such as a failed reply or finished work, are in Korean
  ([list](src/words.rs)). `--language en` shows them in English.
  An approval longer than one message is first shown in English and changed to Korean before its buttons appear, unless
  the bridge restarts in between.
  What the agent, you or other people wrote is never translated, even when it equals the core's words.
- `--utc-offset` sets the time zone of the times in command answers. The default is `+09:00`, Korean time. It does not
  follow daylight saving time.
- `lina-telegram --self-check` tests the delivery rules without a connection.

## Commands

`/stop` stops the reply that is being written or waits its turn. `/goals` lists the active goals. The bridge asks the
core for both, as the terminal client does.

The core answers these itself, without the agent:

| Command | |
| --- | --- |
| `/rooms [TEXT]` | Lists the messenger rooms, or those with `TEXT` in the name. |
| `/search WORDS` | Finds messages with all of these words. |
| `/context N` | Shows what was written around number `N` of that search. |
| `/exclude N` | No longer reads or shows room `N` of `/rooms`. `/exclude source N` does it for the whole account. |
| `/excluded`, `/allow N` | Lists what is excluded, and takes number `N` back. |

The answer goes to Telegram once, without link previews, and is not kept in the conversation. If it gets lost, send the command again.

## Guarantees

- The offset moves on disk after the core confirms an update by returning its key. Until then the bridge asks again,
  and later updates wait behind it.
- The message that a `/stop` ends is kept in `<offset file>.stop` first, so a repeat never ends a newer reply.
- Both buttons of one approval version share a once key, so only the first press the core stores counts.
- The core reserves a send as `outcome_unknown` before handing it out. The bridge tries it once and reports
  `received`, `not_received` or `outcome_unknown`. The core may hand out only `not_received` again.
- The buttons go away only after the core says that the approval is closed. They stay when it is still open or the
  core does not answer.
- The bridge sends every message that the core hands out. Silence it with the notification settings of Telegram or your device.
- Receiving, sending, button answers and command answers each have a thread, so a hanging send delays neither messages nor buttons.

The [bridge module](src/bridge.rs) describes the core routes. The [tests](tests/bridge.rs) run the built program
against a local Bot API and core.
