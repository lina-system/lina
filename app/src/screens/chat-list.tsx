import type { ComponentChildren } from "preact";
import { createPortal } from "preact/compat";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { TalkSearch } from "../api/client";
import { KoreanInput } from "../korean-input";
import { WORK_ONLY } from "../mode";
import { sidebarAgents, type Agent, type Model } from "../model";
import type { AgentGoals } from "../model/items";
import { href, linkClick, navigate, type Route } from "../router";
import { containsText } from "../text-match";
import { dateClock } from "../time";
import { DoneIcon, GearIcon, NodeIcon, ReportIcon, SearchIcon } from "../ui/icons";
import { InstallLabel } from "../ui/install-label";
import { AgentMark, CountPair, Disclosure, PersonFace, useApp, useDismiss } from "../ui/parts";
import { useSideNav } from "../ui/side-nav";
import { APP_VERSION } from "../version";
import { SEP, W } from "../words";
import { Bell } from "./bell";
import { clearPreviews, hasMessage, TalkNameLine, TalkPreview } from "./talk";

export function NavRow({ to, icon, label, name, count, current, testid, children }: { to: Route; icon?: ComponentChildren; label: string; name?: string; count?: number; current: boolean; testid: string; children?: ComponentChildren }) {
  const { wide } = useApp();
  return (
    <li class={`nav-row${current ? " is-current" : ""}`} data-testid={testid}>
      <a href={href(to)} onClick={linkClick} aria-current={current ? "page" : undefined} aria-label={name ?? (count ? `${label} ${count}` : label)}>
        {icon ? <span class="nav-icon">{icon}</span> : null}{children ?? <span class="nav-label one-line">{label}</span>}<CountPair count={count ?? 0} countId="nav-count" />{wide ? null : <Disclosure />}
      </a>
    </li>
  );
}

interface Found { readonly key: string; readonly kind: "agent" | "goal" | "todo"; readonly title: string; readonly meta: string; readonly agent: string | null; readonly to: Route; }

function found(model: Model, goals: AgentGoals, text: string): readonly Found[] {
  const query = text.trim().toLowerCase(), match = (t: string) => !query || containsText(query)(t.toLowerCase()), listed = new Set(model.agents.map((a) => a.id));
  return [
    ...sidebarAgents(model).filter((a) => match(a.name)).map((a): Found => ({ key: `agent:${a.id}`, kind: "agent", title: a.name, meta: "", agent: a.id, to: { name: "talk", id: a.id } })),
    ...goals.flatMap(({ agent, goals: each }) => each.filter((g) => match(g.title)).map((g): Found => ({ key: `goal:${g.id}`, kind: "goal", title: g.title, meta: agent.name, agent: agent.id, to: { name: "talk", id: agent.id, side: { kind: "item", id: g.id } } }))),
    ...model.todoList.groups.flatMap((g) => g.rows).filter((r) => match(r.title)).map((r): Found => ({ key: `todo:${r.id}`, kind: "todo", title: r.title, meta: W.todo, agent: null, to: listed.has(r.keeper) ? { name: "todos", panel: { kind: "chat", agent: r.keeper, card: r.id } } : { name: "todos" } })),
  ];
}

const TALK_SEARCH_DEBOUNCE_MS = 250;

type TalkMatch = TalkSearch["matches"][number];
type Remote = { readonly query: string; readonly kind: "found"; readonly matches: readonly TalkMatch[] } | { readonly query: string; readonly kind: "failed"; readonly offline: boolean };

function useTalkSearch(query: string, current: Route | undefined, onClose: () => void) {
  const { store } = useApp(), [result, setResult] = useState<Remote | null>(null), request = useRef<AbortController | null>(null);
  useEffect(() => {
    setResult(null);
    if (!query) return;
    const abort = new AbortController();
    request.current = abort;
    const timer = window.setTimeout(async () => {
      const answer = await store.source.searchTalk(query, abort.signal).catch(() => ({ kind: "failed", offline: false, denied: false } as const));
      if (abort.signal.aborted) return;
      if (answer.kind === "failed") {
        if (answer.denied) store.credentialRefused();
        setResult({ query, kind: "failed", offline: answer.offline });
      } else setResult({ query, kind: "found", matches: answer.kind === "data" ? answer.data.matches : [] });
    }, TALK_SEARCH_DEBOUNCE_MS);
    return () => { window.clearTimeout(timer); abort.abort(); };
  }, [store, query]);
  const pick = async (match: TalkMatch) => {
    const message = { session: match.session_id, id: match.id }, agent = match.agent;
    const open = current?.name === "talk" ? current.id : current?.name === "todos" && current.panel?.kind === "chat" ? current.panel.agent : null;
    if (open && open !== agent) {
      const signal = request.current?.signal;
      setResult(null);
      const history = await store.source.agentTalkHistory(agent);
      if (signal?.aborted) return;
      if (history.kind !== "data" || !hasMessage(history.data, agent, message)) {
        if (history.kind === "failed" && history.denied) store.credentialRefused();
        else clearPreviews(store.source, agent);
        setResult({ query, kind: "failed", offline: history.kind === "failed" && history.offline });
        return;
      }
    }
    onClose();
    navigate({ name: "talk", id: agent, message }, { direction: "none" });
  };
  return { remote: result?.query === query ? result : null, pick };
}

