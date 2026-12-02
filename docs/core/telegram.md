# The Telegram test client

`lina-telegram` (`crates/lina-core/src/bin/lina-telegram.rs`) lets you try the core from a phone chat. It is kept
for development and is not a messaging gateway. It long-polls the test bot's `getUpdates`. It posts each text
message from the owner to `POST /api/lina/agents/{agent}/talk`, the route the app uses, so the message becomes one
turn of the conversation the app reads with `GET` on the same path. It sends each `assistant.completed` text of
that turn back to the chat, and the text of an `error` frame or of a refusal of the core too.

```
lina-telegram --core <url of /api/lina> --agent <agent> --owner <telegram user id> --receipts <file> [--bot-api <url>]
```

It reads `TELEGRAM_BOT_TOKEN` and `LINA_APP_TOKEN`. `--bot-api` defaults to `https://api.telegram.org`.

- An update from anyone but `--owner`, or one without text, is confirmed and runs no turn.
- Telegram counts its 4096 limit in UTF-16 code units. A longer answer is sent as several messages, in order,
  each cut between characters, with no text lost.
- The receipts file holds the id of each update taken in the last 24 hours, the time the Bot API keeps an
  unconfirmed update. An id is written there before its turn starts, so an update that Telegram delivers again, even
  after a restart of the client and the core, is not answered twice; a crash mid-turn loses that answer instead.
  When the file cannot be written, the client stops before it confirms the update, so Telegram delivers it again.
  A stored high-water mark would be unsafe, because Telegram may restart update ids at a random value after a week
  of silence.
- A call refused by flood control is made again after the `retry_after` Telegram gives.
- The bot token is part of every Bot API address, so an HTTP error is printed without its address.

Media, topics, inline pickers and approval buttons are not carried. Approval answers come through the app.
