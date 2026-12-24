import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { NOTICE_PAGE, noticesBefore, type Notice } from "../../../client/src/api/client";
import type { NoticeRun } from "../../../client/src/data/store";
import { mergeNotices, noticeParts } from "../../../client/src/model/notice";
import { href, linkClick, openPage } from "../router";
import { clockAt } from "../../../client/src/time";
import { BellIcon } from "../ui/icons";
import { AgentMark, agentName, ErrorLine, useApp, useDismiss } from "../ui/parts";
import { PhonePage } from "../ui/phone-page";
import { PushRow } from "../ui/push-row";
import { SEP, W } from "../../../client/src/words";
import "./bell.css";

const NOTICE_END_PX = 48;

const NONE_UNREAD: NoticeRun = { count: 0, unread: new Set(), pages: [], last: [], failed: false, noted: true, whole: true, missed: false };

/** The notices for as long as their list is open: opening marks the newest read, and the list's end reads the page before it. */
export function useNotices() {
  const { store } = useApp(), list = store.get("notices"), head = list?.notices ?? [], loaded = list !== undefined;
  const [run, setRun] = useState(NONE_UNREAD), [refused, setRefused] = useState(false);
  const [cursors, setCursors] = useState<string[]>([]), [more, setMore] = useState(true), [olderFailed, setOlderFailed] = useState(false);
  const shownSoFar = useRef<Notice[]>([]), gap = useRef(false), reading = useRef(false), open = useRef(true);
  useEffect(() => () => { open.current = false; }, []);
  // The list can open before its first read ends, or after one that failed: the marking waits for the notices.
  useLayoutEffect(() => { if (loaded) setRun(store.openNotices()); }, [loaded]);
  const pagesAt = (at: string[]) => at.flatMap((id) => store.get("notices", noticesBefore(id))?.notices ?? []);
  // A full first page that ends in a notice not seen before can have pushed others off it, into no page this list holds.
  if (head.length === NOTICE_PAGE && shownSoFar.current.length && !shownSoFar.current.some((n) => n.id === head[head.length - 1].id)) gap.current = true;
  const shown = mergeNotices(mergeNotices(shownSoFar.current, pagesAt(cursors)), head);
  shownSoFar.current = shown;
  const isUnread = (n: Notice) => run.unread.has(n.id) || !n.read, whole = head.length < NOTICE_PAGE || !more;
  const unread = mergeNotices(pagesAt(run.pages), shown).filter(isUnread), unreadWhole = run.whole && unread.filter((n) => !n.read).length >= (list?.unread ?? 0);
  const readOlder = () => {
    const cursor = shown[shown.length - 1]?.id;
    if (!cursor || reading.current) return;
    reading.current = true;
    void store.readOlderNotices(cursor).then((page) => {
      reading.current = false;
      if (!open.current) return;
      setOlderFailed(!page);
      if (!page) return;
      setCursors((c) => (c.includes(cursor) ? c : [...c, cursor]));
      if (page.notices.length < NOTICE_PAGE) setMore(false);
    });
  };
  // A page that failed also stopped the marking, so a retry and a scroll to the end go on with both.
  const readOn = () => {
    if (!run.noted) { setRefused(false); setRun(store.openNotices(run)); }
    if (whole) return;
    if (run.failed) setOlderFailed(true);
    readOlder();
  };
  const retryOlder = () => { store.retryOlderNotices(); readOn(); };
  const onScroll = (e: Event) => {
    const el = e.currentTarget as HTMLElement;
    if (el.scrollHeight - el.scrollTop - el.clientHeight <= NOTICE_END_PX) readOn();
  };
  // Opening already marked its own rows, so only a notice that came later, or a marking that did not reach the core, is left to mark.
  const missed = run.failed || run.missed, markable = (run.noted || missed) && unread.some((n) => !n.read && (missed || !run.unread.has(n.id)));
  const markAll = async () => {
    // The core's own order: the app knows times by the second, so its first row can be the older of two.
    const result = await store.markNoticesRead(head[0] ?? shown[0]);
    if (!open.current) return false;
    setRefused(!result.ok);
    if (!result.ok) return false;
    setOlderFailed(!whole && (olderFailed || run.failed));
    // Rows pushed off the first page are held here alone, where no marking reaches them.
    shownSoFar.current = shown.map((n) => ({ ...n, read: true }));
    setRun(NONE_UNREAD);
    return true;
  };
  return { shown, unread, isUnread, whole: whole && !gap.current, unreadNoted: run.noted, unreadWhole, olderFailed: olderFailed || run.failed, retryOlder, onScroll, markAll: markable ? markAll : null, markRefused: refused };
}

