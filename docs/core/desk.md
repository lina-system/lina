# Desk

Owner-device-gated file access over the user's `brain` repository (`draft` and `final` views) plus `LINA_HOME/desk/inbox`. Non-owner devices receive `403`.

## Endpoints

- `GET /desk/tree` — directory listing (`draft` or `final`).
- `GET /desk/file` — read text/binary files up to `8 MiB`.
- `GET /desk/large-file` — streamed media/blob reads up to `64 MiB` (range-capable; capped at `5 GiB` workspace limit).
- `GET /desk/history` — commit history for a path.
- `GET /desk/diff` — commit or working-tree diff.
- `POST /desk/restore` — restore a historical file revision.
- `GET /desk/lookup` — path/slug resolution across `draft`/`final`.
- `POST /desk/accept` — promote/accept `draft` changes or inbox uploads into `brain`.
- `GET /desk/search` — content and filename search across `brain`.

Uploads and incoming artifacts land in `LINA_HOME/desk/inbox` before acceptance.
