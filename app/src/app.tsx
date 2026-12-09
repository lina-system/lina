import type { ComponentChildren, RefObject } from "preact";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import { HttpSource, type AppLabel } from "./data/http-source";
import { nextSeen, readSeen, writeSeen } from "./data/seen";
import { forgetToken, readToken } from "./data/token";
import { LIVE_SETTLE_MS, startLive } from "./data/live";
import { nowSeconds } from "./data/source";
import { useClock, useStore, type Store, type Want } from "./data/store";
import { buildModel, chatHolding, firstChat, type Model } from "./model";
import { back, baseOf, defaultListFor, href, isFrame, isHiddenInWork, isList, navigate, onSaveScroll, onStackMotion, parse, tabOf, useNav, type Route, type Tab } from "./router";
import { slideMotion } from "./stack-motion";
import { bindSwipeBack, isStandalone, stackBusy } from "./swipe-back";
import { DeskScreen } from "./screens/desk";
import { DeskFileScreen } from "./screens/desk-file";
import { AgentTalk, TalkHead, TalkPanelButton } from "./screens/talk";
import { ItemScreen } from "./screens/details";
import { TodoListScreen, TodoPanelBody, TodoPanelHead } from "./screens/todo-list";
import { RollbackSheet, SettingPage, settingParent, SettingsScreen, settingTitle } from "./screens/settings";
import { AppSidebar, Sidebar } from "./screens/chat-list";
import { Bell } from "./screens/bell";
import { SidePanel } from "./screens/side-panel";
import { conversationItems, reportKey, SETTINGS_HISTORY } from "./api/client";
import { ReportView, useInspectorWidth, useSheetDrag } from "./report/viewer";
import { BackIcon, MenuIcon } from "./ui/icons";
import { Ctx, SeenCtx, useApp, type AppContext } from "./ui/parts";
import { ActionsCtx, useActions, useActionsFor } from "./ui/actions";
import { SettingsCtx, useSettingsEditsFor } from "./ui/settings-edits";
import { SideNavCtx, useSideNav, useSideNavFor } from "./ui/side-nav";
import { InstallLabel } from "./ui/install-label";
import { browserPushHost, type OpenRequest, type PushHost } from "./push";
import { PushCtx, usePushFor } from "./ui/push-row";
import { WORK_ONLY } from "./mode";
import { todoTitle } from "./model/todos";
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

      return W.tabWork;
    case "settings":
    case "todos":
    case "desk":
      return W[route.name];
    case "talks":
      return W.talk;
    case "talk":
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

function itemWants(id: string, store: Store, reports: boolean): Want {
  const item = store.get("item", id);
  return [["item", id], ...(item?.conversation_id ? ([["items", conversationItems(item.conversation_id)]] as const) : []), ...(reports && item?.kind === "task" ? ([["reports", id]] as const) : [])];
}

function wantsFor(route: Route, store: Store): Want {
  if (WORK_ONLY) {

    if (route.name === "goal" || route.name === "item") return itemWants(route.id, store, false);
    if (route.name === "todos" && route.panel?.kind === "detail") return itemWants(route.panel.id, store, false);
    return [];
  }
  switch (route.name) {
    case "talk":

      if (route.side?.kind === "item") return itemWants(route.side.id, store, true);
      return route.side?.kind === "report" ? [["report", reportKey(route.side.id, route.side.version)]] : [];
    case "goal":
    case "item":
      return itemWants(route.id, store, true);
    case "todos": {

      return route.panel?.kind === "detail" ? itemWants(route.panel.id, store, true) : [];
    }
    case "report":
      return [["report", reportKey(route.id, route.version)]];
    case "desk":
    case "file":

      return [["desk"]];
    case "settings":
    case "setting": {
      const want: Want = [["settings"], ["settingsModels"], ["devices"], ["status"], ["settingsHistory", SETTINGS_HISTORY.recent]];
      return route.name === "setting" && route.page === "history" ? [...want, ["settingsHistory", SETTINGS_HISTORY.all]] : want;
    }
    default:
      return [];
  }
}

