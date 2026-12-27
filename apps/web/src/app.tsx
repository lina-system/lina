import type { ComponentChildren, RefObject } from "preact";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import { agentFinalItems, conversationItems, reportKey, SETTINGS_HISTORY } from "../../client/src/api/client";
import { HttpSource, type AppLabel } from "../../client/src/data/http-source";
import { LIVE_SETTLE_MS, startLive } from "../../client/src/data/live";
import { nextSeen, readSeen, writeSeen } from "./data/seen";
import { nowSeconds } from "../../client/src/data/source";
import { useClock, useStore, type Store, type Want } from "../../client/src/data/store";
import { forgetToken, readToken } from "../../client/src/data/token";
import { clearKeptDrafts, reloadKeepingDrafts } from "./kept-drafts";
import { WORK_ONLY } from "./mode";
import { PairEntry } from "./pair-entry";
import { currentPairCode, usePairCode } from "./pair-link";
import { buildModel, firstChat, type Model } from "../../client/src/model";
import { sideToUpdate } from "../../client/src/model/core-version";
import { itemAgent } from "../../client/src/model/items";
import { heldQuestion, todoTitle } from "../../client/src/model/todos";
import { browserPushHost, Outgoing, type OpenRequest, type PushHost } from "./push";
import { shareSession } from "./pwa";
import { ReportView, useInspectorWidth } from "./report/viewer";
import { activeTab, back, baseOf, claimPaths, defaultListFor, forgetPaths, href, isFrame, isHiddenInWork, isList, currentPath, homeList, tabRoot, todosTab, navigate, onSaveScroll, onStackMotion, pageOf, parse, tabOf, useNav, type Route, type Tab } from "./router";
import { Bell } from "./screens/bell";
import { AppSidebar, SearchButton, SearchLayer, Sidebar } from "./screens/chat-list";
import { GoalList, GoalStrip, GoalNavigation, useGoalNavigation, useGoals } from "./screens/goal-list";
import { clearGoalDrafts, GoalThread, ThreadHead } from "./screens/goal-thread";
import { FeedScreen, FeedArticle, FeedTool } from "./screens/feed";
import { ScenarioCatalog, ScenarioDetail } from "./screens/scenarios";
import { MeScreen } from "./screens/destinations";
import { DeskScreen, forgetPins } from "./screens/desk";
import { DeskFileScreen } from "./screens/desk-file";
import { clearFileEdits, hasUnsavedEdit } from "./screens/desk-versions";
import { clearViewDrafts } from "./views/view";
import { ViewRoute } from "./views/view-route";
import { forgetToolPins } from "./views/tool-pins";
import { FrameClose, ItemScreen } from "./screens/details";
import { ResultScreen } from "./screens/results";
import { NodesScreen } from "./screens/nodes";
import { SettingPage, settingParent, SettingsScreen, settingTitle } from "./screens/settings";
import { inSettings } from "./screens/settings/find";
import { settingAncestors } from "./screens/settings/pages";
import { HeaderSlot, SettingsColumn } from "./screens/settings/shell";
import { SidePanel, useReturnFocus } from "./screens/side-panel";
import { AgentTalk, claimKeptWords, clearPreviews, clearTalkDrafts, TalkHead, TalkPanelButton } from "./screens/talk";
import { TodoListScreen, TodoPanelBody, TodoPanelHead } from "./screens/todo-list";
import { captureScroll, phoneRegions, restoreScroll } from "./ui/canon/phone-stack";
import { slideMotion } from "./stack-motion";
import { DeviceLimits, TokenEntry } from "./token-entry";
import { APP_VERSION } from "./version";
import { ActionsCtx, useActions, useActionsFor } from "./ui/actions";
import { BackIcon, WarningIcon } from "./ui/icons";
import { PageHeader } from "./ui/page-header";
import { InstallLabel } from "./ui/install-label";
import { Ctx, OutgoingCtx, SeenCtx, useApp, useMedia, type AppContext } from "./ui/parts";
import { PushCtx, usePushFor } from "./ui/push-row";
import { SettingsCtx, useSettingsEditsFor } from "./ui/settings-edits";
import { ConnectionStatus } from "./ui/connection-banner";
import { SideNavCtx, useSideNav, useSideNavFor } from "./ui/side-nav";
import { UpdateOffer } from "./ui/update-offer";
import { FEED_WORD, REPORT_WORD, SEP, W, VIEW_WORD, WORK_GROUP } from "../../client/src/words";

export const WIDE_QUERY = "(min-width: 900px)";
// Under this width the full list leaves a chat and its panel less than their floors, so the list gives way to its strip.
const SQUEEZED_QUERY = "(max-width: 1042.98px)";
const useWide = () => useMedia(WIDE_QUERY, window.innerWidth >= 900);

export function titleOf(route: Route, model: Model, store: Store): string {
  switch (route.name) {
    case "home": return W.tabWork;
    case "todos": return route.panel?.kind === "detail" ? titleOf({ name: "item", id: route.panel.id }, model, store) : WORK_ONLY ? W.todos : WORK_GROUP.todo;
    case "settings": case "desk": case "nodes": return W[route.name];
    case "threads": return W.goals;
    case "thread": return model.items.get(route.id)?.title ?? W.goals;
    case "talks": return W.home;
    case "feed": case "article": return W.feed;
    case "scenario": case "scenarios": return W.scenarios;
    case "talk": return model.names.get(route.id) ?? W.talk;
    case "setting": return route.page === "me" ? W.me : route.page === "device" ? W.nodes : settingTitle(route.page, store.get("settings")?.settings, model.names);
    case "goal": case "item": {
      const item = store.get("item", route.id) ?? model.items.get(route.id);
      if (!item) return route.name === "goal" ? W.goals : W.todo;
      if (heldQuestion(item)) return W.ask;
      const goal = item.goal_id ? (store.get("item", item.goal_id)?.title ?? model.items.get(item.goal_id)?.title) : undefined;
      return todoTitle(item, goal);
    }
    case "report": return store.get("report", reportKey(route.id, route.version))?.title ?? store.get("report", route.id)?.title ?? REPORT_WORD.report;
    case "file": case "result": return route.path.slice(route.path.lastIndexOf("/") + 1);
    case "view": return VIEW_WORD.view;
  }
}

