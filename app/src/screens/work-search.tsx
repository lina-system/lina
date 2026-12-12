import { Fragment } from "preact";
import { useEffect, useState } from "preact/hooks";
import type { WorkMatch } from "../api/client";
import { navigate } from "../router";
import { AgentMark, useApp } from "../ui/parts";
import { useOpen } from "../ui/side-nav";
import { WORK_GROUP } from "../words";

type Search = { query: string } & (
  | { kind: "found"; matches: readonly WorkMatch[] }
  | { kind: "failed"; offline: boolean }
);

export function useWorkSearch(text: string) {
  const { store } = useApp(), query = text.trim();
  const [search, setSearch] = useState<Search>();
  useEffect(() => {
    setSearch(undefined);
    if (!query) return;
    const request = new AbortController();
    const timer = window.setTimeout(async () => {
      const result = await store.source.searchWork(query, request.signal);
      if (request.signal.aborted) return;
      setSearch(result.ok ? { query, kind: "found", matches: result.data.matches } : { query, kind: "failed", offline: result.status === 0 });
    }, 180);
    return () => { window.clearTimeout(timer); request.abort(); };
  }, [store, query]);
  return search?.query === query ? search : undefined;
}

const group = ({ kind }: WorkMatch) => kind === "run" || kind === "report" ? "result" : kind;
const key = (hit: WorkMatch) => "id" in hit ? hit.id : hit.kind === "idea" ? hit.path : hit.kind === "file" ? `${hit.run}/${hit.path}` : hit.run;

export function WorkResults({ matches, onClose }: { matches: readonly WorkMatch[]; onClose: () => void }) {
  const open = useOpen(), { model } = useApp();
  const groups = new Map<ReturnType<typeof group>, WorkMatch[]>();
  for (const hit of matches) {
    const kind = group(hit), rows = groups.get(kind);
    if (rows) rows.push(hit); else groups.set(kind, [hit]);
  }
  const pick = (hit: WorkMatch) => {
    onClose();
    switch (hit.kind) {
      case "idea": return navigate({ name: "file", repo: "brain", path: hit.path });
      case "file": return open({ kind: "result", run: hit.run, path: hit.path });
      case "report": return open({ kind: "report", id: hit.id });
      case "run": return open({ kind: "item", id: hit.task });
      case "goal": case "task": case "todo": case "card": return open({ kind: "item", id: hit.id });
    }
  };
  return <>{Array.from(groups, ([kind, rows]) => (
    <Fragment key={kind}>
      <li data-testid="work-group" data-kind={kind}><h2 class="nav-head">{WORK_GROUP[kind]}</h2></li>
      {rows.map((hit) => {
        const agent = "agent" in hit ? model.agents.find((a) => a.id === hit.agent) : undefined;
        return <li key={`${hit.kind}:${key(hit)}`}><button type="button" class="search-row" data-testid="search-row" data-kind={kind} onClick={() => pick(hit)}>
          {agent ? <AgentMark id={agent.id} /> : <span class="search-dot" aria-hidden="true" />}
          {hit.kind === "file" ? <span class="lines"><span class="one-line">{hit.title}</span><span class="sub">{hit.source}</span></span> : <span class="one-line">{hit.title}</span>}
          {agent ? <span class="sub one-line">{agent.name}</span> : null}
        </button></li>;
      })}
    </Fragment>
  ))}</>;
}
