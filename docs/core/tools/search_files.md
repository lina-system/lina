# `search_files`

`search_files` searches file contents by regex, or file names by glob, with ripgrep. The core runs the first `rg`
on its own `PATH`, with `--no-config`, and the tool answers with an error that says so when there is none. Order by
modification time needs ripgrep 14 or newer. The search root follows the rules of `read_file`: a relative path is
resolved against the agent's `workdir`, and a root that `read_file` would refuse is refused. A match inside a file
those rules block is left out, and the result says how many were. Each matching line has its secrets masked as a
line `read_file` returns has; a private key block is not followed from line to line. `rg` runs in the search root,
so a glob with a `/` is relative to that root. Results come in path order, or newest first for a file-name search
with `order: "modified"`, so `offset` continues where the page before it stopped. A page holds `limit` entries (50
unless given); a result with more says `truncated` and names the next `offset`. The core stops `rg` when it has
read one entry past the page, after five sixths of the round's limit (50 seconds by default, so the result still
holds the matches found), and when the turn is stopped. A folder that `rg` may not read is
skipped and named in the result's `warning`. On macOS a search rooted above the home folder leaves out Desktop,
Documents, Downloads, Library, Movies, Music and Pictures without opening them, so no privacy prompt appears, and the
`warning` names them; a search rooted inside one of them searches it.
