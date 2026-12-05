import type { ComponentChildren, RefObject } from "preact";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import { HttpSource, type AppLabel } from "./data/http-source";
import { forgetToken, readToken } from "./data/token";
import { LIVE_SETTLE_MS, startLive } from "./data/live";
import { nowSeconds } from "./data/source";
import { useClock, useStore, type Store, type Want } from "./data/store";
import { buildModel, chatHolding, firstChat, sidebarAgents, type Agent, type Model } from "./model";
import { back, baseOf, defaultListFor, href, isFrame, isHiddenInWork, isList, linkClick, navigate, onSaveScroll, onStackMotion, parse, tabOf, useNav, type Route, type Tab } from "./router";
import { slideMotion } from "./stack-motion";
import { bindSwipeBack, isStandalone, stackBusy } from "./swipe-back";
import { DeskScreen } from "./screens/desk";
import { DeskFileScreen } from "./screens/desk-file";
import { AgentTalk, TalkHead, TalkNameLine, TalkPreview } from "./screens/talk";
import { GoalScreen, ItemScreen } from "./screens/details";
import { TodoListScreen, TodoPanelBody, TodoPanelHead } from "./screens/todo-list";
import { RollbackSheet, SettingPage, settingParent, SettingsScreen, settingTitle } from "./screens/settings";
import { conversationItems, NOTICE_PAGE, noticesBefore, reportKey, SETTINGS_HISTORY, type Notice } from "./api/client";
import { ReportView, useInspectorWidth, useSheetDrag } from "./report/viewer";
import { BackIcon, BellIcon, DoneIcon, GearIcon, MenuIcon, ReportIcon } from "./ui/icons";
import { AgentMark, CountPair, Ctx, Disclosure, PersonFace, useApp, type AppContext } from "./ui/parts";
import { ActionsCtx, useActions, useActionsFor } from "./ui/actions";
import { SettingsCtx, useSettingsEditsFor } from "./ui/settings-edits";
import { browserPushHost, type OpenRequest, type PushHost } from "./push";
import { PushCtx, PushRow, usePushFor } from "./ui/push-row";
import { WORK_ONLY } from "./mode";
import { mergeNotices, noticeLine } from "./model/notice";
import { clockAt } from "./time";
import { todoTitle } from "./model/todos";
import { APP_VERSION } from "./version";
import { TokenEntry } from "./token-entry";
import { REPORT_WORD, SEP, W } from "./words";

export const WIDE_QUERY = "(min-width: 900px)";

