import { Fragment, type ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { TalkSearch } from "../../../client/src/api/client";
import { KoreanInput } from "../korean-input";
import { WORK_ONLY } from "../mode";
import { firstChat, sidebarAgents } from "../../../client/src/model";
import { ToolResults, useWorkSearch, WorkResults } from "./work-search";
import { useViewList } from "../views/view-route";
import { PinnedRailTools } from "../views/tool-pins";
import { activeTab, back, currentPath, homeList, href, linkClick, navigate, openPage, parse, recentFor, selectHome, selectTab, selectTodos, tabStart, todosTab, type Destination, type Route } from "../router";
import { containsText } from "../../../client/src/text-match";
import { dateClock } from "../../../client/src/time";
import { BackIcon, ChatIcon, DockIcon, DoneIcon, GearIcon, SearchIcon } from "../ui/icons";
import { PageHeader } from "../ui/page-header";
import { destinations, phoneTabs } from "./destinations";
import { ListFilters, waitingCount } from "../ui/list-filters";
import { NoMatch } from "../ui/no-match";
import { AgentMark, CountPair, useApp } from "../ui/parts";
import { APP_VERSION } from "../version";
import { SEP, THREAD_WORD, WORK_GROUP, VIEW_WORD, W } from "../../../client/src/words";
import { useReturnFocus } from "./side-panel";
import { clearPreviews, hasMessage } from "./talk";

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

function useTalkSearch(query: string, current: Route | undefined) {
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
    navigate({ name: "talk", id: agent, message }, { direction: "none" });
  };
  return { remote: result?.query === query ? result : null, pick };
}

function TalkRow({ match, name, onPick }: { match: TalkMatch; name: string; onPick: () => void }) {
  return (
    <button type="button" class="search-row" data-testid="search-row" data-kind="talk" onClick={onPick}>
      <ChatIcon />
      <span class="search-lines"><span class="title search-preview"><q>{match.preview}</q></span><span class="sub one-line">{[W.talk, name, dateClock(match.timestamp)].join(SEP)}</span></span>
    </button>
  );
}

// These stand over every other layer, whose own listeners leave a key that is already taken.
function useTopEscape(open: boolean, onClose: () => void) {
  useLayoutEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.isComposing || e.defaultPrevented) return;
      e.preventDefault(); onClose();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [open]);
}

function SearchPalette({ current, onClose }: { current?: Route; onClose: () => void }) {
  const { model, store } = useApp(), [text, setText] = useState(() => new URLSearchParams(location.hash.split("?")[1]).get("q") ?? ""), work = useWorkSearch(text), { remote, pick } = useTalkSearch(text.trim(), current);
  const chips = [THREAD_WORD.all, W.talk, W.goal, WORK_GROUP.file, W.feed];
  const [chip, setChip] = useState(() => Number(new URLSearchParams(location.hash.split("?")[1]).get("scope")) || 0), list = useRef<HTMLUListElement>(null);
  useLayoutEffect(() => { if (list.current) list.current.scrollTop = 0; }, [chip, text]);
  const conversation = chip === 0 || chip === 1;
  const match = containsText(text.trim().toLowerCase()), rows = sidebarAgents(model).filter((a) => conversation && match(a.name.toLowerCase()));
  const { views, failed } = useViewList(), tools = text.trim() && chip === 0 ? views?.filter((view) => match(view.title.toLowerCase())) ?? [] : [];
  const results = !text.trim()
    ? model.agentGoals.flatMap(({ agent, goals }) => goals.map(({ id, title }) => ({ kind: "goal" as const, id, title, agent: agent.id })))
    : work?.kind === "found" ? work.matches : [];
  const matches = results.filter(hit => chip === 0 || (chip === 2 && hit.kind === "goal") || (chip === 3 && (hit.kind === "file" || hit.kind === "idea")));
  useTopEscape(true, onClose);
  const names = new Map(model.agents.map((a) => [a.id, a.name])), talks = conversation && remote?.kind === "found" ? remote.matches.filter((m) => names.has(m.agent)) : [];
  return (
      <div class="search-palette" role="dialog" aria-label={W.search} data-testid="search-palette" data-search>
        <PageHeader kind="search-bar"><button type="button" class="tool chat-back" aria-label={W.back} onClick={onClose} data-testid="search-close"><BackIcon /></button><KoreanInput label={W.search} value={text} onValue={value => { if (!value.trim()) setChip(0); setText(value);
          const [base, query] = location.hash.split("?"), params = new URLSearchParams(query);
          if (value) params.set("q", value); else { params.delete("q"); params.delete("scope"); }
          navigate(`${base}?${params}`, { replace: true }); }} inline autoFocus /></PageHeader>
        {text.trim() && <ListFilters name={W.search} labels={chips} className="search-chips" active={chip} onPick={index => {
          const [base, query] = location.hash.split("?"), params = new URLSearchParams(query);
          params.set("scope", String(index)); setChip(index);
          navigate(`${base}?${params}`, { replace: true });
        }} />}
        {rows.length || tools.length || matches.length || talks.length ? (
          <ul class="search-list" ref={list}>
            {rows.length > 0 && <li class="search-heading"><h2>{W.agents}</h2></li>}
            {rows.map((a) => <li key={a.id}><button type="button" class="search-row" data-testid="search-row" data-kind="agent" onClick={() => { navigate({ name: "talk", id: a.id }); }}><AgentMark id={a.id} /><span class="search-lines"><span class="title wrap-line">{a.name}</span></span></button></li>)}
            <ToolResults tools={tools} />
            <WorkResults matches={matches} />
            {talks.length > 0 && <li class="search-heading"><h2>{W.talk}</h2></li>}
            {talks.map((m) => <li key={`${m.agent}:${m.session_id}:${m.id}`}><TalkRow match={m} name={names.get(m.agent) ?? ""} onPick={() => void pick(m)} /></li>)}
          </ul>
        ) : null}
        {work?.kind === "failed" ? <p class="search-note" role="status" data-testid="work-search-failed">{work.offline ? W.offline : W.readFailed()}</p> : null}
        {remote?.kind === "failed" ? <p class="search-note" role="status" data-testid="search-failed">{remote.offline ? W.offline : W.readFailed()}</p> : null}
        {text.trim() && chip === 0 && failed ? <p class="search-note" role="status" data-testid="tool-search-failed">{store.offline ? W.offline : W.readFailed(VIEW_WORD.views)}</p> : null}
        {work?.kind === "found" && remote?.kind === "found" && (chip !== 0 || (views && !failed)) && !rows.length && !tools.length && !matches.length && !talks.length ? <NoMatch onClear={() => setText("")} testid="search-none" /> : null}
      </div>
  );
}

