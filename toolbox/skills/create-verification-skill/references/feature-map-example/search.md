# Search notes
Search lets a user find notes by title or body text, inspect a matching note, and distinguish no matches from an unavailable search.

## Sub-features
- `search-open`: opens search from each supported browser entry point.
- `search-match`: returns title/body matches without mutating notes.
- `search-open-result`: opens a result in the note editor.
- `search-empty`: shows complete empty state for zero matches.
- `search-clear`: clears query and restores recent notes.
- `search-cli`: returns matching notes from the terminal.

## How to get to it (user POV)
- Click `Search` in the browser toolbar, press `/` outside editable fields, or run `notes search <query>`.

## Driving it with control-notes
Preconditions: Notes healthy at `http://127.0.0.1:4173`; disposable data dir contains `Quarterly plan` (body `Draft budget`); `control-notes doctor` reports expected URL and data dir.
- **Toolbar & Keyboard entry:** `control-notes browser click --role button --name "Search"` (dialog `Search notes` opens focused); close, focus page, `control-notes browser press --key "/"` (same dialog, no `/` inserted).
- **Title & Body match:** `control-notes browser fill --role searchbox --name "Search notes" --value "quarterly"` (`Search results` shows `Quarterly plan`, not `Grocery list`); replace with `"budget"` (`Quarterly plan` shows body-match excerpt).
- **Open result:** `control-notes browser click --role link --name "Quarterly plan"` (dialog closes, editor heading `Quarterly plan`).
- **Empty & Clear:** reopen search, fill `"volcano"` -> status `No matching notes`; `control-notes browser click --role button --name "Clear search"` -> empty searchbox, `Recent notes` restored.
- **CLI match & miss:** `control-notes cli -- notes search "quarterly" --format json` -> exit `0`, JSON with `Quarterly plan`; `"volcano"` -> exit `0`, `[]`.
- **Proof:** `control-notes browser snapshot --aria --path artifacts/search/results.aria.txt` and `control-notes browser screenshot --path artifacts/search/results.png` (both identify Notes, query, `Quarterly plan`).

## Gotchas
- `/` inside editor/searchbox types text instead of opening search; wait on results/empty status after debounce rather than fixed sleeps; archived notes stay excluded unless `Include archived` is enabled; pass `--format json` to CLI; opening a result changes state, so reopen search before another query.
