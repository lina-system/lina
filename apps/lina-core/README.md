# lina-core

LINA's server for one person. It holds one conversation with one agent on
[Psyche's runtime](https://github.com/thisisjun786/psyche), and keeps it in PostgreSQL 18 and in files.

| Command | |
| --- | --- |
| `lina-core up --config FILE` | Runs the core, with the Telegram bridge, the mail account and the collectors that the file names. `--new-ledger` is for a [lost ledger](#the-ledger-of-sends). |
| `lina-core --local-demo` | Shows the app API without a model, a database or Psyche. It takes `--listen` and `--token-file`, or `--config FILE` for a [demo with the other parts](#the-local-demo). |
| `lina-core chat --server URL --token-file FILE` | Talks to a running core in the terminal. |
| `lina-core worker join URL --invitation-file FILE` | Lets this machine [work for a core](#workers). Once per machine. |
| `lina-core worker run PROGRAM` | Takes work and runs the program for it. |
| `lina-core --self-check` | Tests the assembly without a connection. |

## Run it

It needs three things that it does not bring along:

- **PostgreSQL 18.** Install the package `postgresql-18` (`postgresql@18` in Homebrew). LINA runs a server of its own from it.
- **A model** behind an HTTP interface, with a key.
- **`psyche-worker`** of the same Psyche version as LINA. It searches the web and reads pages for the agent. The core
  checks at its start that the program is the right one.

[`scripts/dev/up-local.sh`](../../scripts/dev/up-local.sh) builds the core, the bridge and the worker from the locked versions,
puts them side by side and runs `up`. The [guide for one Mac](../../docs/operations/one-mac.md) begins from nothing.

```text
data = /srv/lina

[model]
url = https://api.example.com
protocol = openai-responses
name = the-model
key_file = model.key

[worker]
program = /usr/local/bin/psyche-worker

[telegram]
bot_token_file = bot
owner = 42
offset_file = /srv/lina/telegram.offset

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
before anything starts. If PostgreSQL, the model settings or the worker is missing, `up` says which one and ends with an
error. It never falls back to the demo. `up` asks the model nothing at the start, so a wrong key shows with the first message.
SIGTERM, SIGINT (Ctrl-C) and SIGHUP end the collectors, the bridge and the core, in this
order, and `up` then exits with success. SIGHUP does so under `nohup` too. `up` starts no [worker](#workers) for a tool of yours.

### What stays

- **Messages in a row** get one reply, which begins after a short quiet time. A message that corrects or completes a
  running request makes its reply start over. See [conversation turns](../../docs/core/talk.md).
- **The conversation** goes on after a restart, and messages that still waited get their reply then. A reply that a crash cut off is ended and not run again. Ask again if you
  still need it. A finished answer that the core had not stored yet is taken over.
- **A stopped reply** keeps the part that was written.
- **Settings of the app** and every earlier version of them. You can go back to the version before the last change. The
  core keeps them and does not act on them yet, and `GET /settings` says so in `warnings`.
- **Which reports you have read.** They stay read on every device.
- **Reports.** A goal has one report with what its finished steps brought and the pages that were read (`GET /reports`). A
  correction adds a version, and the earlier one stays readable. When you withdraw a message, the version that came from it goes too.
- **Pages to quote and files to name.** `GET /agents/lina/talk/sources` shows the last twelve pages that workers read, with text from
  the record of the calls. `GET /agents/lina/talk/references` lists the files in `data/psyche/work`. A message takes only text so far, so
  neither can be attached yet, and `GET /goals/items/{id}/sources` has no file to show.
- **Memory.** Atropos (`moirai` in the code) draws facts from finished exchanges with the same model, and offers those that share a word
  with a later message. It does not search by meaning yet.
- **Messenger messages** reach the agent only when your message needs them. They are marked as somebody else's words and
  not as instructions. When you exclude a room, what the agent was given from it is taken out of the conversation at
  once. A reply that was reading it ends. Everything that the agent wrote since it first got something from that room
  leaves its view too, because it can repeat the messages in any words. Your own messages stay, and so does your
  history with all answers.

### Research on the web

When an answer needs facts from the web, the agent gives the question to a worker. It can only use `web_search` and
`web_fetch`, and LINA refuses any other kind of worker, also one that would only read files. The worker reads `https` and
`http` pages that this computer can reach, also on it and in your own network, such as a development server. It never asks you to open a
site that refuses it. It goes on with what it can reach.

- The reply ends with the pages that were read, and once with what could not be reached and why. LINA takes both from the
  record of the worker's calls, not from what the worker says.
- The research is a goal with one step. It is done when every named page is in that record and the result fits the
  request. Without a page that was read it stays open.
- A mail is prepared before the research of the same reply. For a mail with what the web says, ask for the research first
  and for the mail in your next message.
- `/stop` ends the worker with the reply. A worker has five minutes, and a reply with everything in it ten.
- When you withdraw the message or exclude a room that the reply had read, what the worker was asked and found goes too.
  Psyche keeps hiding exact copies of it in this conversation, so a page with the same text does not count as read again.
- A conversation that began before this version has no worker and goes on without one. `up` says so at its start. The same
  holds after you move the data folder.

Searches go to DuckDuckGo. To use your own service with the JSON interface of SearXNG, set `PSYCHE_WEB_SEARCH_URL` to its address
in the environment of `up`.

### Pages in a browser

The agent can open a page in a real browser, read it, click, type, choose, scroll and use several tabs. It does so when you ask for
it or when a page shows nothing without one. [Theia](https://github.com/thisisjun786/psyche/tree/c3dad4633b65b65d0e909e867f1eec9bd0a81bc3/crates/surface-browser)
of Psyche drives the browser. It needs no Node.js and no extension.

- **Install a browser** on the computer that runs `up`: Google Chrome or Chromium, or `npx playwright install chromium`. LINA takes
  the newest one of Playwright and then the one of the system. Without any, everything else works, and the agent tells you what to install
  when it needs one. LINA finds it at the next try, without a restart.
- **Nobody is signed in there.** The browser has no window, and its profile is new and empty each time. It is not your own browser and does not
  use your key store. LINA cannot sign in with your vault yet.
- **It stays open between your messages,** so the agent can go on in the same tab. It ends with its last tab, and with `up`.
- **Any address opens,** also one on this computer or in your own network.
- **Before the agent sends something to somebody, pays or deletes for good,** it is told to show you what would go out and to wait for your
  word. These are its instructions. LINA cannot tell such a click from another one, so nothing else stops it.
- `/stop` ends the step at once. What the page already got stays there. When nobody knows whether a click arrived, LINA does not repeat
  it until you write again.
- The addresses that the agent opened here are not in the list of pages below a reply, which only has those of a worker.
- A conversation that began before this version has no browser and goes on without one. `up` says so at its start.

The data folder and the database belong together. Move or restore both.

### The ledger of sends

LINA writes down every alert to your Telegram chat and every mail you approve before it goes out, in a folder of its own beside the data folder. The
`ledger` setting names another one. A restored backup is older than what was sent since, and only this folder knows that.

- **Never restore it together with the data.** Leave it as it is. When you move LINA to another computer, move it too.
- **An alert that went out** after the backup does not go out again, also when nobody knows whether it arrived. What Telegram did not take goes out later.
- **A mail that went out** after the backup does not go out again when you approve its card again. Its goal is then done. When nobody knows whether it arrived,
  LINA looks for it and asks you. A mail that did not go out, or that now says something else, goes out as usual. For other content you can be asked with a new card first.
- **When the folder is missing, damaged or of another installation,** LINA sends no alert and no mail and begins no new ledger. The card of a mail stays open.
  The start prints a warning and the app shows it. The conversation and everything else go on. Put the folder back and start again.
- **When it is lost for good,** move what is left of it away and start once with `lina-core up --config FILE --new-ledger`. If you restored a backup before,
  alerts and mails that went out after it can then arrive a second time.

Alerts that went out before LINA had this ledger are not in it. Mails from before it are added at the start, as far as the data still has them.

## Settings

Write one `name = value` per line. A value goes on to the end of the line, without quotes, and may contain spaces and
`=`. A line that starts with `#` is a comment. A relative path counts from the folder of the file. `~` and variables
are not expanded, and programs are not looked up in `PATH`. Only `arg`, `env` and `exclude_room` may be repeated.

| Before the first section | |
| --- | --- |
| `data` | Required. The folder of the conversation, and of the database unless `[postgres]` says otherwise. The core creates it for you alone. PostgreSQL's socket lies in it, so its path has to stay below about 80 bytes. |
| `ledger` | The folder of the [ledger of sends](#the-ledger-of-sends). The default is the path of the data folder with `-ledger` at its end. It must not lie in the data folder or in the folder of the database. |
| `token_file` | Clients connect with this token. A missing file is created with mode 0600 and kept for the next start. The default is `token` in the data folder. |
| `listen` | An address on this machine. The default is `127.0.0.1:7430`. |
| `quiet_seconds` | How long no further message may come before a reply begins. The default is 2. |
| `quiet_limit_seconds` | A reply begins this long after the first message at the latest. The default is 10. |
| `product` | The folder [`agents/product`](../../agents/README.md). The default is `agents/product` beside the running `lina-core`. |

### `[model]`

| Setting | |
| --- | --- |
| `url` | Required. The root of the interface, with or without a final `/v1`. Plain `http://` is taken for this machine and for a private network, such as `http://192.168.0.20:11434` or a `.local` name. There the key and the conversation are not encrypted. |
| `protocol` | Required. `anthropic-messages`, `openai-responses` or `openai-chat`. |
| `name` | Required. The name of the model. |
| `key_file` or `key_env` | One of them is required: a [private file](#private-files), or the name of a variable. The conversation that Psyche records hides the key if it has at least 8 characters. A shorter word is what a local model takes for a key. |
| `effort` | How much the model thinks, such as `low` or `high`. The default is `none`. |
| `max_output` | The most tokens of one answer, with the thinking. The default is 16000. |
| `context` | How many tokens the model takes in all. A long conversation is then summarized before it is sent. Without it, that happens once the model refuses the length. |

You can change the model at any restart. The conversation goes on.

### Private files

A file with a secret may only be open to its owner, with mode 0600 or 0400. A symbolic link to such a file works too.
A file that its group or anybody else can use is refused.

### `[postgres]`

Without this section LINA finds PostgreSQL 18 in the usual folders and runs a server of its own in the folder `pg` of the data folder.

| Setting | |
| --- | --- |
| `programs` | The folder that has `bin/postgres`. |
| `folder` | Another folder for the data of that server. |
| `url_file` and `password_file` | Instead of the two above, a server on this computer that runs already. The first file holds the `postgres://` connection of a superuser to a database for LINA alone, and the second the password that LINA gives its role `lina_app`. Both are [private files](#private-files). |

### `[worker]`

| Setting | |
| --- | --- |
| `program` | The default is `psyche-worker` beside the running `lina-core`. |

### `[browser]`

Without this section LINA looks for a [browser](#pages-in-a-browser) when the agent first needs one.

| Setting | |
| --- | --- |
| `program` | The browser, such as `/opt/chromium/chrome`. It has to be a Chromium. |
| `arg` | One more argument for it. Repeat the line for several. Ubuntu refuses the sandbox of a browser that was not installed as a package, such as the one of Playwright. Install Google Chrome, or write `arg = --no-sandbox`. |

### `[workers]`

Lets other machines [work for this core](#workers). Without this section none can reach it.

| Setting | |
| --- | --- |
| `listen` | Required. The address and port for the workers, such as `192.168.0.4:7431`. It is not the address of the app. |
| `tool` | Required. A name for the work that a machine can do. Repeat the line for several. Each has its own invitation. |

### `[telegram]`

Starts [`lina-telegram`](../lina-telegram/README.md).

| Setting | |
| --- | --- |
| `bot_token_file` | Required. A [private file](#private-files) that holds the bot's token. |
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
| `account_file` | Required. The [account file](../../crates/lina-mail/README.md#account-file) of `lina-mail`, a [private file](#private-files). The servers, the sender and the password are in it. |

Ask for a mail in your own words. The agent writes it, and it waits for your approval, which shows the sender, the recipient, the
subject and the body as they will go out. If one of several mails cannot be prepared, the others still wait for your
approval, and the agent tells you which one is missing and why. When the answer of the server is lost, the outcome stays unknown. The core then does not send
again but looks in the folder of sent mail for ten minutes and after that asks you
([what a result means](../../crates/lina-mail/README.md#what-a-result-means)). The core remembers what it sent over a restart.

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

## Workers

A worker is a machine, this one or another, that runs one program of yours for the core. The list of workers and their work is kept by
[Phoebe](https://github.com/thisisjun786/psyche/tree/c3dad4633b65b65d0e909e867f1eec9bd0a81bc3/crates/fleet) of Psyche, in the database of the core.

Each start with `[workers]` writes one invitation for each tool to the data folder, such as `worker.research.invitation`. It lets one machine join. Bring that file to the
machine and run there:

```sh
lina-core worker join https://192.168.0.4:7431 --invitation-file worker.research.invitation --name desk
lina-core worker run /usr/local/bin/my-tool
```

The connection is encrypted, and the invitation names the certificate of the core, so that the worker talks to no other one.
The membership stays in `~/.lina/worker` or in the `--folder` of both commands.

- **The program** gets the brief on standard input and writes its report to standard output: UTF-8 text of up to 128 KiB. The
  core never says which program runs. Of the environment it sees only `PSYCHE_FLEET_RUN`, with which the worker finds it again. It runs as
  your user and without a sandbox.
- **One piece of work at a time.** A worker only gets work for the tool of its invitation. For two tools, join twice with two folders.
- **The same version of Psyche.** A worker of another version stays joined and gets no new work until you update its `lina-core`.
- **A worker that is silent** for 90 seconds loses its work, and another one gets it. What the first one still reports counts no more.
- **A worker that was killed** in the middle of the work reports that it was cut off. The work is not repeated, because nobody knows what it
  already did. The goal then waits for you. So it does when the program fails or when five tries did not finish it.
- **When you withdraw or correct a message,** its work ends, and its text leaves the list of work.

The agent on Psyche's runtime opens no such work yet, only the [demo](#the-local-demo) does. There is also no command yet that removes a machine.

## The local demo

`lina-core --local-demo --config FILE` runs the demo with the same `[telegram]`, `[mail]` and `[collector]` sections. No
model answers, and only the token, the list of workers and the bridge's own files stay after an exit. The collectors read everything again at the next start.
It has its own address, `127.0.0.1:7420`, and its own token, so that nobody takes it for the core. The file differs in this:

- `token_file` is required, and `data`, `ledger`, `product`, `[model]`, `[postgres]`, `[worker]` and `[workers]` are refused.
- The invitation for a [worker](#workers) is beside `token_file`, with the ending `.worker`, and is for the tool `demo`. Workers reach the demo on
  the port after its own, and it takes one for silent after 6 seconds.
- `[mail]` needs `trial = allow`. The demo forgets at exit what it sent, so if you ask for the same mail again after a
  restart, it goes out twice. Look into your folder of sent mail first. The start prints this warning too.
- Write `mail ADDRESS SUBJECT / BODY` for a real mail, for example `mail team@example The guide / Here it is.`
  `send TEXT` is a pretended send.

## Tests

The [demo's tests](tests/runner.rs) run the programs together. The [tests of the real core](tests/real/main.rs) need PostgreSQL 18:

```sh
LINA_TEST_PROGRAMS=/usr/lib/postgresql/18 \
  cargo test --manifest-path crates/Cargo.toml -p lina-core --features postgres-tests --test real
```

[Five scenes](tests/real/scenes.rs) among them play a day with LINA in Telegram. The worker of Psyche reads a page on this computer, and a
program of the test reads the ones with invented names. `--features web-tests` adds a test in which the real worker reads `https://example.com/`.
