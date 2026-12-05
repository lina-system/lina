# Redaction

`file_content` in `crates/lina-core/src/redact.rs` masks text before the model sees it. A mask is
`«redacted-secret»`, or `«redacted:<prefix>…»` when a known token prefix matched. The mask holds no
character of the secret.

`file_content` masks:

- A known token or key prefix, such as `sk-` or `ghp_`.
- A credential in a URL.
- An `Authorization` header, and an API-key header. The names are `x-api-key`, `x-goog-api-key`,
  `api-key`, `apikey`, `x-api-token`, `x-auth-token` and `x-access-token`.
- A Telegram bot token after its numeric id.
- A JWT that starts with `eyJ`.
- A private key block, while the file is read (`KeyBlocks`).
- On a secret file, such as a shell rc, a secret-named assignment at the start of a line
  (`API_KEY=…`, `export PASSWORD=…`). Any `_` part of that name counts, so `KEYBOARD` does not.
- A secret-named field in every text:
  - JSON, `"password": "…"` and `'api_key': '…'`
  - a quoted value, `password="…"` or `token='…'`
  - a form of two or more pairs joined by `&`, `a=1&password=…`, also after a newline or a `12|` gutter. An empty value still counts. An escaped `&` or quote stays inside one shell assignment
  - one value after a colon, `password: …`. A trailing space or a carriage return stays

The field's last part is the secret word. Parts split on `_`, `-`, `.` and a camelCase boundary, so
`accessToken` counts and `token_count`, `password_policy`, `keyboard` and `tokenizer` do not.

These stay as written:

- A sentence about a password. More words after the colon stay
  (`Remember the password: never write it down`).
- A field named `token_count`.
- A time after a colon (`at: 09:15`, `password: 09:15`).
- A phone number.
- A path or a `$` reference. A password name still masks a path.
- An empty value, `***`, and a value that is already a mask.

`exact` and `Exact` mask the exact bytes of a secret the core holds. They replace those bytes and
nothing else.