function itemWants(id: string, store: Store): Want {
  const item = store.get("item", id);
  return [
    ["item", id],
    ...(item?.kind === "todo" && item.task_id ? ([["item", item.task_id]] as const) : []),
    ...(item?.conversation_id ? ([["items", conversationItems(item.conversation_id)]] as const) : []),
    ...(!WORK_ONLY && (item?.kind === "task" || item?.kind === "goal") ? ([["reports", id]] as const) : []),
    ...(item?.kind === "task" ? ([["previews"]] as const) : []),
  ];
}

function wantsFor(route: Route, store: Store): Want {
  if (route.name === "goal" || route.name === "item") return itemWants(route.id, store);
  if (route.name === "thread") {
    // The goals linked to this one stand at its thread's end, and the lists may not hold a finished one.
    const item = store.get("item", route.id), linked = item?.kind === "goal" ? [item.goal.follows, ...item.goal.followed_by] : [];
    return [...itemWants(route.id, store), ["automations", route.agent], ...linked.flatMap((id) => (id ? [["item", id] as const] : []))];
  }
  if (route.name === "todos" && route.panel?.kind === "detail") return itemWants(route.panel.id, store);
  if (WORK_ONLY) return [];
  if (route.name === "talks" && route.card) return [["item", route.card]];
  if (route.name === "talk" && route.side?.kind === "agent") return [["items", agentFinalItems(route.id)], ["automations", route.id]];
  if (route.name === "talk" && (route.side?.kind === "automations" || route.side?.kind === "automation")) return [["automations", route.id]];
  if (route.name === "talk") {
    // The card a chat opens at is drawn from its item, which the lists may not hold (lina#33).
    const card: Want = route.card ? [["item", route.card]] : [];
    return [...(route.side?.kind === "item" ? itemWants(route.side.id, store) : route.side?.kind === "report" ? [["report", reportKey(route.side.id, route.side.version)] as const] : []), ...card];
  }
  if (route.name === "report") return [["report", reportKey(route.id, route.version)]];
  if (route.name === "desk" || route.name === "file" || route.name === "view") return [["desk"]];
  if (route.name === "nodes") return [["settings"], ["devices"]];
  if (route.name === "settings" || route.name === "setting") {
    const paired: Want = route.name === "setting" && route.page === "devices" ? [["pairings"]] : [];
    const want: Want = [["settings"], ["settingsModels"], ["quota"], ["agentUsage"], ["connections"], ["devices"], ["status"], ["settingsHistory", SETTINGS_HISTORY.recent], ...paired];
    return route.name === "setting" && route.page === "history" ? [...want, ["settingsHistory", SETTINGS_HISTORY.all]] : want;
  }
  return [];
}

function Screen({ route }: { route: Route }) {
  if (WORK_ONLY && (route.name === "talks" || route.name === "talk" || route.name === "settings" || route.name === "setting" || route.name === "report")) return <TodoListScreen />;
  switch (route.name) {
    case "home": case "todos": return <TodoListScreen />;
    case "talks": case "threads": return <GoalList route={route} />;
    case "thread": return <GoalThread key={href({ ...route, talk: undefined })} route={route} />;
    case "feed": return <FeedScreen view={route.view} />;
    case "article": return <FeedArticle id={route.id} />;
    case "scenarios": return <ScenarioCatalog />;
    case "scenario": return <ScenarioDetail id={route.id} />;
    case "desk": return <DeskScreen />;
    case "nodes": return <NodesScreen />;
    case "talk": return <AgentTalk key={route.id} agent={route.id} card={route.card} message={route.message} />;
    case "settings": return <SettingsScreen />;
    case "setting": return route.page === "me" ? <MeScreen /> : route.page === "device" ? <NodesScreen /> : <SettingPage page={route.page} />;
    case "goal": case "item": return <ItemScreen id={route.id} />;
    case "report": return <PanelReport id={route.id} version={route.version} />;
    case "file": return <DeskFileScreen key={href(route)} repo={route.repo} path={route.path} commit={route.commit} read={(s) => s.deskFile(route.repo, route.path, route.commit)} />;
    case "result": return <ResultScreen run={route.run} path={route.path} />;
    case "view": return <ViewRoute key={route.id} id={route.id} />;
  }
}

function NoChat() {
  const { model, store } = useApp(), none = store.status("items") === "ok" && store.status("agents") === "ok" && !model.agents.length;
  return <p class="empty" data-testid="no-chat">{none || (store.version > 0 && store.unread()) ? "" : W.loading}</p>;
}

function PanelReport({ id, version }: { id: string; version?: number }) {
  const { wide } = useApp(), close = () => {
    const stack = currentPath();
    if (stack.length > 1) back(); else navigate(defaultListFor({ name: "report", id }), { replace: true });
  };
  return <ReportView id={id} version={version} onClose={wide ? close : undefined} onEscape={close} head={wide} />;
}

