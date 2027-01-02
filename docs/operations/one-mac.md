# LINA 0.0.1 on one Mac

[Server operations](README.md) · [All settings](../../apps/lina-core/README.md#settings) · [What does not run yet](../development/not-running-yet.md)

One command builds LINA and runs it on your own Mac: the core, its Telegram bridge and its web worker. Everything stays
in one folder. For a Linux server, use [the other guide](install.md).

## Before the first start

1. Install [Rust](https://rustup.rs) and PostgreSQL 18. LINA runs a database server of its own from it, so do not start one:

   ```sh
   brew install postgresql@18
   ```

2. Get this repository, and make a folder beside it for your settings and data, with the key of your model in it:

   ```sh
   git clone https://github.com/lina-system/lina.git ~/lina-source
   mkdir -m 700 ~/lina
   (umask 077; pbpaste > ~/lina/model.key)   # after you copied the key
   ```

3. Write `~/lina/lina.conf`. Relative paths count from its folder. This is enough to begin:

   ```text
   data = data

   [model]
   url = https://api.example.com
   protocol = openai-responses
   name = the-model
   key_file = model.key
   ```

   `protocol` is `openai-responses`, `openai-chat` or `anthropic-messages`. Add the other parts when you want them:
   [Telegram](../../apps/lina-core/README.md#telegram), [mail](../../apps/lina-core/README.md#mail) and
   [messengers](../../apps/lina-core/README.md#collector-source).

## Run it

From `~/lina-source`:

```sh
scripts/dev/up-local.sh
```

The first build takes some minutes, and later starts only build what changed. It uses the exact version of `psyche-worker` that
LINA was made for, and puts it where the core looks. LINA is ready when it prints `lina-core is ready on http://127.0.0.1:7430`.
Ctrl-C ends it. Name another file as the only argument to use other settings, or `--build-only` to build without a start.

Without Telegram, talk to it from a second terminal:

```sh
crates/target/release/lina-core chat --server http://127.0.0.1:7430 --token-file ~/lina/data/token
```

## What to try

| Try | What should happen |
| --- | --- |
| Kill the core while it answers, and start it again | The broken reply is not written again by itself. Each message has at most one answer, and you can go on. |
| Tell it a fact, restart it, and ask for the fact later | It remembers. |
| Ask about a message from a connected messenger, then exclude the room | It answers from the message. After that, neither `/search` nor a reply shows it any more. |
| Ask for something that needs the web | A worker reads pages. The reply lists every page that was really read, and the goal shows `1/1`. If none was read, the reply says so and the goal stays open. |
| Ask it to open a page and fill in a form, with [Chrome or Chromium](../../apps/lina-core/README.md#pages-in-a-browser) installed | It works in a browser without a window, and asks before it sends something for you. |
| Ask for a mail and approve it | It goes out once, also if the core is killed right after. |

The worker of the web can only search and read pages. It reads what this Mac can reach, also a development server on it or a page
in your own network. It cannot reach your files or a shell.
Searches go to DuckDuckGo unless you name a [service of your own](../../apps/lina-core/README.md#research-on-the-web).

## What the tests do not cover

[Tests](../../apps/lina-core/tests/real/scenes.rs) play these scenes with the real programs and PostgreSQL. The model, Telegram
and the mail provider are played by the test. So nobody has checked these with this version yet:

- a paid model, and how well it decides when to look something up,
- a real Telegram bot,
- a real mail account,
- the permissions that macOS asks for before LINA Helper can read Messages.

Try each once with something harmless before you rely on it.
