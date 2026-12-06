import { useLayoutEffect, useRef, useState } from "preact/hooks";
import { NOTICE_PAGE, noticesBefore, type Notice } from "../api/client";
import { mergeNotices, noticeLine } from "../model/notice";
import { clockAt } from "../time";
import { BellIcon } from "../ui/icons";
import { useApp } from "../ui/parts";
import { PushRow } from "../ui/push-row";
import { W } from "../words";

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
