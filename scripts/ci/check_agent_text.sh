#!/usr/bin/env bash
# The text agents are handed, every AGENTS.md and .agents/skills, names only files that exist,
# and the root AGENTS.md stays short (docs/development/ci.md). A path is a single backticked token with a `/` in it, or
# the target of a Markdown link; a token is taken for a path when it ends in an extension or a
# `/`, or starts with a folder of this repository.
set -euo pipefail

repo="${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)}"
cd "$repo"

root_max_bytes=3000
failed=0

size="$(wc -c < AGENTS.md | tr -d ' ')"
if ((size > root_max_bytes)); then
    echo "AGENTS.md: $size bytes, over the $root_max_bytes cap. Every agent reads this file on every task:" \
        "move what one kind of task needs into a skill under .agents/skills/, and turn a rule a check can hold into a check." >&2
    failed=1
fi

exists() { # exists PATH-OR-GLOB: a file, a folder, or a glob with a match
    case "$1" in
        *'*'*) compgen -G "$1" > /dev/null ;;
        *) [[ -e "$1" ]] ;;
    esac
}

while IFS= read -r file; do
    dir="$(dirname "$file")"
    while IFS= read -r token; do
        [[ "$token" =~ ^[A-Za-z0-9_.-]+(/[A-Za-z0-9_.*-]+)+/?$ ]] || continue
        [[ "$token" =~ (/|\.[A-Za-z0-9]+)$ || -e "${token%%/*}" ]] || continue
        if ! exists "$token" && ! exists "$dir/$token"; then
            echo "$file: names \`$token\`, which is not in this repository." \
                "Name the file that holds it now, or delete the sentence." >&2
            failed=1
        fi
    done < <(grep -oE '`[^` ]+`' "$file" | tr -d '`' | sed -E 's/#.*$//' | sort -u)
    while IFS= read -r target; do
        case "$target" in '' | *://* | mailto:*) continue ;; esac
        if [[ ! -e "$dir/$target" ]]; then
            echo "$file: links to \`$target\`, which is not in this repository." \
                "Link the file that holds it now, or delete the sentence." >&2
            failed=1
        fi
    done < <(grep -oE '\]\([^) ]+\)' "$file" | sed -E 's/^\]\(//; s/\)$//; s/#.*$//' | sort -u)
done < <({ find .agents/skills -type f -name '*.md'; git ls-files --cached --others --exclude-standard -- AGENTS.md '*/AGENTS.md'; } | sort)

exit "$failed"
