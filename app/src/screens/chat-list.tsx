import type { ComponentChildren } from "preact";
import { createPortal } from "preact/compat";
import { useEffect, useLayoutEffect, useState } from "preact/hooks";
import { KoreanInput } from "../korean-input";
import { sidebarAgents, type Agent, type Model } from "../model";
import type { AgentGoals } from "../model/items";
import { WORK_ONLY } from "../mode";
import { href, linkClick, navigate, type Route } from "../router";
import { containsText } from "../text-match";
import { DoneIcon, GearIcon, ReportIcon, SearchIcon } from "../ui/icons";
import { InstallLabel } from "../ui/install-label";
import { AgentMark, CountPair, Disclosure, PersonFace, useApp } from "../ui/parts";
import { useSideNav } from "../ui/side-nav";
import { APP_VERSION } from "../version";
import { W } from "../words";
import { Bell } from "./bell";
import { TalkNameLine, TalkPreview } from "./talk";

/** One sidebar row. An agent row passes its own lines and its `name`. */
export function NavRow({ to, icon, label, name, count, current, testid, children }: { to: Route; icon?: ComponentChildren; label: string; name?: string; count?: number; current: boolean; testid: string; children?: ComponentChildren }) {
  const { wide } = useApp();
  const target = href(to);
  return (
    <li class={`nav-row${current ? " is-current" : ""}`} data-testid={testid}>
      <a href={target} onClick={linkClick} aria-current={current ? "page" : undefined} aria-label={name ?? (count ? `${label} ${count}` : label)}>
        {icon ? <span class="nav-icon">{icon}</span> : null}
        {children ?? <span class="nav-label one-line">{label}</span>}
        <CountPair count={count ?? 0} countId="nav-count" />
        {wide ? null : <Disclosure />}
      </a>
    </li>
  );
}

/** One thing the search finds: where it opens, its words and, beside them, whose it is or what it is. */
interface Found {
  readonly key: string;
  readonly kind: "agent" | "goal" | "todo";
  readonly title: string;
  readonly meta: string;
  readonly agent: string | null;
  readonly to: Route;
}

/**
 * What the search holds (lina-app#514): the agents, the agents' open goals and the person's open to-dos, in that order.
 * The text filters as it is typed; with none, everything is listed. A to-do opens the to-do list with its keeper's chat
 * in the panel at the to-do's card, as the row's own way to that chat does; with no keeper in the list it opens the list alone.
 */
function found(model: Model, goals: AgentGoals, text: string): readonly Found[] {
  const query = text.trim().toLowerCase();
  const match = (title: string) => !query || containsText(query)(title.toLowerCase());
  const agents = sidebarAgents(model)
    .filter((agent) => match(agent.name))
    .map((agent): Found => ({ key: `agent:${agent.id}`, kind: "agent", title: agent.name, meta: "", agent: agent.id, to: { name: "talk", id: agent.id } }));
  const open = goals.flatMap(({ agent, goals: each }) =>
    each.filter((goal) => match(goal.title)).map((goal): Found => ({ key: `goal:${goal.id}`, kind: "goal", title: goal.title, meta: agent.name, agent: agent.id, to: { name: "talk", id: agent.id, side: { kind: "item", id: goal.id } } })),
  );
  const listed = new Set(model.agents.map((agent) => agent.id));
  const todos = model.todoList.groups
    .flatMap((group) => group.rows)
    .filter((row) => match(row.title))
    .map((row): Found => ({ key: `todo:${row.id}`, kind: "todo", title: row.title, meta: W.todo, agent: null, to: listed.has(row.keeper) ? { name: "todos", panel: { kind: "chat", agent: row.keeper, card: row.id } } : { name: "todos" } }));
  return [...agents, ...open, ...todos];
}

/**
 * The search (lina-app#514): a palette over the app. Choosing a row opens it and closes the palette; Escape or a press
 * outside closes it. With text typed and nothing found it says so.
 */
