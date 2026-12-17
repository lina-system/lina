import type { ComponentChildren } from "preact";
import { createPortal } from "preact/compat";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { TalkSearch } from "../api/client";
import { KoreanInput } from "../korean-input";
import { WORK_ONLY } from "../mode";
import { sidebarAgents, type Agent } from "../model";
import { useWorkSearch, WorkResults } from "./work-search";
import { href, linkClick, navigate, type Route } from "../router";
import { containsText } from "../text-match";
import { dateClock } from "../time";
import { BrandIcon, DoneIcon, FolderIcon, NodeIcon, SearchIcon, SlidersIcon } from "../ui/icons";
import { InstallLabel } from "../ui/install-label";
import { NoMatch } from "../ui/no-match";
import { AgentMark, CountPair, useApp, useDismiss } from "../ui/parts";
import { navOrder } from "../ui/canon/nav-order";
import { useSideNav } from "../ui/side-nav";
import { APP_VERSION } from "../version";
import { SEP, W } from "../words";
import { GoalMenu } from "./goal-list";
import { ProfileMenu } from "./profile-menu";
import { clearPreviews, hasMessage, TalkNameLine, TalkPreview } from "./talk";

export function NavRow({ to, icon, label, name, count, current, testid, children }: { to: Route; icon?: ComponentChildren; label: string; name?: string; count?: number; current: boolean; testid: string; children?: ComponentChildren }) {
  return (
    <li class={`nav-row${current ? " is-current" : ""}`} data-testid={testid}>
      <a href={href(to)} title={name ?? label} onClick={linkClick} aria-current={current ? "page" : undefined} aria-label={name ?? (count ? `${label} ${count}` : label)}>
        {icon ? <span class="nav-icon">{icon}</span> : null}{children ?? <span class="nav-label one-line">{label}</span>}<CountPair count={count ?? 0} countId="nav-count" />
      </a>
    </li>
  );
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
  const { model } = useApp(), [text, setText] = useState(""), work = useWorkSearch(text), { remote, pick } = useTalkSearch(text.trim(), current, onClose);
  const match = containsText(text.trim().toLowerCase()), rows = sidebarAgents(model).filter((a) => match(a.name.toLowerCase()));
  const matches = !text.trim()
    ? model.agentGoals.flatMap(({ agent, goals }) => goals.map(({ id, title }) => ({ kind: "goal" as const, id, title, agent: agent.id })))
    : work?.kind === "found" ? work.matches : [];
  useDismiss(true, onClose);
  const names = new Map(model.agents.map((a) => [a.id, a.name])), talks = remote?.kind === "found" ? remote.matches.filter((m) => names.has(m.agent)) : [];
  return createPortal(
    <div class="search-back" data-testid="search-palette" data-search onClick={(e) => { if (e.target === e.currentTarget) onClose(); }}>
      <div class="search-palette" role="dialog" aria-label={W.search}>
        <div class="search-bar"><KoreanInput label={W.search} value={text} onValue={setText} inline autoFocus /><button type="button" class="text-button is-plain" onClick={onClose} data-testid="search-close">{W.close}</button></div>
        {rows.length || matches.length || talks.length ? (
          <ul class="search-list">
            {rows.map((a) => <li key={a.id}><button type="button" class="search-row" data-testid="search-row" data-kind="agent" onClick={() => { onClose(); navigate({ name: "talk", id: a.id }); }}><AgentMark id={a.id} /><span class="one-line">{a.name}</span></button></li>)}
            <WorkResults matches={matches} onClose={onClose} />
            {talks.length ? <li data-testid="work-group" data-kind="talk"><h2 class="nav-head">{W.talk}</h2></li> : null}
            {talks.map((m) => <li key={`${m.agent}:${m.session_id}:${m.id}`}><TalkRow match={m} name={names.get(m.agent) ?? ""} onPick={() => void pick(m)} /></li>)}
          </ul>
        ) : null}
        {work?.kind === "failed" ? <p class="search-note" role="status" data-testid="work-search-failed">{work.offline ? W.offline : W.readFailed()}</p> : null}
        {remote?.kind === "failed" ? <p class="search-note" role="status" data-testid="search-failed">{remote.offline ? W.offline : W.readFailed()}</p> : null}
        {work?.kind === "found" && remote?.kind === "found" && !rows.length && !matches.length && !talks.length ? <NoMatch onClear={() => setText("")} testid="search-none" /> : null}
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
  const rail = useRef<HTMLDivElement>(null);
  const active = current?.name === "talk" ? current.id : null;
  useLayoutEffect(() => {
    if (wide && active) rail.current?.querySelector('[aria-current="page"]')?.scrollIntoView?.({ block: "nearest" });
  }, [wide, active]);
  const is = (name: Route["name"]) => current?.name === name;
  const target = (a: Agent): Route => { const top = wide ? side.stackOf(a.id).at(-1) : undefined; return top ? { name: "talk", id: a.id, side: top } : { name: "talk", id: a.id }; };
  const menu = navOrder("m4");
  const links = {
    todo: <NavRow to={{ name: "todos" }} icon={<DoneIcon />} label={W.todos} count={model.todos.open} current={is("todos")} testid="nav-todos" />,
    desk: <NavRow to={{ name: "desk" }} icon={<FolderIcon />} label={W.desk} current={is("desk")} testid="nav-desk" />,
    settings: <NavRow to={{ name: "settings" }} icon={<SlidersIcon />} label={W.settings} current={is("settings") || is("setting")} testid="nav-settings" />,
    nodes: <NavRow to={{ name: "nodes" }} icon={<NodeIcon />} label={W.nodes} current={is("nodes")} testid="nav-nodes" />,
  };
  return (
    <nav class="sidebar-list app-sidebar" aria-label={W.sidebar} data-testid="sidebar" data-version={APP_VERSION}>
      {wide ? <GoalMenu /> : <div class="sidebar-head"><a class="wordmark" href={href({ name: "todos" })} onClick={linkClick} data-testid="wordmark"><BrandIcon />{W.wordmark}</a><InstallLabel /></div>}
      <div class="sidebar-scroll" ref={rail}>
        <ul class="nav-group">
          <li class="nav-row"><button type="button" title={W.search} aria-label={W.search} onClick={() => setSearching(true)} data-testid="chat-search"><span class="nav-icon"><SearchIcon /></span><span class="nav-label one-line">{W.search}</span></button></li>
          {menu.map((key) => key === "todo" || key === "desk" ? links[key] : null)}
        </ul>
        <div class="nav-talk-head"><h2 class="nav-head">{W.talk}</h2>{wide ? null : <GoalMenu />}</div>
        <ul class="nav-group nav-agents" aria-label={W.agents}>
          {sidebarAgents(model).map((agent) => (
            <NavRow key={agent.id} to={target(agent)} icon={<AgentMark id={agent.id} />} label={agent.name} name={agent.name} current={current?.name === "talk" && current.id === agent.id} testid={`nav-talk-${agent.index}`}>
              <span class="lines nav-lines"><TalkNameLine name={agent.name} nameClass="nav-label" waiting={model.todos.waitingSince.has(agent.id)} running={model.running.has(agent.id)} /><TalkPreview agent={agent.id} unseen={model.unseen.has(agent.id)} /></span>
            </NavRow>
          ))}
        </ul>
      </div>
      <footer class="sidebar-foot" data-testid="sidebar-foot">
        <ul class="nav-group" aria-label={W.environment}>{menu.map((key) => key === "settings" || key === "nodes" ? links[key] : null)}</ul>
        <ProfileMenu />
      </footer>
      {searching ? <SearchPalette current={current} onClose={() => setSearching(false)} /> : null}
    </nav>
  );
}

export function Sidebar({ current }: { current?: Route }) {
  const { model } = useApp();
  return !WORK_ONLY ? <AppSidebar current={current} /> : <nav class="sidebar-list" aria-label={W.sidebar} data-testid="sidebar" data-version={APP_VERSION}><ul class="nav-group"><NavRow to={{ name: "todos" }} icon={<DoneIcon />} label={W.todos} count={model.todos.open} current={current?.name === "todos"} testid="nav-todos" /></ul></nav>;
}