function NoticeRow({ notice, unread, onOpen }: { notice: Notice; unread: boolean; onOpen?: () => void }) {
  const { model, now, store } = useApp(), { what, object, machine } = noticeParts(notice), name = agentName(model, notice.agent);
  // A sentence from the core is finished without the agent's name, so the name leads only a line drawn from separate parts.
  const leads = !notice.sentence && name !== "";
  const context = [leads ? "" : name, notice.item_id && store.item(notice.item_id)?.title, machine && `${W.machine}${SEP}${machine}`].filter(Boolean).join(SEP);
  const body = <>
    {name ? <AgentMark id={notice.agent} /> : null}
    <span class="notice-lines">
      <span>{leads ? <><strong data-testid="notice-agent">{name}</strong>{" "}</> : null}<span data-testid="notice-line">{what}</span></span>
      {object ? <span class="notice-object one-line" data-testid="notice-object">{object}</span> : null}
      <span class="notice-meta"><span class="one-line" data-testid="notice-context">{context}</span><span>{`${context ? SEP : ""}${clockAt(notice.at, now)}`}</span></span>
    </span>
    {unread ? <span class="notice-dot is-unread" role="img" aria-label={W.noticesUnread} /> : null}
  </>;
  return (
    <li class={unread ? "notice-item is-unread" : "notice-item"} data-testid="notice">
      {onOpen && notice.item_id ? <a href={href({ name: "talks", card: notice.item_id })} onClick={(e) => { void store.markNoticesRead(notice); onOpen(); linkClick(e); }}>{body}</a> : <div>{body}</div>}
    </li>
  );
}