function Screen({ route }: { route: Route }) {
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
      return <AgentTalk key={route.id} agent={route.id} card={route.card} />;
    case "settings":
      return <SettingsScreen />;
    case "setting":
      return <SettingPage page={route.page} />;
    case "goal":
      return <ItemScreen id={route.id} />;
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

function NoChat() {
  const { model, store } = useApp();
  const none = store.status("items") === "ok" && store.status("agents") === "ok" && !model.agents.length;

  const failed = store.version > 0 && store.unread();
  return (
    <p class="empty" data-testid="no-chat">
      {none || failed ? "" : W.loading}
    </p>
  );
}

function PanelReport({ id, version }: { id: string; version?: number }) {
  const { wide } = useApp();
  const close = () => {
    const stack = (window.history.state as { stack?: readonly string[] } | null)?.stack ?? [];
    if (stack.length > 1) back();
    else navigate(defaultListFor({ name: "report", id }), { replace: true });
  };
  return <ReportView id={id} version={version} onClose={wide ? close : undefined} onEscape={close} />;
}

const STALE_AFTER_S = 30;

const vouchedAt = new WeakMap<Store, number>();

export function Freshness() {
  const { model, store, now, wide } = useApp();

  const current = store.live === "open" && !store.catchingUp && !store.boardFailed && store.lastOk !== null && store.version > 0;
  if (current) vouchedAt.set(store, now);
  const since = Math.max(store.lastOk ?? 0, store.live === "open" ? (vouchedAt.get(store) ?? 0) : 0);
  let line: { text: string; tone: string };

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

  const again = failed && (unread || store.ensuredFailed() || store.status("notices") === "failed");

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

function useDismiss(open: boolean, onClose: () => void, container?: RefObject<HTMLElement | null>) {
  useLayoutEffect(() => {
    if (!open) return;
    const close = (event: Event) => {
      if (event instanceof KeyboardEvent ? event.key === "Escape" : !container?.current?.contains(event.target as Node)) onClose();
    };
    if (container) document.addEventListener("pointerdown", close);
    document.addEventListener("keydown", close);
    return () => {
      if (container) document.removeEventListener("pointerdown", close);
      document.removeEventListener("keydown", close);
    };
  }, [open, onClose]);
}

function MenuButton({ current }: { current?: Route }) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useDismiss(open, () => setOpen(false), ref);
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
          <Sidebar current={current} />
        </div>
      ) : null}
    </div>
  );
}

function ToolbarName({ title }: { title: string }) {
  return (
    <h1 class={title === (WORK_ONLY ? W.tabWork : W.talk) ? "visually-hidden" : "toolbar-name"} data-testid="screen-title">
      {title}
    </h1>
  );
}

function lastListIn(stack: readonly string[], tab: Tab): Route | null {
  for (let index = stack.length - 2; index >= 0; index -= 1) {
    const route = parse(stack[index]);
    if (isList(route) && tabOf(route) === tab) return route;
  }
  return null;
}

function parentOf(route: Route, stack: readonly string[], root: Route): Route {
  if (stack.length > 1) return parse(stack[stack.length - 2]);
  if (route.name === "todos" && route.panel) return { name: "todos" };
  if (isList(route)) return root;
  if (route.name === "setting") return settingParent(route.page);
  return defaultListFor(route);
}

type Pane = RefObject<HTMLElement | null>;
type Panes = { list?: Pane; detail?: Pane; main?: Pane };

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

function PanelFrame({ route }: { route: Route }) {
  return (
    <div class="detail-frame" data-testid="detail-frame" data-frame="panel">
      {/* One record's screen at a time: a draft, a fold or an answer typed for one never shows on the next. */}
      <Screen key={href(route)} route={route} />
    </div>
  );
}

function WideFrame({ route, tab, title, titleNode, tools, panesRef, panesClass, panesStyle, children, after }: { route: Route; tab?: string; title?: ComponentChildren; titleNode?: ComponentChildren; tools?: ComponentChildren; panesRef?: RefObject<HTMLDivElement | null>; panesClass: string; panesStyle?: Record<string, string>; children: ComponentChildren; after?: ComponentChildren }) {
  return (
    <div class={`split${tab === "talk" ? " is-talk" : ""}`} data-layout="wide" data-tab={tab} data-lina-mode={WORK_ONLY ? "work" : "full"}>
      <aside class="sidebar"><Sidebar current={route} /></aside>
      <div class="content">
        <header class="toolbar">
          <div class="toolbar-title">
            {titleNode ?? <ToolbarName title={String(title ?? "")} />}
            <Freshness />
          </div>
          <div class="toolbar-tools">
            <InstallLabel />
            {tools}
          </div>
        </header>
        <div class={panesClass} data-testid="panes" ref={panesRef} style={panesStyle}>
          {children}
        </div>
      </div>
      {after}
    </div>
  );
}

