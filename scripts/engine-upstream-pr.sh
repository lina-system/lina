#!/usr/bin/env bash
# Opens one pull request that merges oh-my-pi's main branch into engine/ (docs/core/engine.md,
# "Upstream merges"). Run it by hand from a clone of this repository with gh signed in; when it runs
# on a schedule is decided separately. It exits without a pull request when upstream has not moved.
#
#   scripts/engine-upstream-pr.sh             merge, run the engine tests, push the branch, open the PR
#   scripts/engine-upstream-pr.sh --no-test   the same without the tests (the engine lane still runs them)
#   scripts/engine-upstream-pr.sh --no-push   merge (and test) in a temporary worktree, print the PR body
#
# It never pushes dev or main: it pushes one new branch, engine/upstream-<upstream sha>, and opens a
# pull request into dev. The merge is `git subtree pull --squash`, so the pull request carries one
# squash commit per sync. Upstream changes to the provider sign-in paths are dropped:
#   - an upstream change to a file LINA deleted keeps it deleted;
#   - a file the merge brings that engine/lina/checks/provider-login.ts flags is removed (a new file)
#     or put back to LINA's version (a changed one).
# Every dropped path and every remaining conflict is listed in the pull request body. A conflict is
# committed with its markers, so the engine lane fails until someone resolves it on the branch.
set -euo pipefail

push=1
run_tests=1
for arg in "$@"; do
    case "$arg" in
        --no-push) push=0 ;;
        --no-test) run_tests=0 ;;
        *) echo "usage: $0 [--no-test] [--no-push]" >&2; exit 2 ;;
    esac
done

repo="$(git rev-parse --show-toplevel)"
cd "$repo"
git fetch --quiet origin dev
record="$(git show origin/dev:engine/UPSTREAM)"
url="$(awk '$1 == "repository:" {print $2}' <<<"$record")"
upstream_branch="$(awk '$1 == "branch:" {print $2}' <<<"$record")"
current="$(awk '$1 == "commit:" {print $2}' <<<"$record")"

git fetch --quiet --no-tags "$url" "$upstream_branch"
new="$(git rev-parse FETCH_HEAD)"
if [[ "$new" == "$current" ]]; then
    echo "engine/ is at upstream $upstream_branch ($current): nothing to merge"
    exit 0
fi
branch="engine/upstream-${new:0:12}"
if ((push)) && [[ -n "$(gh pr list --head "$branch" --state all --json number --jq '.[].number')" ]]; then
    echo "a pull request for $branch exists already"
    exit 0
fi

work="$(mktemp -d)"
trap 'git -C "$repo" worktree remove --force "$work" >/dev/null 2>&1 || true; rm -rf "$work"' EXIT
git worktree add --quiet --detach "$work" origin/dev
cd "$work"
git checkout --quiet -B "$branch"
base="$(git rev-parse HEAD)"

subject="engine: merge oh-my-pi ${new:0:12}"
if git subtree pull --quiet --squash --prefix engine "$url" "$upstream_branch" -m "$subject" >/dev/null 2>&1; then
    :
elif ! git rev-parse --quiet --verify MERGE_HEAD >/dev/null; then
    echo "git subtree pull failed before merging" >&2
    exit 1
fi

dropped=()
conflicts=()
while IFS= read -r line; do
    state="${line:0:2}"
    path="${line:3}"
    if [[ "$state" == "DU" ]]; then # LINA deleted it, upstream changed it
        git rm --quiet --cached -- "$path"
        rm -f -- "$path"
        dropped+=("$path (deleted in LINA, changed upstream)")
    else
        git add -- "$path"
        conflicts+=("$path")
    fi
done < <(git status --porcelain=v1 --untracked-files=no | grep -E '^(DD|AU|UD|UA|DU|AA|UU) ' || true)
if git rev-parse --quiet --verify MERGE_HEAD >/dev/null; then
    git commit --quiet --no-edit -m "$subject"
fi

# Sign-in paths the merge brought in files LINA has not deleted.
changed="$(git diff --name-only "$base" HEAD -- engine/)"
while IFS= read -r finding; do
    [[ -n "$finding" ]] || continue
    path="engine/${finding%%: *}"
    grep -qxF -- "$path" <<<"$changed" || continue
    if git cat-file -e "$base:$path" 2>/dev/null; then
        git checkout --quiet "$base" -- "$path"
    else
        git rm --quiet -f -- "$path"
    fi
    dropped+=("$path (${finding#*: })")
done < <(cd engine && bun lina/checks/provider-login.ts || true)

version="$(git show "$new:Cargo.toml" 2>/dev/null | awk -F'"' '/^version = / {print $2; exit}')"
sed -i.bak -E "s|^commit: .*|commit: $new${version:+ (version $version)}|" engine/UPSTREAM
rm -f engine/UPSTREAM.bak
git add -A engine
git diff --cached --quiet || git commit --quiet -m "engine: drop upstream sign-in paths and record ${new:0:12}"

remaining="$(cd engine && bun lina/checks/provider-login.ts || true)"

tests="not run here; the engine lane runs them on this pull request"
if ((run_tests)); then
    tests=""
    for step in "bun lina/checks/bun-version.ts" "bun install --frozen-lockfile" "bun run build:native" "bun run check:ts" \
        "bun run ci:test:ts" "cargo build --locked --manifest-path ../Cargo.toml -p lina-mock-magpie" "bun test lina/test"; do
        if (cd engine && $step) >"$work/step.log" 2>&1; then
            tests+=$'\n'"- \`$step\`: passed"
        else
            tests+=$'\n'"- \`$step\`: **failed**"$'\n\n```\n'"$(tail -n 20 "$work/step.log")"$'\n```'
            break
        fi
    done
fi

list() { # list ITEM...: a Markdown list, or "none"
    if (($#)); then printf -- '- `%s`\n' "$@"; else echo "none"; fi
}
body="$(
    cat <<EOF
Merges oh-my-pi \`$upstream_branch\` at \`$new\` into \`engine/\` (from \`$current\`), as one squash commit.

## Conflicts

$(list "${conflicts[@]+"${conflicts[@]}"}")

Each is committed with its conflict markers. Resolve them on this branch before merging.

## Dropped sign-in paths

$(list "${dropped[@]+"${dropped[@]}"}")

## Provider sign-in check after the merge

${remaining:-clean}

## Engine tests
${tests}
EOF
)"

if ((!push)); then
    printf '%s\n' "$body"
    exit 0
fi
[[ "$branch" == engine/upstream-* ]] || { echo "refusing to push $branch" >&2; exit 1; }
git push --quiet origin "HEAD:refs/heads/$branch"
gh pr create --base dev --head "$branch" --title "$subject" --label no-issue --body "$body"