const STALE_AFTER_S = 30, vouchedAt = new WeakMap<Store, number>();
export function Freshness() {
  const { model, store, now, wide } = useApp();
  const current = store.live === "open" && !store.catchingUp && !store.boardFailed && store.lastOk !== null && store.version > 0;
  if (current) vouchedAt.set(store, now);
  const since = Math.max(store.lastOk ?? 0, store.live === "open" ? (vouchedAt.get(store) ?? 0) : 0), unread = store.version > 0 && store.unread();
  let line = { text: "", tone: "" };
  if (store.offline || store.denied) line = { text: W.offline, tone: "is-red" };
  else if (!unread) {
    if (store.lastOk === null || store.version === 0) line = { text: W.loading, tone: "" };
    // A stream that was never open has nothing late yet (lina-app#172, lina-app#199, lina-app#187).
    else if (store.live === "connecting" && !store.catchingUp) line = { text: !wide && now - store.lastOk < LIVE_SETTLE_MS / 1000 ? "" : W.connecting, tone: "" };
    else if (!current) line = { text: store.live === "down" || now - since > STALE_AFTER_S ? W.stale : W.fresh(Math.max(0, Math.floor(now - since))), tone: "" };
  }
  const failed = !store.offline && model.errors.length > 0, again = failed && (unread || store.ensuredFailed() || store.status("notices") === "failed");
  return (
    <span class="freshness" data-testid="freshness" data-quiet={line.text || failed ? undefined : ""} style={again ? { display: "flex", alignItems: "baseline", justifyContent: wide ? "flex-start" : "center", minWidth: 0 } : undefined}>
      <span class={line.tone} data-testid="freshness-line">{line.text}</span>
      {failed ? <span class="is-orange" data-testid="read-failed" style={again ? { overflow: "hidden", textOverflow: "ellipsis", minWidth: 0 } : undefined}>{`${line.text ? SEP : ""}${W.readFailed()}`}</span> : null}
      {again ? <button type="button" class="text-button" style={{ flex: "none" }} onClick={() => void store.readFailed()} data-testid="read-again">{W.retry}</button> : null}
    </span>
  );
}

function VersionNotice() {
  const { store } = useApp(), update = sideToUpdate(APP_VERSION, store.get("status")?.core_version);
  return update ? <div class="version-notice" role="status" data-testid="version-notice"><p class="notice-banner"><WarningIcon /><span>{W.updateNeeded[update]}</span></p></div> : null;
}

export function pushHref(model: Model, request: OpenRequest): string {
  if (!WORK_ONLY) return request.hash;
  if (request.kind === "reply") { const item = model.items.get(request.target); return item ? href({ name: item.kind === "goal" ? "goal" : "item", id: request.target }) : href({ name: "todos" }); }
  if (request.kind === "ask" || request.kind === "blocked" || request.kind === "question" || isHiddenInWork(parse(request.hash, false).name)) return href({ name: "todos" });
  return request.hash;
}

// The chat that holds an item's card (lina#33), read from the store as it is now, not from the model of the last render:
// the lists or the item's own read may land between the two, and a stale model would send the card to no chat.
function chatOf(store: Store, id: string): string | null {
  const item = store.item(id), agent = item ? itemAgent(item) : null;
  return agent !== null && (store.get("agents")?.agents ?? []).some((a) => a.id === agent) ? agent : null;
}

// The list of what waits on the person, opened from a notice with no item of its own, starts at its first row, which
// takes the focus; the address then drops the mark so going back to it is the plain list.
function openFirstRow(): boolean {
  const list = document.querySelector<HTMLElement>("[data-testid=screen-todos]");
  if (!list) return false;
  const pane = list.closest<HTMLElement>(".pane, .phone-main");
  if (pane) pane.scrollTop = 0;
  list.querySelector<HTMLElement>(".todo-row .row-button")?.focus({ preventScroll: true });
  return true;
}

/** For a screen that came back without the button that had the focus. A field that takes the focus by itself keeps it. */
function focusHeading(): void {
  if (document.activeElement !== document.body) return;
  const free = (tag: string) => [...document.querySelectorAll<HTMLElement>(tag)].find((each) => !each.closest("[inert]")), heading = free("h1") ?? free("h2");
  if (!heading) return;
  heading.tabIndex = -1;
  // The next screen may reuse the element, and a click on a heading is not meant to focus it.
  heading.addEventListener("blur", () => heading.removeAttribute("tabindex"), { once: true });
  heading.focus({ preventScroll: true });
}

export function Toast() {
  const actions = useActions(), toast = actions.toast;
  return (
    <div class="toast-slot" aria-live="polite">
      {toast ? <div class="toast" role="status" data-testid="toast" key={toast.id}><span>{toast.text}</span>{toast.onUndo ? <button type="button" class="toast-undo" onClick={() => actions.undoToast()}>{W.undo}</button> : null}</div> : <DeviceLimits />}
      <UpdateOffer covered={toast !== null} />
    </div>
  );
}

const ToolbarName = ({ title }: { title: string }) => <h1 class={title === (WORK_ONLY ? W.tabWork : W.talk) ? "visually-hidden" : "toolbar-name"} data-testid="screen-title">{title}</h1>;

function lastListIn(stack: readonly string[], tab: Tab): Route | null {
  for (let i = stack.length - 2; i >= 0; i -= 1) { const r = parse(stack[i]); if (isList(r) && tabOf(r) === tab) return r; }
  return null;
}
function parentOf(route: Route, stack: readonly string[]): Route {
  if (stack.length > 1) return parse(stack[stack.length - 2]);
  if (route.name === "settings" || route.name === "nodes" || route.name === "scenarios" || (route.name === "setting" && route.page === "device")) return { name: "setting", page: "me" };
  if (route.name === "thread" && route.talk) return { ...route, talk: undefined };
  if (route.name === "article") return { name: "feed" };
  if (route.name === "scenario") return { name: "scenarios" };
  if (route.name === "todos") return route.panel || WORK_ONLY ? { name: "todos" } : { name: "talks" };
  return route.name === "setting" ? settingParent(route.page) : defaultListFor(route);
}

