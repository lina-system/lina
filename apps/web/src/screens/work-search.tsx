import { useEffect, useRef, useState } from "preact/hooks";
import type { WorkMatch } from "../../../client/src/api/client";
import { navigate } from "../router";
import { ActivityIcon, DoneIcon, FileIcon, NoteIcon, PanelIcon, ReportIcon } from "../ui/icons";
import { agentName, useApp } from "../ui/parts";
import { useOpen } from "../ui/side-nav";
import type { ViewSummary } from "../../../client/src/views/view-model";
import { SEP, VIEW_WORD, WORK_GROUP, W } from "../../../client/src/words";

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
const KIND_ICON = { goal: null, todo: DoneIcon, idea: NoteIcon, task: ActivityIcon, card: DoneIcon, result: ReportIcon, file: FileIcon } as const satisfies Record<ReturnType<typeof group>, unknown>;
const key = (hit: WorkMatch) => "id" in hit ? hit.id : hit.kind === "idea" ? hit.path : hit.kind === "file" ? `${hit.run}/${hit.path}` : hit.run;

/** Tools whose name holds the text. Two of one name are told apart by their goal or folder and their agent. */
export function ToolResults({ tools }: { tools: readonly ViewSummary[] }) {
  const { model, store } = useApp(), inbox = store.get("desk")?.inbox.repo ?? "inbox";
  return tools.length ? <>
    <li class="search-heading"><h2>{VIEW_WORD.views}</h2></li>
    {tools.map((tool) => <li key={tool.id}><button type="button" class="search-row" data-testid="search-row" data-kind="tool" onClick={() => navigate({ name: "view", id: tool.id })}>
      <PanelIcon /><span class="search-lines"><span class="title wrap-line">{tool.title}</span><span class="sub one-line">{[VIEW_WORD.view, (tool.goal && model.items.get(tool.goal)?.title) || (tool.repo === inbox ? W.deskInbox : tool.repo), agentName(model, tool.owner)].filter(Boolean).join(SEP)}</span></span>
    </button></li>)}
  </> : null;
}

export function WorkResults({ matches }: { matches: readonly WorkMatch[] }) {
  const open = useOpen(), { model, store } = useApp();
  const pending = useRef<WorkMatch | null>(null);
  useEffect(() => () => { pending.current = null; }, [matches]);
  const groups = new Map<ReturnType<typeof group>, WorkMatch[]>();
  for (const hit of matches) {
    const kind = group(hit), rows = groups.get(kind);
    if (rows) rows.push(hit); else groups.set(kind, [hit]);
  }
  const pick = async (hit: WorkMatch) => {
    pending.current = hit;
    if (hit.kind === "todo" && model.agents.some((a) => a.id === hit.agent)) {
      const history = await store.source.agentTalkHistory(hit.agent);
      if (pending.current !== hit) return;
      if (history.kind === "data" && history.data.messages.some((m) => m.role === "assistant" && m.ref?.kind === "item" && m.ref.id === hit.id)) {
        return navigate({ name: "todos", panel: { kind: "chat", agent: hit.agent, card: hit.id } });
      }
    }
    switch (hit.kind) {
      case "idea": return navigate({ name: "file", repo: "brain", path: hit.path });
      case "file": return open({ kind: "result", run: hit.run, path: hit.path });
      case "report": return open({ kind: "report", id: hit.id });
      case "run": return open({ kind: "item", id: hit.task });
      case "goal": return model.agents.some((a) => a.id === hit.agent)
        ? navigate({ name: "talk", id: hit.agent, side: { kind: "item", id: hit.id } })
        : open({ kind: "item", id: hit.id });
      case "task": case "todo": case "card": return open({ kind: "item", id: hit.id });
    }
  };
  return <>{Array.from(groups).flatMap(([kind, rows]) => [
    <li class="search-heading" key={kind}><h2>{WORK_GROUP[kind]}</h2></li>,
    ...rows.map((hit) => {
      const from = hit.kind === "file" ? hit.source : "agent" in hit ? agentName(model, hit.agent) : "", Icon = KIND_ICON[kind];
      return <li key={`${hit.kind}:${key(hit)}`}><button type="button" class="search-row" data-testid="search-row" data-kind={kind} onClick={() => void pick(hit)}>
        {Icon && <Icon />}<span class="search-lines"><span class="title wrap-line">{hit.title}</span><span class="sub one-line">{[WORK_GROUP[kind], from].filter(Boolean).join(SEP)}</span></span>
      </button></li>;
    }),
  ])}</>;
}