function TalkShell({ route }: { route: Route }) {
  const { model, store } = useApp();
  const side = useSideNav();
  const agent = route.name === "talk" ? route.id : null;
  const panes = useRef<HTMLDivElement>(null);
  const inspector = useInspectorWidth(panes);
  const open = agent !== null && side.stackOf(agent).length > 0;
  const drag = useSheetDrag(() => agent !== null && side.close(agent), open && !inspector.fits && agent ? agent : "");
  const title = titleOf(route, model, store);
  return (
    <WideFrame
      route={route}
      tab="talk"
      titleNode={agent ? <TalkHead agent={agent} /> : <ToolbarName title={title} />}
      tools={agent ? <TalkPanelButton agent={agent} /> : null}
      panesRef={panes}
      panesClass="talk-panes"
      panesStyle={open && inspector.fits ? { "--inspector": `${inspector.width}px` } : undefined}
      after={agent && open && !inspector.fits ? <SidePanel agent={agent} form="sheet" drag={drag} /> : null}
    >
      <section class="pane talk-pane" aria-label={title}>
        {agent ? <AgentTalk key={agent} agent={agent} card={route.name === "talk" ? route.card : undefined} /> : <NoChat />}
      </section>
      {agent && open && inspector.fits ? <SidePanel agent={agent} form="aside" handle={inspector.handle} /> : null}
    </WideFrame>
  );
}

function WideShell({ route, stack, scroll }: { route: Route; stack: readonly string[]; scroll: Readonly<Record<string, number>> }) {
  const { model, store } = useApp();

  const frame = isFrame(route) ? route : null;
  const base = baseOf(route, stack);
  const tab = tabOf(base);
  const listRoute: Route = base.name === "home" ? { name: "todos" } : isList(base) ? base : (lastListIn(stack, tab) ?? defaultListFor(base));
  const detailRoute = frame ?? (isList(route) || route.name === "home" ? null : route);

  const panel = !frame && listRoute.name === "todos" ? (listRoute.panel ?? null) : null;
  const listRef = useRef<HTMLElement>(null);
  const detailRef = useRef<HTMLElement>(null);
  const listKey = listRoute.name === "todos" ? href({ name: "todos" }) : href(listRoute);
  useScrollKeeping({ list: listRef, detail: detailRef }, { list: listKey, detail: detailRoute ? href(detailRoute) : panel ? href(listRoute) : "", main: "" }, scroll);
  return (
    <WideFrame
      route={listRoute}
      title={titleOf(listRoute, model, store)}
      tools={WORK_ONLY ? <Bell /> : null}
      panesClass={detailRoute ? "panes" : panel ? "talk-panes" : "panes is-folded"}
    >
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
    </WideFrame>
  );
}