function useWide(): boolean {
  const query = () => (typeof window.matchMedia === "function" ? window.matchMedia(WIDE_QUERY).matches : window.innerWidth >= 900);
  const [wide, setWide] = useState(query);
  useEffect(() => {
    if (typeof window.matchMedia !== "function") return;
    const media = window.matchMedia(WIDE_QUERY);
    const update = () => setWide(media.matches);
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, []);
  return wide;
}

export function titleOf(route: Route, model: Model, store: Store): string {
  switch (route.name) {
    case "home":
      // The work list has one name, the tab's, on every header and back (lina-app#148).
      return W.tabWork;
    case "settings":
    case "todos":
    case "desk":
      return W[route.name];
    case "talks":
      return W.talk;
    case "talk":
      if (route.goal) return titleOf({ name: "goal", id: route.goal }, model, store);
      return model.names.get(route.id) ?? W.talk;
    case "setting":
      return settingTitle(route.page);
    case "goal":
    case "item": {
      const item = store.get("item", route.id);
      const goal = item?.goal_id ? (store.get("item", item.goal_id)?.title ?? model.items.get(item.goal_id)?.title) : undefined;
      return (item && todoTitle(item, goal)) ?? model.items.get(route.id)?.title ?? (route.name === "goal" ? W.goals : W.todo);
    }
    case "report":
      return store.get("report", reportKey(route.id, route.version))?.title ?? store.get("report", route.id)?.title ?? REPORT_WORD.report;
    case "file":
    case "result":
      return route.path.slice(route.path.lastIndexOf("/") + 1);
  }
}

/**
 * An item's page: its record, its conversation's rows for the story (the item it follows, its to-dos, however old,
 * lina-app#96) once the record names the conversation, and a task's reports.
 */
function itemWants(id: string, store: Store, reports: boolean): Want {
  const item = store.get("item", id);
  return [["item", id], ...(item?.conversation_id ? ([["items", conversationItems(item.conversation_id)]] as const) : []), ...(reports && item?.kind === "task" ? ([["reports", id]] as const) : [])];
}

function wantsFor(route: Route, store: Store): Want {
  if (WORK_ONLY) {
    // Item and goal pages, and a detail in the to-do list's panel, read the record. Reports stay out.
    if (route.name === "goal" || route.name === "item") return itemWants(route.id, store, false);
    if (route.name === "todos" && route.panel?.kind === "detail") return itemWants(route.panel.id, store, false);
    return [];
  }
  switch (route.name) {
    case "talk":
      return route.goal ? wantsFor({ name: "goal", id: route.goal }, store) : [];
    case "goal":
    case "item":
      return itemWants(route.id, store, true);
    case "todos": {
      // A detail in the to-do list's panel reads what its own page does (lina-app#295): a task's is its card page, whose
      // reports stand as cards. The record says which it is, so a task's reports are asked once it is read.
      return route.panel?.kind === "detail" ? itemWants(route.panel.id, store, true) : [];
    }
    case "report":
      return [["report", reportKey(route.id, route.version)]];
    case "desk":
    case "file":
      // The tree stands beside (or under) an open file, also when its address was opened directly.
      return [["desk"]];
    case "settings":
    case "setting": {
      const want: Want = [["settings"], ["settingsModels"], ["devices"], ["settingsHistory", SETTINGS_HISTORY.recent]];
      return route.name === "setting" && route.page === "history" ? [...want, ["settingsHistory", SETTINGS_HISTORY.all]] : want;
    }
    default:
      return [];
  }
}

function Screen({ route, field = true }: { route: Route; field?: boolean }) {
  if (WORK_ONLY) {
    switch (route.name) {
      case "talks":
      case "talk":
      case "settings":
      case "setting":
      case "report":
        return <TodoListScreen />;
    }
  }
  switch (route.name) {
    case "home":
      return <TodoListScreen />;
    case "talks":
      return <NoChat />;
    case "todos":
      return <TodoListScreen />;
    case "desk":
      return <DeskScreen />;
    case "talk":
      if (route.goal) return <GoalScreen id={route.goal} />;
      return (
        <AgentTalk key={route.id} agent={route.id} card={route.card} field={field} />
      );
    case "settings":
      return <SettingsScreen />;
    case "setting":
      return <SettingPage page={route.page} />;
    case "goal":
      return <GoalScreen id={route.id} />;
    case "item":
      return <ItemScreen id={route.id} />;
    case "report":
      return <PanelReport id={route.id} version={route.version} />;
    case "file":
      return <DeskFileScreen key={href(route)} path={route.path} read={(source) => source.deskFile(route.repo, route.path)} />;
    case "result":
      return <DeskFileScreen key={href(route)} path={route.path} read={(source) => source.runFile(route.run, route.path)} />;
  }
}

/** Where a chat will be: until the agents are read, then App opens one; with no agent at all, the line says so. */
function NoChat() {
  const { model, store } = useApp();
  const none = store.status("items") === "ok" && store.status("agents") === "ok" && !model.agents.length;
  // A failed read is not loading (lina-app#199): the head's line names it and offers 다시 시도.
  const failed = store.version > 0 && store.unread();
  return (
    <p class="empty" data-testid="no-chat">
      {none || failed ? "" : W.loading}
    </p>
  );
}

/**
 * A report in the detail pane of a wide window, or in the sheet of a phone (lina-app#50). The pane's report closes
 * like the detail it replaced; the sheet has its own close in its bar.
 */
function PanelReport({ id, version }: { id: string; version?: number }) {
  const { wide } = useApp();
  const close = () => {
    const stack = (window.history.state as { stack?: readonly string[] } | null)?.stack ?? [];
    if (stack.length > 1) back();
    else navigate(defaultListFor({ name: "report", id }), { replace: true });
  };
  return <ReportView id={id} version={version} onClose={wide ? close : undefined} onEscape={close} />;
}

/** One sidebar row. An agent row passes its own lines and its `name`. */
function NavRow({ to, icon, label, name, count, current, testid, children }: { to: Route; icon?: ComponentChildren; label: string; name?: string; count?: number; current: boolean; testid: string; children?: ComponentChildren }) {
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

/**
 * The app's frame (lina-app#294): one to-do entry, the agents, and a footer that stays while they scroll. Only agents
 * have faces, and an agent's row opens its chat.
 */
function AppSidebar({ current, held }: { current?: Route; held?: boolean }) {
  const { model, store } = useApp();
  const is = (name: Route["name"]) => current?.name === name;
  // The phone's drawer keeps the order it opened with: a row does not move under the person's finger (lina-app#468).
  const listed = sidebarAgents(model);
  const opened = useRef<string[]>([]);
  if (!opened.current.length) opened.current = listed.map((agent) => agent.id);
  const rank = (agent: Agent) => (opened.current.indexOf(agent.id) + 1 || opened.current.length + 1);
  const agents = held ? [...listed].sort((a, b) => rank(a) - rank(b)) : listed;
  return (
    <nav class="sidebar-list app-sidebar" aria-label={W.sidebar} data-testid="sidebar" data-version={APP_VERSION}>
      <a class="wordmark" href={href({ name: "todos" })} onClick={linkClick} data-testid="wordmark">
        {W.wordmark}
      </a>
      <div class="sidebar-scroll">
        <ul class="nav-group">
          <NavRow to={{ name: "todos" }} icon={<DoneIcon />} label={W.todos} count={model.todos.open} current={is("todos")} testid="nav-todos" />
        </ul>
        <h2 class="nav-head">{W.agents}</h2>
        <ul class="nav-group" aria-label={W.agents}>
          {agents.map((agent) => (
            <NavRow key={agent.id} to={{ name: "talk", id: agent.id }} icon={<AgentMark id={agent.id} />} label={agent.name} name={agent.name} current={current?.name === "talk" && current.id === agent.id} testid={`nav-talk-${agent.index}`}>
              <span class="lines nav-lines">
                <TalkNameLine name={agent.name} nameClass="nav-label" waiting={model.todos.waitingSince.has(agent.id) || store.approvals(agent.id).length > 0} />
                <TalkPreview agent={agent.id} />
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

export function Sidebar({ current, held }: { current?: Route; held?: boolean }) {
  return WORK_ONLY ? <WorkSidebar current={current} /> : <AppSidebar current={current} held={held} />;
}

/** How old the screens may be before the line says 갱신 지연. */
const STALE_AFTER_S = 30;

/**
 * The last moment each store's screens were known current. It belongs to the store, not to one drawn head: 작업 and
 * 대화 are two shells on a wide window, and a head drawn anew by a route change must not forget it (lina-app#176).
 */
const vouchedAt = new WeakMap<Store, number>();

export function Freshness() {
  const { model, store, now, wide } = useApp();
  // While the stream is open nothing is read until something changes, so the last read can be minutes old while the
  // screens are current. The last moment the stream vouched for them is when they were last known current
  // (lina-app#152): one failed read counts from there, not from the last change.
  // A kept copy is not current until the stream has caught up from its cursor (lina-app#194).
  const current = store.live === "open" && !store.catchingUp && !store.boardFailed && store.lastOk !== null && store.version > 0;
  if (current) vouchedAt.set(store, now);
  const since = Math.max(store.lastOk ?? 0, store.live === "open" ? (vouchedAt.get(store) ?? 0) : 0);
  let line: { text: string; tone: string };
  // A list whose reads all failed is not loading: the failure alone speaks, with the way to read again (lina-app#199).
  const unread = store.version > 0 && store.unread();
  if (store.offline || store.denied) line = { text: W.offline, tone: "is-red" };
  else if (unread) line = { text: "", tone: "" };
  else if (store.lastOk === null || store.version === 0) line = { text: W.loading, tone: "" };
  // A stream that was never open has nothing late yet: its first connection is still being made (lina-app#172).
  // A kept copy on screen says how old it is instead: it may be old, not merely waiting.
  // On a phone the word is a band over the screen's last rows: a first connection that opens within the settle time of
  // the first lists raises none (lina-app#199); one that takes longer reads 연결 중 from then on.
  else if (store.live === "connecting" && !store.catchingUp) line = { text: !wide && now - store.lastOk < LIVE_SETTLE_MS / 1000 ? "" : W.connecting, tone: "" };
  // A current screen needs no word: the head speaks only when something is wrong (lina-app#187).
  else if (current) line = { text: "", tone: "" };
  else if (store.live === "down" || now - since > STALE_AFTER_S) line = { text: W.stale, tone: "" };
  else line = { text: W.fresh(Math.max(0, Math.floor(now - since))), tone: "" };
  const failed = !store.offline && model.errors.length > 0;
  // With 다시 시도 the sources' words alone give way at a narrow width; the button is never cut off (lina-app#199).
  const again = failed && (unread || store.ensuredFailed() || store.status("notices") === "failed");
  // Nothing to say: the phone's strip that holds this line draws nothing and takes no height (lina-app#187).
  return (
    <span class="freshness" data-testid="freshness" data-quiet={line.text || failed ? undefined : ""} style={again ? { display: "flex", alignItems: "baseline", justifyContent: wide ? "flex-start" : "center", minWidth: 0 } : undefined}>
      <span class={line.tone} data-testid="freshness-line">
        {line.text}
      </span>
      {failed ? (
        <span class="is-orange" data-testid="read-failed" style={again ? { overflow: "hidden", textOverflow: "ellipsis", minWidth: 0 } : undefined}>
          {`${line.text ? SEP : ""}${W.readFailed()}`}
        </span>
      ) : null}
      {again ? (
        <button type="button" class="text-button" style={{ flex: "none" }} onClick={() => void store.readFailed()} data-testid="read-again">
          {W.retry}
        </button>
      ) : null}
    </span>
  );
}

/**
 * Where a chosen notification opens: the chat that holds its card, else the first chat (`#/talk`). A work-only build has
 * no chats: a decision opens 할 일, a reply its goal or to-do, a stopped card 할 일.
 */
export function pushHref(model: Model, request: OpenRequest): string {
  if (!WORK_ONLY) {
    const agent = chatHolding(model, request.target);
    return href(agent ? { name: "talk", id: agent } : { name: "talks" });
  }
  if (request.kind === "ask") return href({ name: "todos" });
  if (request.kind === "reply") {
    const item = model.items.get(request.target);
    return item ? href({ name: item.kind === "goal" ? "goal" : "item", id: request.target }) : href({ name: "todos" });
  }
  if (request.kind === "blocked" || request.kind === "question") return href({ name: "todos" });
  return isHiddenInWork(parse(request.hash, false).name) ? href({ name: "todos" }) : request.hash;
}

/**
 * A window opened from a notification carries the tag in `?open=`, because the worker may have restarted before this
 * page loaded. Drop it, so a reload does not carry it again, and answer the item or card it names: the tag is
 * `blocked:<id>` or the core's `todo:<id>`, else `<kind>:<id>:<n>` for the other kinds. The default build then starts where a chat is chosen, not on
 * the screen the worker's address names.
 */
function takeOpened(): string {
  const url = new URL(window.location.href);
  const tag = url.searchParams.get("open");
  if (tag === null) return "";
  url.searchParams.delete("open");
  if (!WORK_ONLY) url.hash = href({ name: "talks" });
  window.history.replaceState(WORK_ONLY ? window.history.state : null, "", `${url.pathname}${url.search}${url.hash}`);
  const [kind, ...rest] = tag.split(":");
  return (kind === "blocked" || kind === "todo" ? rest : rest.slice(0, -1)).join(":");
}

/** Which install the app is open on, in the operator's words; `test` has its own tint. No label, no element. */
export function InstallLabel() {
  const { label } = useApp();
  if (!label) return null;
  return (
    <span class={label.kind === "test" ? "install-label is-test" : "install-label"} data-kind={label.kind ?? undefined} data-testid="install-label">
      {label.text}
    </span>
  );
}

const NOTICE_END_PX = 48;

/**
 * The bell: the notices, newest first, and this device's push switch. A dot shows while one is unread. Opening the
 * list marks read every notice through the newest one it shows, in one call, and the rows unread then keep their dot
 * until it closes. A notice that arrives while it is open stays new until the next opening. The end of the list reads
 * the next older page.
 */
export function Bell() {
  const { store, now } = useApp();
  const [open, setOpen] = useState(false);
  const [unreadAtOpen, setUnreadAtOpen] = useState<ReadonlySet<string>>(new Set());
  const [cursors, setCursors] = useState<string[]>([]);
  const [more, setMore] = useState(true);
  const shownSoFar = useRef<Notice[]>([]);
  const reading = useRef(false);
  const openRef = useRef(false);
  const ref = useRef<HTMLDivElement>(null);
  const list = store.get("notices");
  const head = list?.notices ?? [];
  openRef.current = open;
  const paged = cursors.flatMap((id) => store.get("notices", noticesBefore(id))?.notices ?? []);
  const shown = open ? mergeNotices(mergeNotices(shownSoFar.current, paged), head) : head;
  if (open) shownSoFar.current = shown;
  const shut = () => {
    shownSoFar.current = [];
    reading.current = false;
    setCursors([]);
    setMore(true);
    setUnreadAtOpen(new Set());
    setOpen(false);
  };
  useLayoutEffect(() => {
    if (!open) return;
    const close = (event: Event) => {
      if (event instanceof KeyboardEvent ? event.key === "Escape" : !ref.current?.contains(event.target as Node)) shut();
    };
    document.addEventListener("pointerdown", close);
    document.addEventListener("keydown", close);
    return () => {
      document.removeEventListener("pointerdown", close);
      document.removeEventListener("keydown", close);
    };
  }, [open]);
  const toggle = () => {
    if (open) {
      shut();
      return;
    }
    const notices = list?.notices ?? [];
    setUnreadAtOpen(new Set(notices.filter((notice) => !notice.read).map((notice) => notice.id)));
    setOpen(true);
    const newest = notices[0];
    if (newest) void store.source.markNoticesRead(newest.id);
  };
  const onScroll = (event: Event) => {
    const element = event.currentTarget as HTMLElement;
    if (!more || reading.current || head.length < NOTICE_PAGE) return;
    if (element.scrollHeight - element.scrollTop - element.clientHeight > NOTICE_END_PX) return;
    const oldest = shown[shown.length - 1];
    if (!oldest) return;
    reading.current = true;
    const cursor = oldest.id;
    void store.readOlderNotices(cursor).then((page) => {
      reading.current = false;
      if (!openRef.current || !page) return;
      setCursors((current) => (current.includes(cursor) ? current : [...current, cursor]));
      if (page.notices.length < NOTICE_PAGE) setMore(false);
    });
  };
  return (
    <div class="bell" ref={ref}>
      <button type="button" class="tool" aria-label={W.bell} aria-expanded={open} aria-haspopup="dialog" onClick={toggle} data-testid="bell">
        <BellIcon />
        {list?.unread ? <span class="bell-dot" aria-hidden="true" data-testid="bell-dot" /> : null}
      </button>
      {open ? <div class="sheet-scrim" aria-hidden="true" onClick={shut} /> : null}
      {open ? (
        <div class="popover" role="dialog" aria-label={W.bell} data-testid="notices" onScroll={onScroll}>
          <div class="popover-bar">
            <h2 class="popover-title">{W.bell}</h2>
            <div class="popover-tools">
              <button type="button" class="text-button is-plain" onClick={shut} data-testid="close-notices">
                {W.close}
              </button>
            </div>
          </div>
          {shown.length ? (
            <ul class="rows" aria-label={W.bell}>
              {shown.map((notice) => (
                <li key={notice.id} class="row notice-row" data-testid="notice">
                  <div class="row-body">
                    <span class={unreadAtOpen.has(notice.id) || !notice.read ? "notice-dot is-unread" : "notice-dot"} aria-hidden="true" />
                    <span class="lines">
                      <span class="title" data-testid="notice-line">{noticeLine(notice)}</span>
                      <span class="time">{clockAt(notice.at, now)}</span>
                    </span>
                  </div>
                </li>
              ))}
            </ul>
          ) : null}
          <PushRow />
        </div>
      ) : null}
    </div>
  );
}

/** The one toast: what was just done and 되돌리기, for five seconds. */
export function Toast() {
  const actions = useActions();
  const toast = actions.toast;
  return (
    <div class="toast-slot" aria-live="polite">
      {toast ? (
        <div class="toast" role="status" data-testid="toast" key={toast.id}>
          <span>{toast.text}</span>
          {toast.onUndo ? (
            <button type="button" class="toast-undo" onClick={() => actions.undoToast()}>
              {W.undo}
            </button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

/**
 * The sidebar on a phone: it opens from the header of a chat (or of a work-only build's home) as a sheet; choosing a row
 * goes there and closes it (lina-app#124). It is an icon, as in a chat app's list head (lina-app#193).
 */
function MenuButton({ current }: { current?: Route }) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (!open) return;
    const close = (event: Event) => {
      if (event instanceof KeyboardEvent ? event.key === "Escape" : !ref.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("pointerdown", close);
    document.addEventListener("keydown", close);
    return () => {
      document.removeEventListener("pointerdown", close);
      document.removeEventListener("keydown", close);
    };
  }, [open]);
  return (
    <div class="menu" ref={ref}>
      <button type="button" class="tool menu-button" aria-label={W.sidebar} aria-expanded={open} aria-haspopup="dialog" onClick={() => setOpen(!open)} data-testid="menu">
        <MenuIcon />
      </button>
      {open ? <div class="sheet-scrim" aria-hidden="true" onClick={() => setOpen(false)} /> : null}
      {open ? (
        <div
          class="popover menu-sheet"
          role="dialog"
          aria-label={W.sidebar}
          data-testid="menu-sheet"
          onClick={(event) => {
            if ((event.target as Element).closest("a")) setOpen(false);
          }}
        >
          <Sidebar current={current} held />
        </div>
      ) : null}
    </div>
  );
}

/**
 * The wide toolbar's title. A work-only build's home and the moment before a chat opens have none to show: the heading
 * is for a screen reader only (lina-app#193).
 */
function ToolbarName({ title }: { title: string }) {
  return (
    <h1 class={title === (WORK_ONLY ? W.tabWork : W.talk) ? "visually-hidden" : "toolbar-name"} data-testid="screen-title">
      {title}
    </h1>
  );
}

/** The last list in the stack that belongs to `tab`: a list of another tab never stands beside this tab's detail. */
function lastListIn(stack: readonly string[], tab: Tab): Route | null {
  for (let index = stack.length - 2; index >= 0; index -= 1) {
    const route = parse(stack[index]);
    if (isList(route) && tabOf(route) === tab) return route;
  }
  return null;
}

/** One step back from a screen; a list opened with nothing under it goes back to `root`, the app's first screen. */
function parentOf(route: Route, stack: readonly string[], root: Route): Route {
  if (stack.length > 1) return parse(stack[stack.length - 2]);
  if (route.name === "talk" && route.goal) return { name: "talk", id: route.id };
  if (route.name === "todos" && route.panel) return { name: "todos" };
  if (isList(route)) return root;
  if (route.name === "setting") return settingParent(route.page);
  return defaultListFor(route);
}

type Pane = RefObject<HTMLElement | null>;
type Panes = { list?: Pane; detail?: Pane; main?: Pane };

/** Keeps each pane's scroll: saved into the history entry on navigation, restored on back and forward. */
function useScrollKeeping(panes: Panes, keys: Record<keyof Panes, string>, saved: Readonly<Record<string, number>>) {
  const previous = useRef<Record<string, string>>({});
  onSaveScroll(() => {
    const scroll: Record<string, number> = {};
    for (const name of ["list", "detail", "main"] as const) {
      const pane = panes[name]?.current;
      if (pane) scroll[name] = pane.scrollTop;
    }
    return scroll;
  });
  useLayoutEffect(() => {
    for (const name of ["list", "detail", "main"] as const) {
      const pane = panes[name]?.current;
      if (!pane) continue;
      if (saved[name] !== undefined) pane.scrollTop = saved[name];
      else if (previous.current[name] !== keys[name]) pane.scrollTop = 0;
    }
    previous.current = { ...keys };
  }, [keys.list, keys.detail, keys.main]);
}

/**
 * The one detail frame on a wide window (lina-app#142): a goal, a to-do, a work card or a run, in the right-hand pane
 * that scrolls on its own beside the list, so it opens where the owner is looking whatever the list's scroll.
 */
function PanelFrame({ route }: { route: Route }) {
  return (
    <div class="detail-frame" data-testid="detail-frame" data-frame="panel">
      {/* One record's screen at a time: a draft, a fold or an answer typed for one never shows on the next. */}
      <Screen key={href(route)} route={route} />
    </div>
  );
}

/**
 * 대화 on a wide window: the agents and the chosen agent's window. A goal (`#/talk/<agent>?goal=<id>`, lina-app#143)
 * or a report opens in the right column; the window stays open.
 */
function TalkShell({ route, frame, stack }: { route: Route; frame: Route | null; stack: readonly string[] }) {
  const { model, store } = useApp();
  const agent = route.name === "talk" ? route.id : null;
  const windowRoute: Route = agent ? { name: "talk", id: agent } : route;
  const panes = useRef<HTMLDivElement>(null);
  const inspector = useInspectorWidth(panes);
  const report = frame?.name === "report" ? frame : null;
  // Back from the frame returns to the agent's window, or to the talk list when none is chosen.
  const toCard = () => {
    const card = href(agent ? { name: "talk", id: agent } : { name: "talks" });
    if (stack.length > 1 && stack[stack.length - 2] === card) back();
    else navigate(card, { replace: true });
  };
  // A window that cannot hold the chat's 360 px, its line and the inspector's 320 px shows the report alone in the
  // narrow screen's sheet over this screen, which stays as it was (lina-app#274); the layout stays wide.
  const inspected = report && inspector.fits ? report : null;
  const sheeted = report && !inspector.fits ? report : null;
  const drag = useSheetDrag(toCard, sheeted ? sheeted.id : "");
  return (
    <div class="split is-talk" data-layout="wide" data-tab="talk" data-lina-mode={WORK_ONLY ? "work" : "full"}>
      <aside class="sidebar">
        <Sidebar current={route} />
      </aside>
      <div class="content">
        <header class="toolbar">
          <div class="toolbar-title">
            {agent ? (
              <TalkHead agent={agent} />
            ) : (
              <ToolbarName title={titleOf(windowRoute, model, store)} />
            )}
            <Freshness />
          </div>
          <div class="toolbar-tools">
            <InstallLabel />
            <Bell />
          </div>
        </header>
        <div class="talk-panes" data-testid="panes" ref={panes} style={inspected ? { "--inspector": `${inspector.width}px` } : undefined}>
          <section class="pane talk-pane" aria-label={titleOf(windowRoute, model, store)}>
            {agent ? <AgentTalk key={agent} agent={agent} card={route.name === "talk" ? route.card : undefined} /> : <NoChat />}
          </section>
          {inspected ? (
            // The inspector (lina-app#50): the report beside the conversation, resizable and closeable; a second report
            // replaces its content.
            <aside class="pane card-pane is-report" aria-label={titleOf(inspected, model, store)} data-testid="report-inspector">
              {inspector.handle}
              <ReportView key={inspected.id} id={inspected.id} version={inspected.version} onClose={toCard} />
            </aside>
          ) : frame && !report ? (
            <aside key={href(frame)} class="pane card-pane is-goal" aria-label={titleOf(frame, model, store)} data-testid="card-pane">
              <button type="button" class="back card-back" onClick={toCard} data-testid="back">
                <BackIcon />
                <span class="one-line">{agent ? W.close : W.talk}</span>
              </button>
              <PanelFrame route={frame} />
            </aside>
          ) : null}
        </div>
      </div>
      {sheeted ? (
        <FrameSheet label={titleOf(sheeted, model, store)} drag={drag} onClose={toCard}>
          <ReportView key={sheeted.id} id={sheeted.id} version={sheeted.version} onEscape={toCard} />
        </FrameSheet>
      ) : null}
    </div>
  );
}

function WideShell({ route, stack, scroll }: { route: Route; stack: readonly string[]; scroll: Readonly<Record<string, number>> }) {
  const { model, store } = useApp();
  // A detail opened from a list or another screen stands beside that screen and keeps its area.
  const frame = isFrame(route) ? route : null;
  const base = baseOf(route, stack);
  const tab = tabOf(base);
  const listRoute: Route = base.name === "home" ? { name: "todos" } : isList(base) ? base : (lastListIn(stack, tab) ?? defaultListFor(base));
  const detailRoute = frame ?? (isList(route) || route.name === "home" ? null : route);
  // The to-do list's panel stands beside the list, which stays as it is: its scroll is the list's own (lina-app#295).
  const panel = !frame && listRoute.name === "todos" ? (listRoute.panel ?? null) : null;
  const listRef = useRef<HTMLElement>(null);
  const detailRef = useRef<HTMLElement>(null);
  const listKey = listRoute.name === "todos" ? href({ name: "todos" }) : href(listRoute);
  useScrollKeeping({ list: listRef, detail: detailRef }, { list: listKey, detail: detailRoute ? href(detailRoute) : panel ? href(listRoute) : "", main: "" }, scroll);
  return (
    <div class="split" data-layout="wide" data-lina-mode={WORK_ONLY ? "work" : "full"}>
      <aside class="sidebar">
        <Sidebar current={listRoute} />
      </aside>
      <div class="content">
        <header class="toolbar">
          <div class="toolbar-title">
            <ToolbarName title={titleOf(listRoute, model, store)} />
            <Freshness />
          </div>
          <div class="toolbar-tools">
            <InstallLabel />
            <Bell />
          </div>
        </header>
        <div class={detailRoute ? "panes" : panel ? "talk-panes" : "panes is-folded"} data-testid="panes">
          <section class="pane list-pane" ref={listRef} aria-label={titleOf(listRoute, model, store)}>
            <Screen route={listRoute} />
          </section>
          {detailRoute ? (
            <section class="pane detail-pane" ref={detailRef} aria-label={titleOf(detailRoute, model, store)} data-testid="detail-pane">
              {frame ? <PanelFrame route={frame} /> : <Screen route={detailRoute} />}
            </section>
          ) : panel ? (
            <aside class="pane card-pane detail-pane todo-panel" aria-label={titleOf(panel.kind === "chat" ? { name: "talk", id: panel.agent } : { name: "goal", id: panel.id }, model, store)} data-testid="todo-panel">
              <TodoPanelHead panel={panel} />
              <section class="todo-panel-body" ref={detailRef}>
                <TodoPanelBody panel={panel} />
              </section>
            </aside>
          ) : null}
        </div>
      </div>
    </div>
  );
}

function PhoneShell({ route, stack, scroll }: { route: Route; stack: readonly string[]; scroll: Readonly<Record<string, number>> }) {
  const { model, store } = useApp();
  const mainRef = useRef<HTMLElement>(null);
  const sheetRef = useRef<HTMLDivElement>(null);
  // A detail is a sheet rising over the screen it was opened from (lina-app#142): that screen stays drawn under it,
  // with its own back, title and scroll; closing the sheet is one step back.
  const sheet = isFrame(route) ? route : null;
  const screen = baseOf(route, stack);
  const below = stack.slice(0, sheet ? -1 : stack.length);
  while (sheet && below.length && isFrame(parse(below[below.length - 1]))) below.splice(-1);
  const screenStack = below.length ? below : [href(screen)];
  // The scroll comes from the history entry the router read for this screen, not from whatever entry is current
  // when the swap finally renders.
  // The window opened at a card (`?card=`) is the same window: it keeps the scroll that brought the card into view.
  const mainKey = href(screen.name === "talk" && screen.card ? { name: "talk", id: screen.id } : screen);
  useScrollKeeping({ main: mainRef, detail: sheetRef }, { list: "", detail: sheet ? href(sheet) : "", main: mainKey }, scroll);
  const first = firstChat(model, store.get("settings")?.lina_agent);
  const parent = parentOf(screen, screenStack, WORK_ONLY ? { name: "todos" } : first ? { name: "talk", id: first } : { name: "talks" });
  // The work-only to-do list, and before a chat opens: no back control. A panel is a step of its own.
  const isRoot = WORK_ONLY ? screen.name === "todos" && !screen.panel : screen.name === "talks";
  const large = isRoot || isList(screen);
  // An agent's 대화 window has a chat app's bar: the menu, the agent's mark and name, the chip and the bell (lina-app#191).
  const talkAgent = !sheet && screen.name === "talk" && !screen.goal ? screen.id : null;
  // The to-do list's panel is the whole screen, its head the bar's; back closes it (lina-app#295).
  const panel = !sheet && screen.name === "todos" ? (screen.panel ?? null) : null;
  const goBack = () => {
    if (stack.length > 1) back();
    else navigate(sheet ? screen : parent, { replace: true, direction: sheet ? "none" : "pop" });
  };
  const reportSheet = sheet?.name === "report";
  const drag = useSheetDrag(goBack, sheet?.name === "report" ? sheet.id : "");
  // A chat is a first screen too: its bar holds the menu, so there is no swipe back from it.
  const atRoot = (isRoot || Boolean(talkAgent)) && !sheet;
  const current = useRef({ isRoot: atRoot, goBack, sheet: Boolean(sheet) });
  current.current = { isRoot: atRoot, goBack, sheet: Boolean(sheet) };
  useLayoutEffect(() => {
    const slide = slideMotion();
    // The sheet rises and falls by itself: the screen under it never slides.
    onStackMotion((direction, apply) => (current.current.sheet || isFrame(parse(window.location.hash)) ? void apply() : slide(direction, apply)));
    const unbind = bindSwipeBack({ standalone: () => isStandalone(), atRoot: () => current.current.isRoot, busy: () => stackBusy(), onBack: () => current.current.goBack() });
    return () => {
      onStackMotion(null);
      unbind();
    };
  }, []);
  return (
    <div class="stack" data-layout="phone" data-lina-mode={WORK_ONLY ? "work" : "full"}>
      <header class={talkAgent || panel ? "navbar is-talk" : "navbar"}>
        {panel ? (
          <TodoPanelHead panel={panel} bar />
        ) : talkAgent ? (
          <>
            <MenuButton current={screen} />
            <TalkHead agent={talkAgent} />
          </>
        ) : sheet ? (
          // Back closes the sheet: it reads the screen under it, the one it returns to (the agent from a goal in 대화).
          <button type="button" class="back" onClick={goBack} data-testid="back">
            <BackIcon />
            <span class="one-line">{titleOf(screen, model, store)}</span>
          </button>
        ) : isRoot ? (
          <MenuButton current={WORK_ONLY ? undefined : screen} />
        ) : (
          <button type="button" class="back" onClick={goBack} data-testid="back">
            <BackIcon />
            <span class="one-line">{titleOf(parent, model, store)}</span>
          </button>
        )}
        <div class="toolbar-tools">
          <InstallLabel />
          <Bell />
        </div>
      </header>
      <main class="phone-main" ref={mainRef}>
        {/* A first screen's heading is for a screen reader only (lina-app#193). */}
        {large && !panel ? (
          <h1 class={isRoot ? "visually-hidden" : "large-title"} data-testid="screen-title">
            {titleOf(screen, model, store)}
          </h1>
        ) : null}
        {/* A goal opened in 대화 keeps this window under the sheet, and the sheet's 메시지 is the only one (lina-app#153). */}
        {panel ? <TodoPanelBody panel={panel} /> : <Screen route={screen} field={!(sheet?.name === "talk" && screen.name === "talk")} />}
      </main>
      <footer class="bottombar">
        <span />
        <Freshness />
        <span />
      </footer>
      {sheet ? (
        <FrameSheet label={titleOf(sheet, model, store)} drag={reportSheet ? drag : null} onClose={goBack} body={sheetRef}>
          <Screen key={href(sheet)} route={sheet} />
        </FrameSheet>
      ) : null}
    </div>
  );
}

/**
 * The one detail frame as a sheet rising over the screen it was opened from, which stays under the scrim (lina-app#142):
 * a bar with its grab handle and `닫기`, then the frame. A report's sheet (`drag`) opens at half and drags (lina-app#50).
 */
function FrameSheet({ label, drag, onClose, body, children }: { label: string; drag: ReturnType<typeof useSheetDrag> | null; onClose: () => void; body?: RefObject<HTMLDivElement | null>; children: ComponentChildren }) {
  return (
    <>
      <div class="detail-scrim" aria-hidden="true" onClick={onClose} />
      <section
        class={drag ? "detail-sheet is-report" : "detail-sheet"}
        role="dialog"
        aria-modal="true"
        aria-label={label}
        data-testid="detail-frame"
        data-frame="sheet"
        data-height={drag ? drag.height : undefined}
        style={drag && drag.offset > 0 ? { transform: `translateY(${drag.offset}px)`, transition: "none" } : undefined}
      >
        <div class="detail-sheet-bar" {...(drag ? drag.bar : {})} data-testid={drag ? "report-sheet-bar" : undefined}>
          <span class="detail-sheet-grabber" aria-hidden="true" />
          <button type="button" class="text-button" onClick={onClose} data-testid="frame-close">
            {W.close}
          </button>
        </div>
        <div class="detail-sheet-body" ref={body}>
          {children}
        </div>
      </section>
    </>
  );
}

export function App({ store, pushHost, label = null }: { store: Store; pushHost?: PushHost; label?: AppLabel | null }) {
  const host = useMemo(() => pushHost ?? browserPushHost(), []);
  const version = useStore(store);
  const tick = useClock();
  const now = Math.max(tick, nowSeconds());
  const wide = useWide();
  // Before useNav, which reads the address this may rewrite.
  const opened = useRef<string | null>(null);
  opened.current ??= takeOpened();
  const nav = useNav();
  const minute = Math.floor(now / 60);
  const actions = useActionsFor(store, (match) => host.close(match));
  const settingsEdits = useSettingsEditsFor(store, actions);
  const model = useMemo(() => buildModel({ ...store.input(), pending: actions.pending() }, now), [version, minute, actions.version]);
  const latest = useRef(model);
  latest.current = model;
  const push = usePushFor(store.source, host, store.painted, (request) => {
    navigate(pushHref(latest.current, request));
  });
  const notices = store.get("notices")?.notices;
  useEffect(() => push.tell(notices), [notices]);
  const [kept, setKept] = useState<string | null>(() => (store.source instanceof HttpSource ? readToken() : null));
  const entry = store.source instanceof HttpSource && (kept === null || store.denied);

  // Before the first paint, not after it (lina-app#186): the reads leave while the browser draws the empty screen.
  // Stopping startLive when entry becomes true is this effect's cleanup (lina-app#298).
  useLayoutEffect(() => {
    if (entry) return;
    return startLive(store);
  }, [store, entry]);
  useLayoutEffect(() => {
    if (entry) return;
    store.want(wantsFor(nav.route, store));
  }, [nav.hash, version, entry]);
  useEffect(() => {
    if (nav.route.name !== "settings" && nav.route.name !== "setting") settingsEdits.editRules(false);
  }, [nav.route.name]);
  // A refused token still lets the first paint start push, which then stays unknown. The next token reads the key again.
  useEffect(() => {
    if (entry || push.state !== "unknown") return;
    void push.start();
  }, [entry, push]);

  const first = firstChat(model, store.get("settings")?.lina_agent);
  const settingsPending = store.status("settings") === "pending";
  useEffect(() => {
    if (WORK_ONLY || nav.route.name !== "talks" || !first || settingsPending) return;
    const holding = chatHolding(model, opened.current ?? "");
    // A kept copy can predate the notified card: wait until the stream has caught up before falling back to the first chat.
    if (opened.current && !holding && store.catchingUp) return;
    opened.current = "";
    navigate({ name: "talk", id: holding ?? first }, { replace: true });
  }, [nav.hash, first, settingsPending, version]);

  // The row a closed detail was opened from stays highlighted while its screen is the one shown (lina-app#142).
  const base = baseOf(nav.route, nav.state.stack);
  const stood = useRef<{ base: string; hash: string } | null>(null);
  if (isFrame(nav.route)) stood.current = { base: href(base), hash: nav.hash };
  else if (stood.current && stood.current.base !== nav.hash) stood.current = null;
  const selected = isFrame(nav.route) ? nav.hash : (stood.current?.hash ?? (isList(nav.route) ? null : nav.hash));
  const forgetDevice = store.source instanceof HttpSource ? () => {
    forgetToken();
    setKept(null);
  } : null;
  const context: AppContext = { model, store, now, wide, selected, label, forgetDevice };
  if (entry) return <TokenEntry store={store} onKept={setKept} />;
  return (
    <Ctx.Provider value={context}>
      <ActionsCtx.Provider value={actions}>
        <PushCtx.Provider value={push}>
          <SettingsCtx.Provider value={settingsEdits}>
            {wide && !WORK_ONLY && tabOf(base) === "talk" ? <TalkShell route={base} frame={isFrame(nav.route) ? nav.route : null} stack={nav.state.stack} /> : wide ? <WideShell route={nav.route} stack={nav.state.stack} scroll={nav.state.scroll} /> : <PhoneShell route={nav.route} stack={nav.state.stack} scroll={nav.state.scroll} />}
            <Toast />
            {WORK_ONLY ? null : (
              <>
                <RollbackSheet />
              </>
            )}
          </SettingsCtx.Provider>
        </PushCtx.Provider>
      </ActionsCtx.Provider>
    </Ctx.Provider>
  );
}