function SearchPalette({ onClose }: { onClose: () => void }) {
  const { model, store } = useApp();
  const [text, setText] = useState("");
  const rows = found(model, store.record()?.agentGoals ?? [], text);
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.isComposing) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);
  return createPortal(
    <div
      class="search-back"
      data-testid="search-palette"
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div class="search-palette" role="dialog" aria-label={W.search}>
        <div class="search-bar">
          <KoreanInput label={W.search} value={text} onValue={setText} inline autoFocus />
          <button type="button" class="text-button is-plain" onClick={onClose} data-testid="search-close">
            {W.close}
          </button>
        </div>
        {rows.length ? (
          <ul class="search-list">
            {rows.map((row) => (
              <li key={row.key}>
                <button
                  type="button"
                  class="search-row"
                  data-testid="search-row"
                  data-kind={row.kind}
                  onClick={() => {
                    onClose();
                    navigate(row.to);
                  }}
                >
                  {row.agent ? <AgentMark id={row.agent} /> : <span class="search-dot" aria-hidden="true" />}
                  <span class="one-line">{row.title}</span>
                  {row.meta ? <span class="sub one-line">{row.meta}</span> : null}
                </button>
              </li>
            ))}
          </ul>
        ) : text.trim() ? (
          <p class="empty" data-testid="search-none">
            {W.searchNone}
          </p>
        ) : null}
      </div>
    </div>,
    document.body,
  );
}

/**
 * The app's frame (lina-app#294, #514): the wordmark, the bell and the search, then the to-do entry and the agents newest
 * message first, and a footer that stays while they scroll. An agent's row opens its chat, with its sidebar's top when that
 * sidebar is open (wide). It shows a mark while one of its goals runs and, when it waits on the person, a dot.
 */
export function AppSidebar({ current }: { current?: Route }) {
  const { model, wide } = useApp();
  const side = useSideNav();
  const [searching, setSearching] = useState(false);
  // Heard from the moment the list is drawn: an effect would attach it only after the first paint.
  useLayoutEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key.toLowerCase() !== "k" || !(event.metaKey || event.ctrlKey) || event.altKey || event.shiftKey) return;
      event.preventDefault();
      setSearching((open) => !open);
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);
  const is = (name: Route["name"]) => current?.name === name;
  const agents = sidebarAgents(model);
  const target = (agent: Agent): Route => {
    const top = wide ? side.stackOf(agent.id).at(-1) : undefined;
    return top ? { name: "talk", id: agent.id, side: top } : { name: "talk", id: agent.id };
  };
  return (
    <nav class="sidebar-list app-sidebar" aria-label={W.sidebar} data-testid="sidebar" data-version={APP_VERSION}>
      <div class="sidebar-head">
        <a class="wordmark" href={href({ name: "todos" })} onClick={linkClick} data-testid="wordmark">
          {W.wordmark}
        </a>
        {wide ? null : <InstallLabel />}
        <Bell />
      </div>
      <button type="button" class="search-field" onClick={() => setSearching(true)} data-testid="chat-search">
        <SearchIcon />
        <span>{W.search}</span>
      </button>
      <div class="sidebar-scroll">
        <ul class="nav-group">
          <NavRow to={{ name: "todos" }} icon={<DoneIcon />} label={W.todos} count={model.todos.open} current={is("todos")} testid="nav-todos" />
        </ul>
        <h2 class="nav-head">{W.agents}</h2>
        <ul class="nav-group" aria-label={W.agents}>
          {agents.map((agent) => (
            <NavRow key={agent.id} to={target(agent)} icon={<AgentMark id={agent.id} />} label={agent.name} name={agent.name} current={current?.name === "talk" && current.id === agent.id} testid={`nav-talk-${agent.index}`}>
              <span class="lines nav-lines">
                <TalkNameLine name={agent.name} nameClass="nav-label" waiting={model.todos.waitingSince.has(agent.id)} running={model.running.has(agent.id)} />
                <TalkPreview agent={agent.id} unseen={model.unseen.has(agent.id)} />
              </span>
            </NavRow>
          ))}
        </ul>
      </div>
      <footer class="sidebar-foot" data-testid="sidebar-foot">
        <PersonFace />
        <ul class="nav-group">
          <NavRow to={{ name: "desk" }} icon={<ReportIcon />} label={W.desk} current={is("desk")} testid="nav-desk" />
          <NavRow to={{ name: "settings" }} icon={<GearIcon />} label={W.settings} current={is("settings") || is("setting")} testid="nav-settings" />
        </ul>
      </footer>
      {searching ? <SearchPalette onClose={() => setSearching(false)} /> : null}
    </nav>
  );
}

/** The work-only build's sidebar: the to-do view. */
function WorkSidebar({ current }: { current?: Route }) {
  const { model } = useApp();
  return (
    <nav class="sidebar-list" aria-label={W.sidebar} data-testid="sidebar" data-version={APP_VERSION}>
      <ul class="nav-group">
        <NavRow to={{ name: "todos" }} icon={<DoneIcon />} label={W.todos} count={model.todos.open} current={current?.name === "todos"} testid="nav-todos" />
      </ul>
    </nav>
  );
}

export function Sidebar({ current }: { current?: Route }) {
  return WORK_ONLY ? <WorkSidebar current={current} /> : <AppSidebar current={current} />;
}
