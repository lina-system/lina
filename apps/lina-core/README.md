# lina-core

The core needs Psyche, which is [not connected yet](../../docs/development/not-running-yet.md). Until then
`lina-core` without arguments ends with an error. These commands work:

| Command | |
| --- | --- |
| `lina-core up --config FILE` | Runs the local demo with the Telegram bridge, the mail account and the collectors that the file names. |
| `lina-core --local-demo` | Runs the demo alone. |
| `lina-core chat --server URL --token-file FILE` | Talks to a running core in the terminal. |
| `lina-core --self-check` | Tests the assembly without a connection. |

## Run everything with one command

```text
listen = 127.0.0.1:7420
token_file = state/token

[telegram]
bot_token_file = state/bot
owner = 42
offset_file = state/telegram.offset

# Messages on this Mac, read through LINA Helper
[collector imessage/owner]
program = /Applications/LINA Helper.app/Contents/Helpers/lina-helperctl
arg = channel-plugin
exclude_room = family
```

```sh
lina-core up --config lina.conf
```

The core starts first, then the bridge, then the collectors. A mistake in the file is reported with its line
before anything starts. SIGTERM, SIGINT (Ctrl-C) and SIGHUP end the collectors, the bridge and the core, in this
order, and `up` then exits with success. SIGHUP does so under `nohup` too.

This is still the demo: no model answers, and approved messages go nowhere, except mails from
[your mail account](#mail). Only the tokens and the bridge's own
files stay after an exit. The collectors read everything again at the next start. `up` starts no
[node](../lina-node/README.md).

## Settings

Write one `name = value` per line. A value goes on to the end of the line, without quotes, and may contain spaces and
`=`. A line that starts with `#` is a comment. A relative path counts from the folder of the file. `~` and variables
are not expanded, and programs are not looked up in `PATH`. Only `arg`, `env` and `exclude_room` may be repeated.

| Before the first section | |
| --- | --- |
| `token_file` | Required. Clients connect with this token. A missing file is created with mode 0600 and kept for the next start. The token for a node is beside it, with the ending `.node`. |
| `listen` | An address on this machine. The default is `127.0.0.1:7420`. |

### `[telegram]`

Starts [`lina-telegram`](../lina-telegram/README.md).

| Setting | |
| --- | --- |
| `bot_token_file` | Required. A regular file with mode 0600 that holds the bot's token. |
| `owner` | Required. Your Telegram user id. |
| `offset_file` | Required. The bridge keeps its place here. The folder must exist. The one of `token_file` always does. |
| `program` | The default is `lina-telegram` beside the running `lina-core`. |
| `language`, `utc_offset`, `bot_api` | As the bridge's `--language`, `--utc-offset` and `--bot-api`. |

When the bridge ends, it starts again after 1 second. The pause doubles up to 30 seconds and is short again after a
run of 60 seconds. Every start of the bridge uses the token that `up` read at its own start. Restart `up` to
use a new token. Each end is one line on standard error, next to what the bridge itself wrote there. The bridge
also ends when the core is killed.

### `[mail]`

Connects one mail account, so that an approved mail really goes out. Without this section no mail does.

| Setting | |
| --- | --- |
| `account_file` | Required. The [account file](../../crates/lina-mail/README.md#account-file) of `lina-mail` with mode 0600. The servers, the sender and the password are in it. |
| `trial` | Required. Only `allow` is taken. Without it `up` does not start. |

**What the trial risks:** the demo forgets at exit what it sent. If you ask for the same mail again after a restart, it
goes out twice. Look into your folder of sent mail first. The start prints this warning too.

Write `mail ADDRESS SUBJECT / BODY` in the terminal or in Telegram, for example
`mail team@example The guide / Here it is.` It waits for your approval, which shows the sender, the recipient, the
subject and the body. A mail with something that LINA hides in every answer, such as a password or a token, is not
taken, because the approval could not show it. When the answer of the server is lost, the outcome stays unknown. The core then does not send
again but looks in the folder of sent mail for ten minutes and after that asks you
([what a result means](../../crates/lina-mail/README.md#what-a-result-means)). `send TEXT` stays a pretended send.

While a mail server does not answer such a lookup, the end of `up` can take up to a minute.

### `[collector SOURCE]`

Runs a [collector plugin](../../crates/lina-channels/README.md#collector-plugins) again and again. `SOURCE` names the
connected account, such as `example/owner`. Use one section per source.

| Setting | |
| --- | --- |
| `program` | Required. The plugin. |
| `arg` | One argument, passed on unchanged. Write a path in it in full. |
| `env` | The name of a variable that the plugin may see. It sees no others. |
| `every_seconds` | The pause between two passes. The default is 60. |
| `batch_seconds` | How long the plugin may take for one batch. The default is 90. |
| `pass_seconds` | How long a pass may take with all its batches. The default is 600. |
| `exclude_room` | The id of a room that is never read or shown. |

The numbers go from 1 to 86400. Exclusions from the file are set at each start. A room that you let in with `/allow` in
a chat is therefore excluded again at the next start, until you delete its line.

When `program` is named `lina-helperctl`, `up` asks once whether [LINA Helper](../../services/helper/macos/README.md#messages-plugin)
answers. If it does not, `up` prints a warning and keeps running. It never starts the helper: open the app yourself.

A plugin that runs when the core is killed with SIGKILL is not ended with it.

The [tests](tests/runner.rs) run the programs together.