function PhoneShell({ route, stack, scroll }: { route: Route; stack: readonly string[]; scroll: Readonly<Record<string, number>> }) {
  const { model, store } = useApp();
  const side = useSideNav();
  const mainRef = useRef<HTMLElement>(null);
  const sheetRef = useRef<HTMLDivElement>(null);

  const sheet = isFrame(route) ? route : null;
  const screen = baseOf(route, stack);
  const below = stack.slice(0, sheet ? -1 : stack.length);
  while (sheet && below.length && isFrame(parse(below[below.length - 1]))) below.splice(-1);
  const screenStack = below.length ? below : [href(screen)];

  const mainKey = href(screen.name === "talk" ? { name: "talk", id: screen.id } : screen);
  useScrollKeeping({ main: mainRef, detail: sheetRef }, { list: "", detail: sheet ? href(sheet) : "", main: mainKey }, scroll);
  const parent = parentOf(screen, screenStack, WORK_ONLY ? { name: "todos" } : { name: "talks" });

  const isRoot = WORK_ONLY ? screen.name === "todos" && !screen.panel : screen.name === "talks";
  const large = isRoot || isList(screen);

  const chatList = !WORK_ONLY && screen.name === "talks";

  const talkAgent = !sheet && screen.name === "talk" ? screen.id : null;
  const sideOpen = talkAgent !== null && side.stackOf(talkAgent).length > 0;

  const panel = !sheet && screen.name === "todos" ? (screen.panel ?? null) : null;

  const toList = (steps: number) => {
    const entry = stack[stack.length - 1 - steps];
    if (entry !== undefined && parse(entry).name === "talks") {
      if (steps === 1) back();
      else window.history.go(-steps);
    } else navigate({ name: "talks" }, { replace: true, direction: "pop" });
  };
  const goBack = () => {

    if (talkAgent !== null) return sideOpen ? side.close(talkAgent) : toList(1);
    if (stack.length > 1) back();
    else navigate(sheet ? screen : parent, { replace: true, direction: sheet ? "none" : "pop" });
  };
  const reportSheet = sheet?.name === "report";
  const drag = useSheetDrag(goBack, sheet?.name === "report" ? sheet.id : "");
  const sideDrag = useSheetDrag(() => talkAgent !== null && side.close(talkAgent), sideOpen && talkAgent ? talkAgent : "");
  const atRoot = isRoot && !sheet;
  const current = useRef({ isRoot: atRoot, goBack, sheet: Boolean(sheet), talk: talkAgent });
  current.current = { isRoot: atRoot, goBack, sheet: Boolean(sheet), talk: talkAgent };
  useLayoutEffect(() => {
    const slide = slideMotion();

    onStackMotion((direction, apply) => {
      const next = parse(window.location.hash);
      const same = current.current.talk !== null && next.name === "talk" && next.id === current.current.talk;
      return current.current.sheet || isFrame(next) || same ? void apply() : slide(direction, apply);
    });
    const unbind = bindSwipeBack({ standalone: () => isStandalone(), atRoot: () => current.current.isRoot, busy: () => stackBusy(), onBack: () => current.current.goBack() });
    return () => {
      onStackMotion(null);
      unbind();
    };
  }, []);
  return (
    <div class="stack" data-layout="phone" data-lina-mode={WORK_ONLY ? "work" : "full"} data-side={sideOpen ? sideDrag.height : undefined}>
      {chatList ? null : (
        <header class={talkAgent || panel ? "navbar is-talk" : "navbar"}>
          {panel ? (
            <TodoPanelHead panel={panel} bar />
          ) : talkAgent ? (
            <>
              <button type="button" class="tool chat-back" aria-label={W.back} onClick={() => toList(sideOpen ? 2 : 1)} data-testid="chat-back"><BackIcon /></button>
              <TalkHead agent={talkAgent} />
            </>
          ) : isRoot && !sheet ? (
            <MenuButton current={WORK_ONLY ? undefined : screen} />
          ) : (
            <button type="button" class="back" onClick={goBack} data-testid="back">
              <BackIcon />
              <span class="one-line">{titleOf(sheet ? screen : parent, model, store)}</span>
            </button>
          )}
          <div class="toolbar-tools">
            <InstallLabel />
            {talkAgent ? <TalkPanelButton agent={talkAgent} /> : null}
            {WORK_ONLY ? <Bell /> : null}
          </div>
        </header>
      )}
      <main class="phone-main" ref={mainRef}>
        {large && !panel ? <h1 class={isRoot ? "visually-hidden" : "large-title"} data-testid="screen-title">{titleOf(screen, model, store)}</h1> : null}
        {panel ? <TodoPanelBody panel={panel} /> : chatList ? <AppSidebar current={screen} /> : <Screen route={screen} />}
      </main>
      <footer class="bottombar"><span /><Freshness /><span /></footer>
      {sheet ? <FrameSheet label={titleOf(sheet, model, store)} drag={reportSheet ? drag : null} onClose={goBack} body={sheetRef}><Screen key={href(sheet)} route={sheet} /></FrameSheet> : null}
      {talkAgent && sideOpen ? <SidePanel agent={talkAgent} form="sheet" drag={sideDrag} /> : null}
    </div>
  );
}

