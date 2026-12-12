import type { ComponentChildren } from "preact";
import { createPortal } from "preact/compat";
import { useLayoutEffect, useState } from "preact/hooks";
import { KoreanInput } from "../korean-input";
import { WORK_ONLY } from "../mode";
import { sidebarAgents, type Agent } from "../model";
import { useWorkSearch, WorkResults } from "./work-search";
import { href, linkClick, navigate, type Route } from "../router";
import { containsText } from "../text-match";
import { DoneIcon, GearIcon, NodeIcon, ReportIcon, SearchIcon } from "../ui/icons";
import { InstallLabel } from "../ui/install-label";
import { AgentMark, CountPair, Disclosure, PersonFace, useApp, useDismiss } from "../ui/parts";
import { useSideNav } from "../ui/side-nav";
import { APP_VERSION } from "../version";
import { W } from "../words";
import { Bell } from "./bell";
import { TalkNameLine, TalkPreview } from "./talk";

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

function SearchPalette({ onClose }: { onClose: () => void }) {
  const { model } = useApp(), [text, setText] = useState(""), work = useWorkSearch(text);
  const match = containsText(text.trim().toLowerCase()), rows = sidebarAgents(model).filter((a) => match(a.name.toLowerCase()));
  const matches = !text.trim()
    ? model.agentGoals.flatMap(({ agent, goals }) => goals.map(({ id, title }) => ({ kind: "goal" as const, id, title, agent: agent.id })))
    : work?.kind === "found" ? work.matches : [];
  useDismiss(true, onClose);
  return createPortal(
    <div class="search-back" data-testid="search-palette" onClick={(e) => { if (e.target === e.currentTarget) onClose(); }}>
      <div class="search-palette" role="dialog" aria-label={W.search}>
        <div class="search-bar"><KoreanInput label={W.search} value={text} onValue={setText} inline autoFocus /><button type="button" class="text-button is-plain" onClick={onClose} data-testid="search-close">{W.close}</button></div>
        {rows.length || matches.length ? (
          <ul class="search-list">
            {rows.map((a) => <li key={a.id}><button type="button" class="search-row" data-testid="search-row" data-kind="agent" onClick={() => { onClose(); navigate({ name: "talk", id: a.id }); }}><AgentMark id={a.id} /><span class="one-line">{a.name}</span></button></li>)}
            <WorkResults matches={matches} onClose={onClose} />
          </ul>
        ) : null}
        {work?.kind === "failed" ? <p class="empty" role="status" data-testid="work-search-failed">{work.offline ? W.offline : W.readFailed()}</p> : null}
        {work?.kind === "found" && !rows.length && !matches.length ? <p class="empty" data-testid="search-none">{W.searchNone}</p> : null}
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
      {searching ? <SearchPalette onClose={() => setSearching(false)} /> : null}
    </nav>
  );
}

export function Sidebar({ current }: { current?: Route }) {
  const { model } = useApp();
  return !WORK_ONLY ? <AppSidebar current={current} /> : <nav class="sidebar-list" aria-label={W.sidebar} data-testid="sidebar" data-version={APP_VERSION}><ul class="nav-group"><NavRow to={{ name: "todos" }} icon={<DoneIcon />} label={W.todos} count={model.todos.open} current={current?.name === "todos"} testid="nav-todos" /></ul></nav>;
}
