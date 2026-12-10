# The Telegram test client

`lina-telegram` (`crates/lina-core/src/bin/lina-telegram.rs`) is a dev client bridging Telegram Bot `getUpdates` with `POST /api/lina/agents/{agent}/talk`.

```
lina-telegram --core <url of /api/lina> --agent <agent> --owner <telegram user id> --receipts <file> [--bot-api <url>]
```

Reads `TELEGRAM_BOT_TOKEN` and `LINA_APP_TOKEN`. Ignores non-owner or non-text updates, splits replies at `4096` UTF-16 code units on char boundaries, persists processed update ids in `--receipts` before running turns (preventing duplicate replay over Bot API's 24h window), honors `retry_after` on flood limits, and redacts bot token URLs from error logs.
