import { useRef, useState } from "preact/hooks";
import { NOTICE_PAGE, noticesBefore, type Notice } from "../api/client";
import { mergeNotices, noticeLine } from "../model/notice";
import { clockAt } from "../time";
import { BellIcon } from "../ui/icons";
import { useApp, useDismiss } from "../ui/parts";
import { PushRow } from "../ui/push-row";
import { W } from "../words";

const NOTICE_END_PX = 48;

export function Bell() {
  const { store, now } = useApp(), [open, setOpen] = useState(false), [unreadAtOpen, setUnreadAtOpen] = useState<ReadonlySet<string>>(new Set());
  const [cursors, setCursors] = useState<string[]>([]), [more, setMore] = useState(true);
  const shownSoFar = useRef<Notice[]>([]), reading = useRef(false), openRef = useRef(false), ref = useRef<HTMLDivElement>(null);
  const list = store.get("notices"), head = list?.notices ?? [];
  openRef.current = open;
  const paged = cursors.flatMap((id) => store.get("notices", noticesBefore(id))?.notices ?? []);
  const shown = open ? mergeNotices(mergeNotices(shownSoFar.current, paged), head) : head;
  if (open) shownSoFar.current = shown;
  const shut = () => { shownSoFar.current = []; reading.current = false; setCursors([]); setMore(true); setUnreadAtOpen(new Set()); setOpen(false); };
  useDismiss(open, shut, { ref });
  const toggle = () => {
    if (open) return shut();
    const notices = list?.notices ?? [];
    setUnreadAtOpen(new Set(notices.filter((n) => !n.read).map((n) => n.id)));
    setOpen(true);
    if (notices[0]) void store.source.markNoticesRead(notices[0].id);
  };
  const onScroll = (e: Event) => {
    const el = e.currentTarget as HTMLElement;
    if (!more || reading.current || head.length < NOTICE_PAGE || el.scrollHeight - el.scrollTop - el.clientHeight > NOTICE_END_PX) return;
    const oldest = shown[shown.length - 1];
    if (!oldest) return;
    reading.current = true;
    const cursor = oldest.id;
    void store.readOlderNotices(cursor).then((page) => {
      reading.current = false;
      if (!openRef.current || !page) return;
      setCursors((c) => (c.includes(cursor) ? c : [...c, cursor]));
      if (page.notices.length < NOTICE_PAGE) setMore(false);
    });
  };
  return (
    <div class="bell" ref={ref}>
      <button type="button" class="tool" aria-label={W.bell} aria-expanded={open} aria-haspopup="dialog" onClick={toggle} data-testid="bell"><BellIcon />{list?.unread ? <span class="bell-dot" aria-hidden="true" data-testid="bell-dot" /> : null}</button>
      {open ? (
        <>
          <div class="sheet-scrim" aria-hidden="true" onClick={shut} />
          <div class="popover" role="dialog" aria-label={W.bell} data-testid="notices" onScroll={onScroll}>
            <div class="popover-bar"><h2 class="popover-title">{W.bell}</h2><div class="popover-tools"><button type="button" class="text-button is-plain" onClick={shut} data-testid="close-notices">{W.close}</button></div></div>
            {shown.length ? (
              <ul class="rows" aria-label={W.bell}>
                {shown.map((n) => (
                  <li key={n.id} class="row notice-row" data-testid="notice">
                    <div class="row-body"><span class={unreadAtOpen.has(n.id) || !n.read ? "notice-dot is-unread" : "notice-dot"} aria-hidden="true" /><span class="lines"><span class="title" data-testid="notice-line">{noticeLine(n)}</span><span class="time">{clockAt(n.at, now)}</span></span></div>
                  </li>
                ))}
              </ul>
            ) : null}<PushRow />
          </div>
        </>
      ) : null}
    </div>
  );
}