function PageBack({ stack }: { stack: readonly string[] }) {
  const { model, store, page } = useApp(), side = useSideNav();
  // A wide Home can show the first conversation without pushing it on the tab's path.
  const route = parse(stack[stack.length - 1]);
  if (tabRoot(route) && page !== "compose") return null;
  const parent = parentOf(route, stack), conversation = route.name === "talk" || route.name === "thread";
  const goBack = () => {
    if (route.name === "talk" && route.side && !page) return side.close(route.id);
    if (stack.length > 1) back();
    else navigate(page ? route : parent, { replace: true, direction: "pop" });
  };
  return <button type="button" class="tool chat-back" aria-label={conversation || page === "compose" ? W.back : undefined} onClick={goBack} data-testid={route.name === "talk" ? "chat-back" : "back"}>
    <BackIcon />{!conversation && <span class="visually-hidden">{titleOf(parent, model, store)}</span>}
  </button>;
}

type Pane = RefObject<HTMLElement | null>;
type Panes = { list?: Pane; detail?: Pane; main?: Pane };
function useScrollKeeping(panes: Panes, keys: Record<keyof Panes, string>, saved: Readonly<Record<string, number>>) {
  const previous = useRef<Record<string, string>>({}), paneNames = ["list", "detail", "main"] as const;
  const regions = () => {
    const result: Record<string, HTMLElement> = {};
    for (const name of paneNames) {
      const pane = panes[name]?.current;
      if (pane) result[name] = pane;
    }
    if (result.main) Object.assign(result, phoneRegions(result.main));
    return result;
  };
  onSaveScroll(() => captureScroll(regions()));
  useLayoutEffect(() => {
    const mounted = regions();
    for (const n of paneNames) {
      if (previous.current[n] === keys[n] && saved[n] === undefined) delete mounted[n];
    }
    // A conversation drawn from this device's copy has already gone to its own reading place.
    if (mounted.main?.querySelector("[data-thread-key]")) delete mounted.main;
    restoreScroll(mounted, saved);
    previous.current = { ...keys };
  }, [keys.list, keys.detail, keys.main]);
}

// The control of the new drawing that `el` was in the last one: by its test id, address or name, else by its words.
function twinOf(el: Element): () => HTMLElement | undefined {
  const name = ["data-testid", "href", "aria-label"].find((each) => el.hasAttribute(each)), words = el.textContent;
  const all = () => [...document.querySelectorAll<HTMLElement>(name ? `${el.localName}[${name}=${JSON.stringify(el.getAttribute(name))}]` : el.localName)].filter((each) => name || each.textContent === words);
  const at = all().indexOf(el as HTMLElement);
  return () => all()[at];
}

const READ = ["article", ".agent-talk-turns"];
// The title bar only a wide report has, the tools it holds there, and a diagram that is drawn late, hold words that move the ones after them.
const UNEVEN = ".report-bar, .report-tools, .report-diagram";
function textsIn(root: Element): Text[] {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT), texts: Text[] = [];
  for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) if (!node.parentElement!.closest(UNEVEN)) texts.push(node);
  return texts;
}
/**
 * The words selected in a report, a detail or a chat, by their place in its text. The function selects them again and
 * says whether they were there. `free` takes the focus off a composer that took it as it was drawn.
 */
function selectedWords(): ((free: boolean) => boolean) | null {
  const selection = getSelection();
  if (!selection || selection.isCollapsed) return null;
  const range = selection.getRangeAt(0), at = range.commonAncestorContainer, within = at instanceof Element ? at : at.parentElement;
  const root = READ.find((each) => within?.closest(each));
  if (!root) return null;
  const texts = textsIn(within!.closest(root)!), all = (list: readonly Text[]) => list.map((text) => text.data).join("");
  const length = (of: (text: Text) => number) => texts.reduce((sum, text) => sum + of(text), 0);
  const start = length((text) => (text === range.startContainer ? range.startOffset : range.comparePoint(text, text.length) < 0 ? text.length : 0));
  const end = length((text) => (text === range.endContainer ? range.endOffset : range.comparePoint(text, 0) <= 0 ? text.length : 0));
  const words = all(texts).slice(start, end);
  if (!words) return null;
  return (free) => {
    const next = document.querySelector(root), drawn = next ? textsIn(next) : [], ends: [Text, number][] = [];
    if (all(drawn).slice(start, end) !== words) return false;
    let passed = 0;
    for (const text of drawn) {
      if (!ends.length && start < passed + text.length) ends.push([text, start - passed]);
      if (ends.length === 1 && end <= passed + text.length) { ends.push([text, end - passed]); break; }
      passed += text.length;
    }
    if (free && document.activeElement instanceof HTMLTextAreaElement) document.activeElement.blur();
    getSelection()!.setBaseAndExtent(...ends[0], ...ends[1]);
    return true;
  };
}

/**
 * Each shell is its own tree, so going from one to another draws every control anew. A resize keeps the focus and the
 * selected words; a new destination keeps the focus on the control that opened it unless its screen has taken it.
 * A chat reads its messages anew, so words selected in one wait for the returned call, which says they are drawn. They
 * stop waiting when another chat is shown or the person presses anything.
 */
