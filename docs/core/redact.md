# Redaction

`crates/lina-core/src/permissions/redact.rs` masks sensitive text before model requests (`«redacted-secret»` or `«redacted:<prefix>…»`):

- `file_content`: masks known token/key prefixes (`sk-`, `ghp_`), URL credentials, `Authorization`/API-key headers (`x-api-key`, `x-goog-api-key`, `api-key`, `apikey`, `x-api-token`, `x-auth-token`, `x-access-token`), Telegram bot tokens, `eyJ` JWTs, private key blocks (`KeyBlocks`), shell rc assignments (`API_KEY=…`), and secret-named JSON/quoted/form/colon fields (splitting `_`, `-`, `.`, camelCase on the last segment so `accessToken` masks while `token_count`, `password_policy`, `keyboard`, `tokenizer`, prose sentences, timestamps, phone numbers, paths, `$` refs, `***`, and already-masked values stay intact).
- `exact` / `Exact`: replaces exact bytes of held core secrets and nothing else.