/** With `onOpen`, a row with a target opens its chat card and leaves the list; the work-only bell has no chats and passes none. */
export function NoticeList({ notices, onOpen }: { notices: ReturnType<typeof useNotices>; onOpen?: () => void }) {
  const { store } = useApp(), [unreadOnly, setUnreadOnly] = useState(false), status = store.status("notices"), tabs = useRef<HTMLDivElement>(null);
  const { unread } = notices, rows = unreadOnly ? unread : notices.shown, known = !unreadOnly || notices.unreadNoted;
  const items = useRef<HTMLUListElement>(null), drawn = useRef<readonly Notice[]>([]), retryList = useRef<HTMLButtonElement>(null), retryOlder = useRef<HTMLButtonElement>(null);
  const toTab = () => tabs.current?.querySelector<HTMLElement>("[aria-pressed=true]")?.focus();
  // A retry goes once its read succeeds. The focus it held goes on to the first older row that came, or to the chosen tab.
  const focused = document.activeElement, onList = focused !== null && focused === retryList.current, onOlder = focused !== null && focused === retryOlder.current;
  useLayoutEffect(() => {
    const before = drawn.current, end = before[before.length - 1];
    drawn.current = rows;
    if (onList && !retryList.current) toTab();
    if (!onOlder || retryOlder.current) return;
    const row = items.current?.children[rows.findIndex((n) => !before.some((b) => b.id === n.id) && (!end || n.at <= end.at))]?.firstElementChild;
    if (!(row instanceof HTMLElement)) return toTab();
    if (!(row instanceof HTMLAnchorElement)) row.tabIndex = -1;
    row.focus();
  });
  const failed = status !== "failed" ? null : (
    <p class="notice-note" role="alert" data-testid="notices-failed">{store.offline ? W.offline : W.readFailed()} <button type="button" class="text-button" onClick={() => void store.invalidate([["notices"]])} ref={retryList} data-testid="notices-retry">{W.retry}</button></p>
  );
  if (!store.get("notices")) return failed ?? <p class="notice-note" role="status" data-testid="notices-wait">{status === "missing" ? W.notFound : W.loading}</p>;
  // The button goes once nothing is left to mark, so its focus moves to the chosen tab.
  const markAll = notices.markAll && (async (e: Event) => {
    const button = e.currentTarget;
    if (await notices.markAll?.() && [button, document.body].includes(document.activeElement)) toTab();
  });
  const tab = (only: boolean, label: string, count: number | null) => (
    <button type="button" aria-pressed={unreadOnly === only} onClick={() => setUnreadOnly(only)} data-testid={only ? "notice-tab-unread" : "notice-tab-all"}>{label}{count === null ? null : <span class="notice-count">{count}</span>}</button>
  );
  return <>
    <div class="notice-bar">
      <div class="underline-tabs notice-tabs" ref={tabs} role="group" aria-label={W.bell}>{tab(false, W.noticesAll, notices.whole ? notices.shown.length : null)}{tab(true, W.noticesUnread, notices.unreadWhole ? unread.length : null)}</div>
      {markAll ? <button type="button" class="text-button" onClick={markAll} data-testid="notices-mark-all">{W.noticesMarkAll}</button> : null}
    </div>
    <ErrorLine line={notices.markRefused ? W.saveFailed : undefined} />
    {failed}
    {rows.length ? <ul class="notice-list" ref={items} aria-label={W.bell}>{rows.map((n) => <NoticeRow key={n.id} notice={n} unread={notices.isUnread(n)} onOpen={onOpen} />)}</ul> : known && !failed && !notices.olderFailed ? <p class="notice-note" data-testid="notice-none">{W.empty}</p> : null}
    {!known && !notices.olderFailed ? <p class="notice-note" role="status">{W.loading}</p> : null}
    {notices.olderFailed ? <p class="notice-note" role="alert">{W.readFailed()} <button type="button" class="text-button" onClick={notices.retryOlder} ref={retryOlder} data-testid="notices-older-retry">{W.retry}</button></p> : null}
  </>;
}

function BellPopover({ onClose }: { onClose: () => void }) {
  const notices = useNotices();
  return (
    <div class="popover notice-popover" role="dialog" aria-label={W.bell} data-testid="notices" onScroll={notices.onScroll}>
      <div class="notice-head"><h2>{W.bell}</h2><button type="button" class="text-button is-plain" onClick={onClose} data-testid="close-notices">{W.close}</button></div>
      <NoticeList notices={notices} /><PushRow />
    </div>
  );
}

function BellPage() {
  const notices = useNotices();
  return <PhonePage title={W.bell} testid="notices" closeId="close-notices" onScroll={notices.onScroll}><NoticeList notices={notices} /><PushRow /></PhonePage>;
}

/** The work-only build's bell, which also holds the push switch. The full app opens the notices from the profile menu and the switch in Settings. */
export function Bell() {
  const { store, wide, page } = useApp(), [open, setOpen] = useState(false), ref = useRef<HTMLDivElement>(null);
  useDismiss(wide && open, () => setOpen(false), { ref });
  if (!wide) return <div class="bell">
    <button type="button" class="tool" aria-label={W.bell} onClick={() => openPage("bell")} data-testid="bell"><BellIcon />{store.get("notices")?.unread ? <span class="bell-dot" aria-hidden="true" data-testid="bell-dot" /> : null}</button>
    {page === "bell" && <BellPage />}
  </div>;
  return (
    <div class="bell" ref={ref}>
      <button type="button" class="tool" aria-label={W.bell} aria-expanded={open} aria-haspopup="dialog" onClick={() => setOpen(!open)} data-testid="bell"><BellIcon />{store.get("notices")?.unread ? <span class="bell-dot" aria-hidden="true" data-testid="bell-dot" /> : null}</button>
      {open ? <BellPopover onClose={() => setOpen(false)} /> : null}
    </div>
  );
}