function useKeptAcrossShells(shell: "talk" | "wide" | "phone", chat: string | null): () => void {
  const drawn = useRef(shell), restore = useRef<(() => void) | null>(null), waiting = useRef<(() => boolean) | null>(null);
  if (drawn.current !== shell) {
    const resized = (drawn.current === "phone") !== (shell === "phone"), at = document.activeElement;
    // A menu closes with its shell, so the button that opened it stands in for its entries.
    const held = at?.closest("[role=menu]")?.parentElement?.querySelector("[aria-haspopup=menu]") ?? at;
    drawn.current = shell;
    const twin = held && held !== document.body ? twinOf(held) : null, words = resized ? selectedWords() : null;
    const caret = held instanceof HTMLTextAreaElement ? ([held.selectionStart, held.selectionEnd] as const) : null;
    restore.current = () => {
      if (twin && (resized || document.activeElement === document.body)) {
        // A page covers what is behind it, so its own head takes the focus from there.
        const open = (el: Element) => !el.closest("[inert]"), same = twin();
        const next = same && open(same) ? same : resized ? [...document.querySelectorAll<HTMLElement>("[data-testid=side-head] button, .chat-back")].find(open) : null;
        next?.focus({ preventScroll: true });
        if (caret && next instanceof HTMLTextAreaElement) next.setSelectionRange(...caret);
      }
      // Read here and not as this shell is drawn: the shell before it may only just have left its words waiting.
      const select = words ? () => words(!twin) : resized ? waiting.current : null;
      waiting.current = select && !select() ? select : null;
    };
  }
  useEffect(() => {
    const drop = () => { waiting.current = null; };
    for (const press of ["pointerdown", "keydown"]) window.addEventListener(press, drop, true);
    return () => { drop(); for (const press of ["pointerdown", "keydown"]) window.removeEventListener(press, drop, true); };
  }, [chat]);
  // Once every effect of the new shell has run: its composer takes the focus when it is free, before or after this one.
  useEffect(() => { const run = restore.current; restore.current = null; if (run) queueMicrotask(run); }, [shell]);
  return useCallback(() => {
    if (getSelection()?.isCollapsed) waiting.current?.();
    waiting.current = null;
  }, []);
}

const agentOf = (link: Element | null | undefined) => { const to = parse(link?.getAttribute("href") ?? ""); return to.name === "talk" ? to.id : to.name === "thread" ? to.agent : null; };
/** The goal list and its strip stand in for each other: the same to-dos, the same agent, else the button that folds. */
function inOtherList(el: Element): HTMLElement | null {
  const same = el.matches("[data-testid=home-todos]") ? document.querySelector<HTMLElement>("[data-testid=home-todos]") : null;
  const agent = agentOf(el.closest("a") ?? el.closest(".goal-group")?.querySelector("a"));
  const face = agent === null ? undefined : [...document.querySelectorAll<HTMLElement>(".goal-list a")].find((link) => parse(link.getAttribute("href")!).name === "talk" && agentOf(link) === agent);
  return same ?? face ?? document.querySelector<HTMLElement>("[data-testid=toggle-goals]");
}

function WideFrame({ route, tab, title, titleNode, tools, stack, beside = false, panesRef, panesClass, panesStyle, children, after }: { route: Route; tab?: string; title?: ComponentChildren; titleNode?: ComponentChildren; tools?: ComponentChildren; stack?: readonly string[]; beside?: boolean; panesRef?: RefObject<HTMLDivElement | null>; panesClass: string; panesStyle?: Record<string, string>; children: ComponentChildren; after?: ComponentChildren }) {
  const goals = useGoals(), { page } = useApp(), narrow = useMedia(SQUEEZED_QUERY, window.innerWidth < 1043), [slot, setSlot] = useState<HTMLElement | null>(null);
  const settings = inSettings(route), nested = route.name === "setting" && settingAncestors(route.page).length > 0;
  // Browser Forward and a notification can open Settings while Home is still the active tab.
  const listed = !WORK_ONLY && activeTab() === "home" && !settings, squeezed = beside && narrow;
  useLayoutEffect(() => { goals.squeezed.current = squeezed; if (!squeezed) goals.setHeld(false); }, [squeezed]);
  const List = (squeezed ? goals.held : goals.open) ? GoalList : GoalStrip, held = document.activeElement;
  useLayoutEffect(() => { if (held?.closest(".goal-list") && !held.isConnected && document.activeElement === document.body) inOtherList(held)?.focus(); }, [List]);
  return (
    <div class={`split${tab === "talk" ? " is-talk" : ""}`} data-rail={WORK_ONLY ? undefined : "compact"} data-layout="wide" data-beside={beside || undefined} data-tab={tab} data-lina-mode={WORK_ONLY ? "work" : "full"}>
      <aside class="sidebar"><Sidebar current={route} /></aside>
      {listed && <List route={route} />}
      {settings && <SettingsColumn route={route} />}
      <div class="content" inert={page === "search"}>
        <PageHeader kind="toolbar" tools={<><InstallLabel />{settings && <span class="settings-header-end" ref={setSlot} />}{tools}</>}>
          {stack && (!settings || nested) && <PageBack stack={stack} />}
          <div class="toolbar-title">{titleNode ?? <ToolbarName title={String(title ?? "")} />}<Freshness /></div>
        </PageHeader>
        <VersionNotice />
        <div class={panesClass} data-testid="panes" ref={panesRef} style={panesStyle}><HeaderSlot.Provider value={slot}>{children}</HeaderSlot.Provider></div>
      </div>
      {after}
      {!WORK_ONLY && <SearchLayer />}
    </div>
  );
}

function TalkShell({ route, drawn, stack }: { route: Route; drawn: boolean; stack: readonly string[] }) {
  const { model, store } = useApp(), side = useSideNav(), agent = route.name === "talk" ? route.id : null, panes = useRef<HTMLDivElement>(null), open = agent !== null && side.stackOf(agent).length > 0, inspector = useInspectorWidth(panes, open);
  useReturnFocus(open, "[data-testid=talk-panel]");
  const previous = useRef(route), target = route.name === "talk" ? route.message : undefined;
  const held = target && !drawn && previous.current.name === "talk" && previous.current.id !== agent ? previous.current : null;
  useLayoutEffect(() => { if (!target || drawn) previous.current = route; }, [route, target, drawn]);
  const beside = inspector.fits;
  const title = titleOf(route, model, store);
  return (
    <WideFrame route={route} tab="talk" stack={stack} beside={open} titleNode={agent ? <TalkHead agent={agent} /> : <ToolbarName title={title} />} tools={agent ? <TalkPanelButton agent={agent} /> : null} panesRef={panes} panesClass="talk-panes" panesStyle={open && beside ? { "--inspector": `${inspector.width}px` } : undefined}>
      <section class="pane talk-pane" inert={open && !beside} aria-label={title}>
        {held && <AgentTalk key={held.id} agent={held.id} card={held.card} message={held.message} suspended />}
        {agent ? <AgentTalk key={agent} agent={agent} card={route.name === "talk" ? route.card : undefined} message={target} /> : <NoChat />}
      </section>
      {agent && open ? <SidePanel agent={agent} form={beside ? "aside" : "page"} handle={inspector.handle} /> : null}
    </WideFrame>
  );
}