function TalkRow({ match, name, onPick }: { match: TalkMatch; name: string; onPick: () => void }) {
  return (
    <button type="button" class="search-row is-talk" data-testid="search-row" data-kind="talk" onClick={onPick}>
      <AgentMark id={match.agent} />
      <span class="search-lines"><span class="one-line">{name}</span><span class="sub one-line">{W.talk}{SEP}{dateClock(match.timestamp)}</span><span class="search-preview">{match.preview}</span></span>
    </button>
  );
}

function SearchPalette({ current, onClose }: { current?: Route; onClose: () => void }) {
  const { model } = useApp(), [text, setText] = useState(""), rows = found(model, model.agentGoals, text), { remote, pick } = useTalkSearch(text.trim(), current, onClose);
  useDismiss(true, onClose);
  const names = new Map(model.agents.map((a) => [a.id, a.name])), talks = remote?.kind === "found" ? remote.matches.filter((m) => names.has(m.agent)) : [];
  return createPortal(
    <div class="search-back" data-testid="search-palette" onClick={(e) => { if (e.target === e.currentTarget) onClose(); }}>
      <div class="search-palette" role="dialog" aria-label={W.search}>
        <div class="search-bar"><KoreanInput label={W.search} value={text} onValue={setText} inline autoFocus /><button type="button" class="text-button is-plain" onClick={onClose} data-testid="search-close">{W.close}</button></div>
        {rows.length || talks.length ? (
          <ul class="search-list">
            {rows.map((row) => <li key={row.key}><button type="button" class="search-row" data-testid="search-row" data-kind={row.kind} onClick={() => { onClose(); navigate(row.to); }}>{row.agent ? <AgentMark id={row.agent} /> : <span class="search-dot" aria-hidden="true" />}<span class="one-line">{row.title}</span>{row.meta ? <span class="sub one-line">{row.meta}</span> : null}</button></li>)}
            {talks.map((m) => <li key={`${m.agent}:${m.session_id}:${m.id}`}><TalkRow match={m} name={names.get(m.agent) ?? ""} onPick={() => void pick(m)} /></li>)}
          </ul>
        ) : null}
        {remote?.kind === "failed" ? <p class="search-note" role="status" data-testid="search-failed">{remote.offline ? W.offline : W.readFailed()}</p> : null}
        {text.trim() && !rows.length && remote?.kind === "found" && !talks.length ? <p class="empty" data-testid="search-none">{W.searchNone}</p> : null}
      </div>
    </div>,
    document.body,
  );
}

export function AppSidebar({ current }: { current?: Route }) {
  const { model, wide } = useApp(), side = useSideNav(), [searching, setSearching] = useState(false);
  useLayoutEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key.toLowerCase() === "k" && (e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey) { e.preventDefault(); setSearching((open) => !open); } };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);
  const is = (name: Route["name"]) => current?.name === name;
  const target = (a: Agent): Route => { const top = wide ? side.stackOf(a.id).at(-1) : undefined; return top ? { name: "talk", id: a.id, side: top } : { name: "talk", id: a.id }; };
  return (
    <nav class="sidebar-list app-sidebar" aria-label={W.sidebar} data-testid="sidebar" data-version={APP_VERSION}>
      <div class="sidebar-head"><a class="wordmark" href={href({ name: "todos" })} onClick={linkClick} data-testid="wordmark">{W.wordmark}</a>{wide ? null : <InstallLabel />}<Bell /></div>
      <button type="button" class="search-field" onClick={() => setSearching(true)} data-testid="chat-search"><SearchIcon /><span>{W.search}</span></button>
      <div class="sidebar-scroll">
        <ul class="nav-group"><NavRow to={{ name: "todos" }} icon={<DoneIcon />} label={W.todos} count={model.todos.open} current={is("todos")} testid="nav-todos" /></ul>
        <h2 class="nav-head">{W.agents}</h2>
        <ul class="nav-group" aria-label={W.agents}>
          {sidebarAgents(model).map((agent) => (
            <NavRow key={agent.id} to={target(agent)} icon={<AgentMark id={agent.id} />} label={agent.name} name={agent.name} current={current?.name === "talk" && current.id === agent.id} testid={`nav-talk-${agent.index}`}>
              <span class="lines nav-lines"><TalkNameLine name={agent.name} nameClass="nav-label" waiting={model.todos.waitingSince.has(agent.id)} running={model.running.has(agent.id)} /><TalkPreview agent={agent.id} unseen={model.unseen.has(agent.id)} /></span>
            </NavRow>
          ))}
        </ul>
      </div>
      <footer class="sidebar-foot" data-testid="sidebar-foot">
        <PersonFace />
        <ul class="nav-group"><NavRow to={{ name: "desk" }} icon={<ReportIcon />} label={W.desk} current={is("desk")} testid="nav-desk" /><NavRow to={{ name: "nodes" }} icon={<NodeIcon />} label={W.nodes} current={is("nodes")} testid="nav-nodes" /><NavRow to={{ name: "settings" }} icon={<GearIcon />} label={W.settings} current={is("settings") || is("setting")} testid="nav-settings" /></ul>
      </footer>
      {searching ? <SearchPalette current={current} onClose={() => setSearching(false)} /> : null}
    </nav>
  );
}

export function Sidebar({ current }: { current?: Route }) {
  const { model } = useApp();
  return !WORK_ONLY ? <AppSidebar current={current} /> : <nav class="sidebar-list" aria-label={W.sidebar} data-testid="sidebar" data-version={APP_VERSION}><ul class="nav-group"><NavRow to={{ name: "todos" }} icon={<DoneIcon />} label={W.todos} count={model.todos.open} current={current?.name === "todos"} testid="nav-todos" /></ul></nav>;
}
