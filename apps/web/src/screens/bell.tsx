import { useEffect, useRef, useState } from "preact/hooks";
import { NOTICE_PAGE, noticesBefore, type Notice } from "../../../client/src/api/client";
import { mergeNotices, noticeLine } from "../../../client/src/model/notice";
import { href, linkClick, openPage } from "../router";
import { clockAt } from "../../../client/src/time";
import { BellIcon } from "../ui/icons";
import { AgentMark, agentName, Disclosure, useApp, useDismiss } from "../ui/parts";
import { PhonePage } from "../ui/phone-page";
import { PushRow } from "../ui/push-row";
import { SEP, W } from "../../../client/src/words";

const NOTICE_END_PX = 48;

/** The notices for as long as their list is open: opening marks the newest read, and the list's end reads the page before it. */
export function useNotices() {
  const { store } = useApp(), head = store.get("notices")?.notices ?? [];
  const [unreadAtOpen] = useState<ReadonlySet<string>>(() => new Set(head.filter((n) => !n.read).map((n) => n.id)));
  const [cursors, setCursors] = useState<string[]>([]), [more, setMore] = useState(true);
  const shownSoFar = useRef<Notice[]>([]), reading = useRef(false), open = useRef(true);
  useEffect(() => {
    if (head[0]) void store.source.markNoticesRead(head[0].id);
    return () => { open.current = false; };
  }, []);
  const paged = cursors.flatMap((id) => store.get("notices", noticesBefore(id))?.notices ?? []);
  const shown = mergeNotices(mergeNotices(shownSoFar.current, paged), head);
  shownSoFar.current = shown;
  const onScroll = (e: Event) => {
    const el = e.currentTarget as HTMLElement;
    if (!more || reading.current || head.length < NOTICE_PAGE || el.scrollHeight - el.scrollTop - el.clientHeight > NOTICE_END_PX) return;
    const oldest = shown[shown.length - 1];
    if (!oldest) return;
    reading.current = true;
    const cursor = oldest.id;
    void store.readOlderNotices(cursor).then((page) => {
      reading.current = false;
      if (!open.current || !page) return;
      setCursors((c) => (c.includes(cursor) ? c : [...c, cursor]));
      if (page.notices.length < NOTICE_PAGE) setMore(false);
    });
  };
  return { shown, unreadAtOpen, onScroll };
}

const rowOf = (n: Notice, unread: boolean, name: string, now: number) => (
  <>{name ? <AgentMark id={n.agent} /> : null}<span class="lines"><span class="title" data-testid="notice-line">{noticeLine(n)}</span><span class="time">{[name, clockAt(n.at, now)].filter(Boolean).join(SEP)}</span></span>{unread ? <span class="notice-dot is-unread" aria-hidden="true" /> : null}</>
);

/** With `onOpen`, a row with a target opens its chat card and leaves the list; the work-only bell has no chats and passes none. */
export function NoticeList({ notices: { shown, unreadAtOpen }, onOpen }: { notices: ReturnType<typeof useNotices>; onOpen?: () => void }) {
  const { model, now, store } = useApp(), row = (n: Notice) => rowOf(n, unreadAtOpen.has(n.id) || !n.read, agentName(model, n.agent), now);
  if (!shown.length) return <p class="notice-none" data-testid="notice-none">{W.empty}</p>;
  return (
    <ul class="rows" aria-label={W.bell}>
      {shown.map((n) => (
        <li key={n.id} class="row notice-row" data-testid="notice">
          {onOpen && n.item_id ? <a href={href({ name: "talks", card: n.item_id })} onClick={(e) => { void store.source.markNoticesRead(n.id); onOpen(); linkClick(e); }}>{row(n)}<Disclosure /></a> : <div class="row-body">{row(n)}</div>}
        </li>
      ))}
    </ul>
  );
}

function BellPopover({ onClose }: { onClose: () => void }) {
  const notices = useNotices();
  return (
    <>
      <div class="popover" role="dialog" aria-label={W.bell} data-testid="notices" onScroll={notices.onScroll}>
        <div class="popover-bar"><h2 class="popover-title">{W.bell}</h2><div class="popover-tools"><button type="button" class="text-button is-plain" onClick={onClose} data-testid="close-notices">{W.close}</button></div></div>
        <NoticeList notices={notices} /><PushRow />
      </div>
    </>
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
