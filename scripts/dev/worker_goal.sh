#!/usr/bin/env bash
# Manual release scenario. Use a new, disposable store and private output directory per run.
set -euo pipefail
umask 077
root=$(cd "$(dirname "$0")/../.." && pwd)
brief=${1:?one-sentence task file}
out=${2:?new absolute output folder outside the checkout}
forge=${3:?absolute folder of local bare repositories}
engine=${LINA_AGENT_RUNTIME:?path to the worker engine}
: "${LINA_STORE_DSN:?}" "${LINA_STORE_OWNER_DSN:?}" "${MAGPIE_API_KEY:?}" "${MAGPIE_BASE_URL:?}" "${MODEL:?}"
[[ $out = /* && $forge = /* && $engine = /* && -x $engine ]]
[[ -f $brief && -d $forge/brain.git && -d $forge/inbox.git ]]
[[ $(cd "$(dirname "$out")" && pwd -P)/ != "$(cd "$root" && pwd -P)/"* ]]
[[ ${PORT:-18173} =~ ^[0-9]+$ ]]
if (echo > /dev/tcp/127.0.0.1/"${PORT:-18173}") 2>/dev/null; then
  echo "Scenario port already in use" >&2
  exit 1
fi
sql(){ psql -XqAt -v ON_ERROR_STOP=1 "$@"; }
if [[ $(sql -c "select to_regclass('world.agents') is null") != t ]]; then
  echo "Use an initialized, unmigrated disposable database" >&2
  exit 1
fi
mkdir "$out"
export PATH="$(dirname "$engine"):$PATH"
export LINA_HOME="$out/home"
mkdir "$LINA_HOME"
cp -R "$root/toolbox/skills" "$LINA_HOME/skills"
export LINA_APP_TOKEN
LINA_APP_TOKEN=$(openssl rand -hex 32)
base=http://127.0.0.1:${PORT:-18173}
api=$base/api/lina
request(){
  curl -fsS --max-time 240 --config <(printf 'header = "X-Lina-Token: %s"\n' "$LINA_APP_TOKEN") -H 'X-Lina-Client: web' "$@"
}
lina-core migrate >"$out/migrate.log" 2>&1
if [[ -n ${AREA:-} ]]; then
  [[ $AREA =~ ^[a-z][a-z0-9_-]*$ && -d "$forge/$AREA.git" ]]
  sql -c "insert into goals.area_repos(area) values ('$AREA') on conflict do nothing"
fi
lina-core agent set alpha --model "$MODEL" --display-name Alpha --specialty General --persona 'Answer concisely in English.'
lina-core person set --lina-agent alpha
cleanup(){
  for p in ${worker:-} "$core"; do
    if kill -0 "$p" 2>/dev/null; then kill "$p"; fi
    wait "$p" || true
  done
}
date -u
lina-core serve --engine "$engine" --listen "${base#http://}" --forge "$forge/{repo}.git" >"$out/core.log" 2>&1 &
core=$!
trap cleanup EXIT
for n in {1..500}; do
  if (echo > /dev/tcp/127.0.0.1/"${PORT:-18173}") 2>/dev/null; then break; fi
  kill -0 "$core"
  sleep .02
done
kill -0 "$core"
date -u
request "$api/agents/alpha/talk" --json '{"parts":[{"type":"text","text":"Which integer follows 1725? Answer with the integer alone."}]}' >"$out/start.sse"
sql -c "select role,content from talk.messages where agent_id='alpha' order by message_id" >"$out/start.txt"
awk '/^assistant\|1726$/{n++} END{print "startup answers",n+0;exit n!=1}' "$out/start.txt"
lina-core node invite worker --keeper alpha --core "$base" >"$LINA_HOME/invite"
read -r _ _ origin invite <"$LINA_HOME/invite"
env -i PATH="$PATH" HOME="$HOME" TMPDIR="${TMPDIR:-/tmp}" lina-node join "$origin" "$invite" \
  --folder "$LINA_HOME/node" --room 1 --gpu none >"$out/join.log" 2>&1 &
worker=$!
for n in {1..60}; do
  kill -0 "$worker"
  request "$api/nodes" >"$out/nodes.json"
  if jq -e '.nodes[].tools[] | select(.name=="lina-engine" and .state=="passing")' "$out/nodes.json" >/dev/null; then
    echo 'node reported engine'
    break
  fi
  sleep 1
done
jq -e '.nodes[].tools[] | select(.name=="lina-engine" and .state=="passing")' "$out/nodes.json" >/dev/null
cp "$brief" "$out/brief"
jq -Rs '{parts:[{type:"text",text:.}]}' "$brief" |
  request "$api/agents/alpha/talk" --json @- >"$out/goal.sse"
last=none
for n in {1..240}; do
  current=$(sql -c "select state,how,what from goals.goals order by goal_id; select attempt,state from goals.runs order by run_id")
  if [[ "$current" != "$last" ]]; then
    date -u
    echo "$current"
    sql -c "select run_id,state,cause,head,pull_request from goals.runs order by run_id" >>"$out/transitions"
    last=$current
  fi
  request "$api/goals/items" >>"$out/items.jsonl"
  echo >>"$out/items.jsonl"
  if [[ -z $current || $current != *'open|'* ]]; then break; fi
  sleep 3
done
sql -c "select role,content from talk.messages order by message_id" >"$out/messages"
sql -c "select purpose,started_at,usage from public.model_calls order by call_id" >"$out/usage"
sql -c "select state,state_why from goals.goals; select n,title,kind,brief,done_when,state from goals.tasks; select run_id,state,cause,verified_by,head,pull_request from goals.runs" >"$out/result"
sql -c "select run_id,seq,kind,data,at from goals.run_activity order by run_id,seq" >"$out/activity"
sql -c "select json_build_object('run',run_id,'memo',result,'head',head) from goals.runs order by run_id" >"$out/memos.jsonl"
journals=0
for journal in "$LINA_HOME"/node/journals/*/*.jsonl; do
  [[ -f $journal ]] || continue
  journals=$((journals + 1))
  run=$(basename "$journal" .jsonl)
  jq -cs --arg run "$run" '
    reduce .[] as $entry ([];
      if $entry == "completed" or $entry.usage or $entry.recorded then .
      elif $entry.rewrite then .[:$entry.rewrite.from] + $entry.rewrite.lines
      elif $entry.line then . + [$entry.line]
      else error("unknown journal entry") end)
    | .[] | fromjson | .message.content[]? | select(.type == "toolCall")
    | {run:$run, id, name, path:.arguments.path, skill:.arguments.skill}
  ' "$journal" >>"$out/tools.jsonl"
done
if ((journals == 0)); then echo "The node kept no run journal, so tools.jsonl is missing" >&2; fi
request "$api/goals/items?final=true" >"$out/finished.json"
for repo in "$forge"/*.git; do
  git --git-dir="$repo" for-each-ref --format='%(refname) %(objectname)' >"$out/$(basename "$repo").refs"
  if [[ -s "$out/$(basename "$repo").refs" ]]; then
    git --git-dir="$repo" bundle create "$out/$(basename "$repo").bundle" --all
  fi
done
# A finished goal still needs independent checks and blind grading.
[[ $journals -gt 0 && $current = done* && $current != *'open|'* && $current != *'stopped|'* &&
   ( $current = *'|accepted'* || $current = *'|proven'* ) ]]