function FrameBody({ route }: { route: Route }) {
  const { wide } = useApp();
  if (route.name !== "todos" || route.panel?.kind !== "detail") return <Screen route={route} />;
  return <div data-testid="todo-panel">{wide && <TodoPanelHead panel={route.panel} />}<TodoPanelBody panel={route.panel} /></div>;
}

function WideShell({ route, stack, scroll }: { route: Route; stack: readonly string[]; scroll: Readonly<Record<string, number>> }) {
  // A device opens in the page's own pane, beside the settings menu, not over the list it came from.
  const { model, store, page } = useApp(), device = isFrame(route) && route.name === "setting", frame = isFrame(route) && !device ? route : null, base = device ? route : baseOf(route, stack), tab = tabOf(base);
  const alone = base.name === "thread" || base.name === "setting" || base.name === "article" || base.name === "scenario";
  const listRoute: Route = base.name === "home" ? { name: "todos" } : isList(base) || alone ? base : (lastListIn(stack, tab) ?? defaultListFor(base));
  const detailRoute = frame ?? (isList(route) || route.name === "home" || alone ? null : route), panel = !frame && listRoute.name === "todos" ? (listRoute.panel ?? null) : null;
  const listRef = useRef<HTMLElement>(null), detailRef = useRef<HTMLElement>(null);
  useScrollKeeping({ list: listRef, detail: detailRef }, { list: listRoute.name === "todos" ? href({ name: "todos" }) : href(listRoute), detail: detailRoute ? href(detailRoute) : panel ? href(listRoute) : "", main: "" }, scroll);
  return (
    <WideFrame route={listRoute} stack={WORK_ONLY ? undefined : stack} beside={panel !== null || detailRoute !== null} title={page === "compose" ? FEED_WORD.compose : titleOf(listRoute, model, store)} titleNode={listRoute.name === "thread" ? <ThreadHead route={listRoute} /> : null}
      tools={WORK_ONLY ? <Bell /> : listRoute.name === "feed" ? <FeedTool view={listRoute.view} /> : device ? <FrameClose /> : null}
      panesClass={detailRoute ? "panes" : panel ? "talk-panes" : "panes is-folded"}>
      <section class={listRoute.name === "thread" ? "pane talk-pane" : "pane list-pane"} ref={listRef} aria-label={titleOf(listRoute, model, store)}>{device ? <div class="detail-frame" data-testid="detail-frame" data-frame="panel"><Screen route={listRoute} /></div> : <Screen route={listRoute} />}</section>
      {detailRoute ? (
        <section class="pane detail-pane" ref={detailRef} aria-label={titleOf(detailRoute, model, store)} data-testid="detail-pane">
          {frame ? <div class="detail-frame" data-testid="detail-frame" data-frame="panel"><FrameBody key={href(frame)} route={frame} /></div> : <Screen route={detailRoute} />}
        </section>
      ) : panel ? (
        <aside class="pane card-pane detail-pane todo-panel" aria-label={titleOf(panel.kind === "chat" ? { name: "talk", id: panel.agent } : { name: "goal", id: panel.id }, model, store)} data-testid="todo-panel">
          <TodoPanelHead panel={panel} /><section class="todo-panel-body" ref={detailRef}><TodoPanelBody panel={panel} /></section>
        </aside>
      ) : null}
    </WideFrame>
  );
}

function PhoneShell({ route, stack, scroll }: { route: Route; stack: readonly string[]; scroll: Readonly<Record<string, number>> }) {
  const { model, store, page } = useApp(), mainRef = useRef<HTMLElement>(null);
  const frame = isFrame(route);
  const goalList = !WORK_ONLY && homeList(route);
  const talkAgent = route.name === "talk" ? route.id : null, sideOpen = route.name === "talk" && Boolean(route.side);
  const panel = route.name === "todos" && route.panel?.kind === "chat" ? route.panel : null;
  const conversation = !!talkAgent || !!panel || route.name === "thread";
  useScrollKeeping({ main: mainRef }, { list: "", detail: "", main: href(talkAgent ? { name: "talk", id: talkAgent } : route) }, scroll);
  useReturnFocus(sideOpen, "[data-testid=talk-panel]");
  const rail = useMedia("(min-width: 600px)", window.innerWidth >= 600) && !WORK_ONLY;

  return (
    <div class="stack" data-rail={rail || undefined} data-layout="phone" data-lina-mode={WORK_ONLY ? "work" : "full"}>
      <PageHeader kind={talkAgent || panel || goalList ? "navbar is-talk" : "navbar"} inert={sideOpen || !!page}
        tools={<><InstallLabel />{route.name === "feed" && <FeedTool view={route.view} />}{talkAgent ? <TalkPanelButton agent={talkAgent} /> : null}{WORK_ONLY ? <Bell /> : !rail && conversation && !sideOpen && <SearchButton />}</>}>
        {!panel && page !== "compose" && !(!rail && todosTab() && route.name === "todos" && !route.panel) && <PageBack stack={stack} />}
        {route.name === "thread" ? <ThreadHead route={route} />
          : panel ? <TodoPanelHead panel={panel} bar />
          : talkAgent ? <TalkHead agent={talkAgent} />
          : <h1 class="toolbar-name one-line" data-testid="screen-title">{goalList ? W.home : titleOf(route, model, store)}</h1>}
      </PageHeader>
      <VersionNotice />
      <main class="phone-main" ref={mainRef} inert={sideOpen || !!page} data-testid={frame ? "detail-frame" : undefined} data-frame={frame ? "page" : undefined}>
        {frame ? <FrameBody key={href(route)} route={route} /> : panel ? <TodoPanelBody panel={panel} /> : <Screen route={route} />}
      </main>
      {!WORK_ONLY && (rail || ((!conversation || sideOpen) && page !== "search" && page !== "compose")) && <AppSidebar rail={rail} />}
      <footer class="bottombar"><span /><Freshness /><span /></footer>
      {talkAgent && sideOpen ? <SidePanel agent={talkAgent} form="page" /> : null}
      {!WORK_ONLY && <SearchLayer />}
    </div>
  );
}