function FrameSheet({ label, drag, onClose, body, children }: { label: string; drag: ReturnType<typeof useSheetDrag> | null; onClose: () => void; body?: RefObject<HTMLDivElement | null>; children: ComponentChildren }) {
  return (
    <>
      <div class="detail-scrim" aria-hidden="true" onClick={onClose} />
      <section class={drag ? "detail-sheet is-report" : "detail-sheet"} role="dialog" aria-modal="true" aria-label={label} data-testid="detail-frame" data-frame="sheet" data-height={drag ? drag.height : undefined} style={drag && drag.offset > 0 ? { transform: `translateY(${drag.offset}px)`, transition: "none" } : undefined}>
        <div class="detail-sheet-bar" {...(drag ? drag.bar : {})} data-testid={drag ? "report-sheet-bar" : undefined}>
          <span class="detail-sheet-grabber" aria-hidden="true" />
          <button type="button" class="text-button" onClick={onClose} data-testid="frame-close">{W.close}</button>
        </div>
        <div class="detail-sheet-body" ref={body}>{children}</div>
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

  const opened = useRef<string | null>(null);
  opened.current ??= takeOpened();
  const nav = useNav();
  const minute = Math.floor(now / 60);
  const actions = useActionsFor(store, (match) => host.close(match));
  const settingsEdits = useSettingsEditsFor(store, actions);

  const [seen, setSeen] = useState(readSeen);

  const shown = nav.route.name === "talk" ? nav.route.id : nav.route.name === "todos" && nav.route.panel?.kind === "chat" ? nav.route.panel.agent : null;
  const shownAt = (shown ? store.get("agents")?.agents.find((each) => each.id === shown)?.last_message_at : undefined) ?? null;

  const [drawn, setDrawn] = useState<string | null>(null);
  const screenChat = useRef(shown);
  screenChat.current = shown;
  const drew = useCallback((agent: string) => {
    if (agent === screenChat.current) setDrawn(agent);
  }, []);
  useEffect(() => setDrawn(null), [shown]);
  useEffect(() => {
    const next = nextSeen(seen, shown, shownAt, drawn === shown);
    if (next === seen) return;
    writeSeen(next);
    setSeen(next);
  }, [shown, shownAt, seen, drawn]);
  const model = useMemo(
    () => buildModel({ ...store.input(), pending: actions.pending(), seen: shown && shownAt !== null ? new Map(seen).set(shown, shownAt) : seen }, now),
    [version, minute, actions.version, seen, shown, shownAt],
  );
  const latest = useRef(model);
  latest.current = model;
  const push = usePushFor(store.source, host, store.painted, (request) => {
    navigate(pushHref(latest.current, request));
  });
  const notices = store.get("notices")?.notices;
  useEffect(() => push.tell(notices), [notices]);
  const [kept, setKept] = useState<string | null>(() => (store.source instanceof HttpSource ? readToken() : null));
  const entry = store.source instanceof HttpSource && (kept === null || store.denied);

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

  useEffect(() => {
    if (entry || push.state !== "unknown") return;
    void push.start();
  }, [entry, push]);

  const first = firstChat(model, store.get("settings")?.lina_agent);
  const settingsPending = store.status("settings") === "pending";

  useEffect(() => {
    if (WORK_ONLY || nav.route.name !== "talks" || !first || settingsPending || (!wide && !opened.current)) return;
    const holding = chatHolding(model, opened.current ?? "");

    if (opened.current && !holding && store.catchingUp) return;
    opened.current = "";
    const agent = holding ?? (wide ? first : null);
    if (agent) navigate({ name: "talk", id: agent }, { replace: true });
  }, [nav.hash, first, settingsPending, version, wide]);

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
  const sideNav = useSideNavFor(nav.route, nav.state.stack);
  if (entry) return <TokenEntry store={store} onKept={setKept} />;
  return (
    <Ctx.Provider value={context}>
      <ActionsCtx.Provider value={actions}>
        <PushCtx.Provider value={push}>
          <SettingsCtx.Provider value={settingsEdits}>
            <SideNavCtx.Provider value={sideNav}>
              <SeenCtx.Provider value={drew}>
                {wide && !WORK_ONLY && tabOf(base) === "talk" && !isFrame(nav.route) ? <TalkShell route={nav.route} /> : wide ? <WideShell route={nav.route} stack={nav.state.stack} scroll={nav.state.scroll} /> : <PhoneShell route={nav.route} stack={nav.state.stack} scroll={nav.state.scroll} />}
              </SeenCtx.Provider>
            </SideNavCtx.Provider>
            <Toast />
            {WORK_ONLY ? null : <RollbackSheet />}
          </SettingsCtx.Provider>
        </PushCtx.Provider>
      </ActionsCtx.Provider>
    </Ctx.Provider>
  );
}