function closeSearch() {
  if (currentPath().length > 1) back();
  else navigate(parse(location.hash), { replace: true, direction: "pop" });
}

export function SearchLayer() {
  const open = useApp().page === "search";
  useReturnFocus(open, "[data-testid=chat-search]");
  useLayoutEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key.toLowerCase() !== "k" || !(e.metaKey || e.ctrlKey) || e.altKey || e.shiftKey) return;
      e.preventDefault();
      if (open) closeSearch(); else openPage("search");
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [open]);
  return open ? <SearchPalette current={parse(location.hash)} onClose={closeSearch} /> : null;
}

export function SearchButton() {
  const open = useApp().page === "search";
  return <button type="button" class="tool open-search" title={W.search} aria-label={W.search} aria-expanded={open} onClick={() => open ? closeSearch() : openPage("search")} data-testid="chat-search"><SearchIcon /></button>;
}

/** The menu: a rail, or on a phone the bottom bar. `action` is the round button beside the bar, which a screen can replace. */
export function AppSidebar({ rail: wide = true, action = <SearchButton /> }: { rail?: boolean; action?: ComponentChildren }) {
  const active = activeTab(), shown = !wide && todosTab() ? "todos" : active;
  const { model, store, wide: split, page } = useApp();
  const path = currentPath();
  const address = path[path.length - 1];
  const route = parse(address), inSettings = route.name === "settings" || route.name === "nodes" || (route.name === "setting" && route.page !== "me");
  // A tablet shows one screen, so its rail swaps the list and the conversation. A wide window folds the list from its own head.
  const listOpen = active === "home" && homeList(route);
  const toggleName = listOpen ? THREAD_WORD.hideList : THREAD_WORD.showList;
  const toggleList = () => {
    if (active !== "home") return selectTab("home", href({ name: "talks" }));
    if (!listOpen) return homeList(parse(path[0])) ? navigate(path[0]) : selectTab("home");
    const recent = recentFor("home").map(hash => parse(hash)).find(route => route.name === "talk");
    const id = firstChat(model, recent?.id ?? store.get("settings")?.lina_agent);
    if (id) navigate({ name: "talk", id }, { pick: "home" });
  };
  const count = waitingCount(model);
  const bar = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    const nav = bar.current, main = nav?.parentElement?.querySelector<HTMLElement>(".phone-main");
    if (!nav) return;
    delete nav.dataset.shrunk;
    if (wide || !main) return;
    // Feed and the article reader own their own scroll containers.
    let owner: HTMLElement = main, last = main.scrollTop;
    const onScroll = (event: Event) => {
      const target = event.target;
      if (!(target instanceof HTMLElement) || target.scrollHeight <= target.clientHeight) return;
      if (owner !== target) { owner = target; last = 0; }
      const top = Math.max(0, Math.min(target.scrollTop, target.scrollHeight - target.clientHeight));
      if (top > 0 && Math.abs(top - last) < 5) return;
      if (top > last && top > 16) nav.dataset.shrunk = "";
      else if (top < last || !top) delete nav.dataset.shrunk;
      last = top;
    };
    // Pushed phone pages are siblings of the main scroll container.
    const stack = main.parentElement!;
    stack.addEventListener("scroll", onScroll, true);
    return () => stack.removeEventListener("scroll", onScroll, true);
  }, [wide, active, address]);
  const [recent, setRecent] = useState<Destination | null>(null), hold = useRef(0), opener = useRef<HTMLElement | null>(null);
  const cancel = () => window.clearTimeout(hold.current);
  useEffect(() => cancel, []);
  // Closed without a choice, the list hands the focus back. A chosen screen takes it as any destination does.
  const dismissRecent = () => {
    const at = document.activeElement;
    if (at === document.body || at?.closest(".recent-tabs")) opener.current?.focus({ preventScroll: true });
    setRecent(null);
  };
  useTopEscape(!!recent, dismissRecent);
  // The list covers the place where an icon level with it, here or in the folded goal list, shows its name.
  useLayoutEffect(() => {
    const list = bar.current?.querySelector(".recent-tabs");
    if (!list) return;
    const mark = () => {
      const at = document.activeElement!.getBoundingClientRect(), box = list.getBoundingClientRect();
      list.toggleAttribute("data-beside", at.top < box.bottom && at.bottom > box.top && at.right < box.right);
    };
    mark();
    document.addEventListener("focusin", mark);
    // The focus can scroll its icon into view after it lands.
    document.addEventListener("scroll", mark, true);
    window.addEventListener("resize", mark);
    return () => {
      document.removeEventListener("focusin", mark);
      document.removeEventListener("scroll", mark, true);
      window.removeEventListener("resize", mark);
    };
    // A new message can move the agents, and a new title can change the list's size.
  }, [recent, model]);
  const name = (address: string) => {
    const route = parse(address);
    if (route.name === "talk") return model.names.get(route.id) ?? W.talk;
    if (route.name === "thread") return model.items.get(route.id)?.title ?? W.goal;
    return route.name === "file" ? route.path : route.name === "setting" ? W.settings : W.feed;
  };
  return <nav ref={bar} class="app-sidebar" data-mode={wide ? "rail" : "bar"} aria-label={W.sidebar} data-testid="sidebar" data-version={APP_VERSION}
    onFocusOut={event => {
      if (!wide || !recent) return;
      // Tab crosses the rail before entering the list. Shift+Tab back to the rail leaves the list.
      const boundary = (event.target as Element).closest(".recent-tabs") ?? event.currentTarget;
      if (!boundary.contains(event.relatedTarget as Node | null)) setRecent(null);
    }}>
    {wide && <button type="button" class="brand-home" title={`${W.wordmark} ${W.home}`} aria-label={`${W.wordmark} ${W.home}`} data-testid="brand-home" onClick={() => selectTab("home")}><span class="brand-symbol" /></button>}
    {wide && !split && <div class="rail-head"><button type="button" title={toggleName} aria-label={toggleName} aria-expanded={listOpen} data-testid="toggle-goals" onClick={toggleList}><DockIcon /></button></div>}
    <div class="destinations" data-testid={wide ? "rail" : "tab-bar"}>
      {(wide ? destinations : phoneTabs).map(({ id, label, icon: Icon }) => {
        const waits = id === "todos" && count > 0;
        const open = () => {
          if (recent) return;
          if (id === "todos") selectTodos();
          else if (!wide && id === "home") selectHome();
          else selectTab(id, wide && id === "settings" && tabStart(id) === href({ name: "settings" }) ? href({ name: "setting", page: "me" }) : undefined);
        };
        return <Fragment key={id}>{wide && id === "settings" && <>
          <SearchButton />
          <button type="button" title={W.settings} aria-label={W.settings} data-testid="nav-preferences" aria-current={inSettings && page !== "search" ? "page" : undefined} onClick={() => selectTab("settings", href({ name: "settings" }))}><GearIcon /></button>
          <PinnedRailTools />
        </>}<button type="button" title={wide ? label : undefined} aria-label={waits ? label + " " + count : label} data-testid={"nav-" + id} aria-current={shown === id && page !== "search" && !(wide && inSettings) ? "page" : undefined}
          onPointerDown={({ currentTarget: tab }) => { cancel(); if (id !== "todos") hold.current = window.setTimeout(() => { if (recentFor(id).length) { opener.current = tab; setRecent(id); } }, 500); }}
          onPointerLeave={cancel} onPointerCancel={cancel} onPointerUp={cancel} onClick={open}><Icon />{!wide && <span>{label}</span>}{waits && shown !== id && <i class="tab-dot" data-testid="todos-dot" aria-hidden="true" />}</button></Fragment>;
      })}
    </div>
    {recent && <section class="recent-tabs" aria-label={W.recentScreens}>
      {recentFor(recent).map(hash => <a key={hash} href={hash} onClick={e => { linkClick(e, recent); setRecent(null); }}>{name(hash)}</a>)}
      <button type="button" onClick={dismissRecent}>{W.close}</button>
    </section>}
    {!wide && action}
  </nav>;
}

export function Sidebar({ current }: { current?: Route }) {
  const { model } = useApp();
  return !WORK_ONLY ? <AppSidebar /> : <nav class="sidebar-list" aria-label={W.sidebar} data-testid="sidebar" data-version={APP_VERSION}><ul class="nav-group"><NavRow to={{ name: "todos" }} icon={<DoneIcon />} label={W.todos} count={model.todos.open} current={current?.name === "todos"} testid="nav-todos" /></ul></nav>;
}