/**
 * Whether unsent words outlast a change of token. The core names no person to compare, so for now only the same token
 * counts as the same person (lina#832).
 */
const samePerson = (token: string, kept: string | null) => token === kept;

const reload = () => window.location.reload();

export function App({ store, pushHost, label = null, restart = reload }: { store: Store; pushHost?: PushHost; label?: AppLabel | null; restart?: () => void }) {
  const host = useMemo(() => pushHost ?? browserPushHost(), []), version = useStore(store), tick = useClock(), now = Math.max(tick, nowSeconds()), wide = useWide();
  const nav = useNav(), minute = Math.floor(now / 60), actions = useActionsFor(store, (m) => host.close(m)), settingsEdits = useSettingsEditsFor(store, actions), [seen, setSeen] = useState(readSeen);
  const goals = useGoalNavigation(wide), roomy = wide;
  useLayoutEffect(() => {
    const animate = slideMotion();
    onStackMotion((direction, apply) => {
      if (!wide && (WORK_ONLY || window.innerWidth < 600)) animate(direction, apply);
      else void apply();
    });
    return () => onStackMotion(null);
  }, [wide]);
  // The start page opens a chat once the settings have said which. That chat stays open, whatever they say later: a field
  // taken away while the person types loses the focus and the words. An address that names only a card opens that card's
  // chat, so none is drawn before it is found. Settings that a refused token could not read say nothing.
  const opened = useRef<string | null>(null), agents = store.get("agents")?.agents ?? [];
  if (nav.route.name !== "threads" && (nav.route.name !== "talks" || nav.route.card)) opened.current = null;
  else if (!agents.some((each) => each.id === opened.current)) opened.current = store.denied || store.status("settings") === "pending" ? null : firstChat({ agents }, store.get("settings")?.lina_agent);
  const initial = opened.current;
  const route: Route = !WORK_ONLY && roomy && (nav.route.name === "threads" || nav.route.name === "talks") && initial ? { name: "talk", id: initial } : nav.route;
  const shown = route.name === "talk" ? route.id : nav.route.name === "todos" && nav.route.panel?.kind === "chat" ? nav.route.panel.agent : null;
  const shownAt = (shown ? store.get("agents")?.agents.find((e) => e.id === shown)?.last_message_at : undefined) ?? null;
  const [drawn, setDrawn] = useState<string | null>(null), screenChat = useRef(shown);
  screenChat.current = shown;
  const drew = useCallback((agent: string) => { if (agent === screenChat.current) { setDrawn(agent); chatDrawn(); } }, []);
  useEffect(() => setDrawn(null), [shown]);
  useEffect(() => { const next = nextSeen(seen, shown, shownAt, drawn === shown); if (next !== seen) { writeSeen(next); setSeen(next); } }, [shown, shownAt, seen, drawn]);
  const model = useMemo(() => buildModel({ ...store.input(), pending: actions.pending(), seen: shown && shownAt !== null ? new Map(seen).set(shown, shownAt) : seen }, now), [version, minute, actions.version, seen, shown, shownAt]);
  const latest = useRef(model);
  latest.current = model;
  const push = usePushFor(store.source, host, store.painted, (req) => navigate(pushHref(latest.current, req), { again: true, opened: true }));
  const [kept, setKept] = useState<string | null>(() => {
    if (!(store.source instanceof HttpSource)) return null;
    const token = readToken();
    if (token !== null) store.source.signInAs(token);
    claimKeptWords();
    return token;
  }), entry = store.source instanceof HttpSource && (kept === null || store.denied);
  const [pairCode, dropPairCode] = usePairCode(), pairing = useRef(false), pairedBefore = useRef<string | null>(null);
  useEffect(() => { if (pairing.current && pairCode === null) focusHeading(); pairing.current = pairCode !== null; }, [pairCode]);
  const clearDrafts = () => { clearTalkDrafts(store); clearGoalDrafts(store); clearFileEdits(store.source); clearViewDrafts(); actions.forget(); settingsEdits.forget(); };
  /** False when the app starts again for this token. */
  const signIn = (token: string): boolean => {
    if (!samePerson(token, kept)) { clearDrafts(); store.dropCopy(); host.badge?.(0); }
    // Someone else starts on a new page: nothing this one still runs, holds or typed goes on under their token.
    if (store.source instanceof HttpSource && !store.source.signInAs(token)) {
      setKept(null);
      forgetPaths();
      restart();
      return false;
    }
    claimKeptWords();
    claimPaths();
    setKept(token);
    return true;
  };
  // Another window signed in or out: for anyone else this one asks for the token again, and its drafts are cleared.
  useEffect(() => {
    const changed = () => {
      const token = readToken();
      if (token !== null && samePerson(token, kept)) return claimPaths();
      if (kept !== null) forgetPaths();
      setKept(null);
      // What this window was refused before says nothing about the sign-in stored now, not even under the same token.
      if (token !== null) store.credentialTaken();
    };
    window.addEventListener("storage", changed);
    return () => window.removeEventListener("storage", changed);
  }, [kept]);
  // The worker's copy is the sign-in stored now, which may be another window's. A refused one is taken back, and shared
  // again once the core takes it, the same token entered again included.
  useEffect(() => {
    if (!(store.source instanceof HttpSource)) return;
    const stored = readToken();
    void shareSession(store.denied && stored === kept ? null : stored);
  }, [store, kept, store.denied]);
  useLayoutEffect(() => {
    if (!entry) return startLive(store);
    clearPreviews(store.source);
    for (const id of Object.keys(goals.renaming)) actions.dismiss(`title:${id}`);
    goals.setRenaming({});
    if (kept === null) { store.signOut(); clearDrafts(); }
    // A refused sign-in can still end, here or in another window, while the token is asked for.
  }, [store, entry, kept === null]);
  useEffect(() => {
    const warn = (event: Event) => { if (hasUnsavedEdit(store.source)) event.preventDefault(); };
    window.addEventListener("beforeunload", warn);
    return () => window.removeEventListener("beforeunload", warn);
  }, [store]);
  useLayoutEffect(() => { if (!entry) store.want(wantsFor(nav.route, store)); }, [nav.hash, version, entry]);
  // The entered token may belong to another pairing, and the core answers a push only to the one its device is saved under.
  useEffect(() => { if (entry && readToken() === null) push.signedOut(); else if (!entry && push.state !== "loading") void push.start(); }, [entry, kept, push]);
  const outgoing = useMemo(() => new Outgoing(store.source, host), [store, host]);
  useEffect(() => { if (entry) outgoing.clear(); else void outgoing.update(); }, [outgoing, entry, store.version, store.outgoingChanges]);
  const sought = nav.route.name === "talks" ? nav.route.card : undefined;
  useEffect(() => {
    if (WORK_ONLY) return;
    if (nav.route.name !== "talks") return;
    if (sought) {
      const agent = chatOf(store, sought), read = store.status("item", sought);
      if (agent) navigate({ name: "talk", id: agent, card: sought }, { replace: true });
      else if (store.status("agents") === "ok" && (read === "ok" || read === "missing" || read === "failed")) { actions.note(W.noticeGone); navigate({ name: "talks" }, { replace: true }); }
      return;
    }

  }, [nav.hash, version]);
  const firstRow = nav.route.name === "todos" && nav.route.first === true;
  useEffect(() => { if (firstRow && openFirstRow()) navigate({ name: "todos" }, { replace: true }); }, [firstRow, version]);
  const base = baseOf(route, nav.state.stack), stood = useRef<{ base: string; hash: string } | null>(null);
  if (isFrame(nav.route)) stood.current = { base: href(base), hash: nav.hash };
  else if (stood.current && stood.current.base !== nav.hash) stood.current = null;
  const selected = isFrame(nav.route) ? nav.hash : (stood.current?.hash ?? (isList(nav.route) ? null : nav.hash));
  const forgetDevice = store.source instanceof HttpSource ? () => { forgetToken(); forgetPins(); forgetToolPins(); forgetPaths(); setKept(null); void clearKeptDrafts().catch((error) => console.error("the kept drafts were not removed", error)); } : null;
  const page = pageOf(nav.hash);
  const context: AppContext = { model, store, now, wide, selected, label, forgetDevice, reload: () => reloadKeepingDrafts(store, store.source instanceof HttpSource ? kept : readToken(), settingsEdits),
    page: page === "compose" ? (store.source.personalPosts ? page : null) : wide && page !== "search" ? null : page }, sideNav = useSideNavFor(route, nav.state.stack);
  const talking = wide && !WORK_ONLY && (route.name === "talk" || (roomy && (route.name === "talks" || route.name === "threads")));
  const chatDrawn = useKeptAcrossShells(talking ? "talk" : wide ? "wide" : "phone", shown);
  // Another window may sign in at any time, and nothing redraws this one then. A refusal of its former token says nothing about that.
  const connected = () => (store.source instanceof HttpSource && (!store.denied || store.source.replaced) ? readToken() : null);
  // A QR opened while the one before it was still signing in stays, and leaving it goes on with that sign-in.
  const paired = (token: string) => {
    const now = currentPairCode();
    if (now !== null && now !== pairCode) pairedBefore.current = token;
    else if (signIn(token)) dropPairCode();
  };
  const leavePairing = () => {
    const token = pairedBefore.current;
    pairedBefore.current = null;
    if (token === null || token !== readToken() || signIn(token)) dropPairCode();
  };
  if (pairCode !== null) return <PairEntry key={pairCode} store={store} code={pairCode} connected={connected} onKept={paired} onLeave={leavePairing} />;
  if (entry) return <TokenEntry store={store} onKept={paired} />;
  return (
    <Ctx.Provider value={context}><ActionsCtx.Provider value={actions}><PushCtx.Provider value={push}><SettingsCtx.Provider value={settingsEdits}><SideNavCtx.Provider value={sideNav}><SeenCtx.Provider value={drew}><OutgoingCtx.Provider value={outgoing}><GoalNavigation.Provider value={goals}>
      {talking ? <TalkShell route={route} drawn={drawn === shown} stack={nav.state.stack} /> : wide ? <WideShell route={nav.route} stack={nav.state.stack} scroll={nav.state.scroll} /> : <PhoneShell route={nav.route} stack={nav.state.stack} scroll={nav.state.scroll} />}
    </GoalNavigation.Provider></OutgoingCtx.Provider></SeenCtx.Provider></SideNavCtx.Provider><Toast /><ConnectionStatus /></SettingsCtx.Provider></PushCtx.Provider></ActionsCtx.Provider></Ctx.Provider>
  );
}
