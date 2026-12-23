import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { NOTICE_PAGE, noticesBefore, type Notice, type Routes } from "../../../client/src/api/client";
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

/** The rows unread at one read of the list. The core's count also covers notices this page does not hold, so `every` says whether these are all of them. */
function unreadIn(list: Routes["notices"] | undefined): { ids: ReadonlySet<string>; every: boolean } {
  const ids = new Set(list?.notices.filter((n) => !n.read).map((n) => n.id));
  return { ids, every: (list?.unread ?? 0) <= ids.size };
}

/** The notices for as long as their list is open: opening marks the newest read, and the list's end reads the page before it. */
export function useNotices() {
  const { store } = useApp(), list = store.get("notices"), head = list?.notices ?? [], loaded = list !== undefined;
  const [atOpen, setAtOpen] = useState(() => unreadIn(list)), [mark, setMark] = useState<"sent" | "missed" | "refused">("sent");
  const [notedAt, setNotedAt] = useState<string[]>([]), [cursors, setCursors] = useState<string[]>([]), [more, setMore] = useState(true), [olderFailed, setOlderFailed] = useState(false);
  const shownSoFar = useRef<Notice[]>([]), reading = useRef(false), open = useRef(true);
  useEffect(() => () => { open.current = false; }, []);
  // Marking the newest read marks every older notice too, so the unread ones on older pages are noted first.
  const markOpened = async (first: Routes["notices"]) => {
    const onFirst = unreadIn(first), noted = new Set(onFirst.ids);
    setAtOpen(onFirst);
    setMark("sent");
    for (let page = first; noted.size < first.unread && page.notices.length === NOTICE_PAGE;) {
      const cursor = page.notices[page.notices.length - 1].id, older = await store.readOlderNotices(cursor);
      if (!older) {
        if (open.current) { setMark("missed"); setOlderFailed(true); }
        return;
      }
      page = older;
      if (open.current) setNotedAt((at) => (at.includes(cursor) ? at : [...at, cursor]));
      for (const id of unreadIn(page).ids) noted.add(id);
    }
    if (open.current) setAtOpen({ ids: noted, every: true });
    if (!first.notices[0]) return;
    const result = await store.source.markNoticesRead(first.notices[0].id);
    if (open.current && !result.ok) setMark("missed");
  };
  // The list can open before its first read ends, or after one that failed: the marking waits for the notices.
  useLayoutEffect(() => { if (list) void markOpened(list); }, [loaded]);
  const pagesAt = (at: string[]) => at.flatMap((id) => store.get("notices", noticesBefore(id))?.notices ?? []);
  const shown = mergeNotices(mergeNotices(shownSoFar.current, pagesAt(cursors)), head);
  shownSoFar.current = shown;
  const isUnread = (n: Notice) => atOpen.ids.has(n.id) || !n.read, whole = head.length < NOTICE_PAGE || !more;
  const unread = mergeNotices(pagesAt(notedAt), shown).filter(isUnread);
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
  // Until the unread notices are all noted nothing is marked, so a retry goes on with that as well.
  const retryOlder = () => {
    if (list && !atOpen.every) void markOpened(list);
    readOlder();
  };
  const onScroll = (e: Event) => {
    const el = e.currentTarget as HTMLElement;
    if (whole || el.scrollHeight - el.scrollTop - el.clientHeight > NOTICE_END_PX) return;
    readOlder();
  };
  // Opening already marked its own rows, so only a notice that came later, or a marking that did not reach the core, is left to mark.
  const markable = (atOpen.every || mark !== "sent") && unread.some((n) => !n.read && (mark !== "sent" || !atOpen.ids.has(n.id)));
  const markAll = async () => {
    const result = await store.source.markNoticesRead(shown[0].id);
    if (!open.current) return false;
    setMark(result.ok ? "sent" : "refused");
    if (!result.ok) return false;
    setAtOpen(unreadIn(undefined));
    void store.invalidate([["notices"], ...store.readIds("notices").map((id) => ["notices", id] as const)]);
    return true;
  };
  return { shown, unread, isUnread, whole, everyUnread: atOpen.every, olderFailed, retryOlder, onScroll, markAll: markable ? markAll : null, markRefused: mark === "refused" };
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
      {onOpen && notice.item_id ? <a href={href({ name: "talks", card: notice.item_id })} onClick={(e) => { void store.source.markNoticesRead(notice.id); onOpen(); linkClick(e); }}>{body}</a> : <div>{body}</div>}
    </li>
  );
}

/** With `onOpen`, a row with a target opens its chat card and leaves the list; the work-only bell has no chats and passes none. */
export function NoticeList({ notices, onOpen }: { notices: ReturnType<typeof useNotices>; onOpen?: () => void }) {
  const { store } = useApp(), [unreadOnly, setUnreadOnly] = useState(false), status = store.status("notices"), tabs = useRef<HTMLDivElement>(null);
  const failed = status !== "failed" ? null : (
    <p class="notice-note" role="alert" data-testid="notices-failed">{store.offline ? W.offline : W.readFailed()} <button type="button" class="text-button" onClick={() => void store.invalidate([["notices"]])} data-testid="notices-retry">{W.retry}</button></p>
  );
  if (!store.get("notices")) return failed ?? <p class="notice-note" role="status" data-testid="notices-wait">{status === "missing" ? W.notFound : W.loading}</p>;
  // The button goes once nothing is left to mark, so its focus moves to the chosen tab.
  const markAll = notices.markAll && (async (e: Event) => {
    const button = e.currentTarget;
    if (await notices.markAll?.() && [button, document.body].includes(document.activeElement)) tabs.current?.querySelector<HTMLElement>("[aria-pressed=true]")?.focus();
  });
  const { unread } = notices, rows = unreadOnly ? unread : notices.shown, known = !unreadOnly || notices.everyUnread;
  const tab = (only: boolean, label: string, count: number | null) => (
    <button type="button" aria-pressed={unreadOnly === only} onClick={() => setUnreadOnly(only)} data-testid={only ? "notice-tab-unread" : "notice-tab-all"}>{label}{count === null ? null : <span class="notice-count">{count}</span>}</button>
  );
  return <>
    <div class="notice-bar">
      <div class="underline-tabs notice-tabs" ref={tabs} role="group" aria-label={W.bell}>{tab(false, W.noticesAll, notices.whole ? notices.shown.length : null)}{tab(true, W.noticesUnread, notices.everyUnread ? unread.length : null)}</div>
      {markAll ? <button type="button" class="text-button" onClick={markAll} data-testid="notices-mark-all">{W.noticesMarkAll}</button> : null}
    </div>
    <ErrorLine line={notices.markRefused ? W.saveFailed : undefined} />
    {failed}
    {rows.length ? <ul class="notice-list" aria-label={W.bell}>{rows.map((n) => <NoticeRow key={n.id} notice={n} unread={notices.isUnread(n)} onOpen={onOpen} />)}</ul> : known ? <p class="notice-note" data-testid="notice-none">{W.empty}</p> : null}
    {!known && !notices.olderFailed ? <p class="notice-note" role="status">{W.loading}</p> : null}
    {notices.olderFailed ? <p class="notice-note" role="alert">{W.readFailed()} <button type="button" class="text-button" onClick={notices.retryOlder} data-testid="notices-older-retry">{W.retry}</button></p> : null}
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
