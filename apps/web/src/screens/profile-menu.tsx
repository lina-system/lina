import { useLayoutEffect, useRef, useState } from "preact/hooks";
import { back, href, linkClick, openPage } from "../router";
import { chooseTheme, useTheme } from "../theme";
import { BackIcon, BellIcon, ChevronIcon, CloseIcon, NodeIcon, QuietIcon, SlidersIcon } from "../ui/icons";
import { Disclosure, onBackdrop, PersonMark, personName, useApp, useResize } from "../ui/parts";
import { PhonePage } from "../ui/phone-page";
import { SEP, W } from "../../../client/src/words";
import { NoticeList, useNotices } from "./bell";
import { DndSwitch, useDndStatus } from "./dnd";
import "./profile-menu.css";

const GAP = 8;
const EDGE = 10;

function place(dialog: HTMLElement, opener: HTMLElement) {
  const at = opener.getBoundingClientRect(), above = at.top - dialog.offsetHeight - GAP;
  dialog.style.setProperty("--menu-left", `${Math.max(EDGE, Math.min(at.left, innerWidth - dialog.offsetWidth - EDGE))}px`);
  dialog.style.setProperty("--menu-top", `${Math.max(EDGE, Math.min(innerHeight - dialog.offsetHeight - EDGE, above > GAP ? above : at.bottom + GAP))}px`);
}

function Notices({ onBack, onClose }: { onBack: () => void; onClose: () => void }) {
  const notices = useNotices(), { wide } = useApp();
  if (!wide) return <PhonePage title={W.bell} testid="notices" closeId="close-notices" onScroll={notices.onScroll}><NoticeList notices={notices} onOpen={onClose} /></PhonePage>;
  return (
    <div class="profile-notices" data-testid="notices" onScroll={notices.onScroll}>
      <div class="profile-top"><button type="button" class="tool" aria-label={W.back} onClick={onBack} data-focus data-testid="close-notices"><BackIcon /></button><h2>{W.bell}</h2></div>
      <NoticeList notices={notices} onOpen={onClose} />
    </div>
  );
}

function ThemeSwitch() {
  const theme = useTheme();
  return (
    <div class="profile-row profile-mode"><NodeIcon /><span>{W.theme}</span>
      <div class="underline-tabs" role="group" aria-label={W.theme}>{(["light", "dark"] as const).map((kind) => <button key={kind} type="button" aria-pressed={theme === kind} onClick={() => chooseTheme(kind)} data-testid={`theme-${kind}`}>{kind === "light" ? W.themeLight : W.themeDark}</button>)}</div>
    </div>
  );
}

function ProfileRows({ dnd, onRead, onClose }: { dnd: ReturnType<typeof useDndStatus>; onRead: () => void; onClose: () => void }) {
  const { store } = useApp(), unread = store.get("notices")?.unread;
  return <>
    <button type="button" class="profile-row" onClick={onRead} data-focus data-testid="bell"><BellIcon /><span>{W.bell}</span>{unread ? <small data-testid="bell-unread">{W.unread(unread)}</small> : null}<ChevronIcon /></button>
    <DndSwitch dnd={dnd} />
    <ThemeSwitch />
    <a class="profile-row" href={href({ name: "settings" })} onClick={(e) => { onClose(); linkClick(e); }} data-testid="profile-settings"><SlidersIcon /><span>{W.settings}</span><ChevronIcon /></a>
  </>;
}

function Menu({ opener, dnd, onClose }: { opener: HTMLElement; dnd: ReturnType<typeof useDndStatus>; onClose: () => void }) {
  const { store } = useApp(), ref = useRef<HTMLDialogElement>(null), [reading, setReading] = useState(false), wasReading = useRef(false);
  useLayoutEffect(() => {
    const dialog = ref.current!;
    dialog.showModal();
    return () => { dialog.close(); opener.focus({ preventScroll: true }); };
  }, [opener]);
  // Opening lands on the do-not-disturb switch. The notices land on their way back, and leaving them returns to their row.
  useLayoutEffect(() => {
    const menu = ref.current!, marked = menu.querySelector<HTMLElement>("[data-focus]");
    (reading || wasReading.current ? marked : menu.querySelector<HTMLElement>("[role=switch]:not(:disabled)") ?? marked)?.focus({ preventScroll: true });
    wasReading.current = reading;
  }, [reading]);
  useResize(() => ref.current, () => place(ref.current!, opener), [opener]);
  useLayoutEffect(() => {
    const again = () => place(ref.current!, opener);
    addEventListener("resize", again);
    return () => removeEventListener("resize", again);
  }, [opener]);
  return (
    // Escape closes this menu alone: the keys behind it, such as the goal list's related work, do not hear it.
    <dialog ref={ref} class="profile-menu" aria-label={W.profile} data-testid="profile-menu" onClick={(e) => { if (onBackdrop(ref.current, e)) onClose(); }} onCancel={(e) => { e.preventDefault(); onClose(); }} onKeyDown={(e) => { if (e.key === "Escape") e.stopPropagation(); }}>
      {reading ? <Notices onBack={() => setReading(false)} onClose={onClose} /> : (
        <>
          <div class="profile-top"><span class="profile-me"><PersonMark /><span class="one-line">{personName(store)}</span></span><button type="button" class="tool" aria-label={W.act(W.profile, W.close)} onClick={onClose} data-testid="profile-close"><CloseIcon /></button></div>
          <ProfileRows dnd={dnd} onRead={() => setReading(true)} onClose={onClose} />
        </>
      )}
    </dialog>
  );
}

/** Do-not-disturb and the scheme are set only in this menu; its button marks do-not-disturb only while it is on. */
export function ProfileMenu() {
  const { store, wide, page } = useApp(), [open, setOpen] = useState(false), opener = useRef<HTMLButtonElement>(null), dnd = useDndStatus();
  const name = personName(store), unread = store.get("notices")?.unread, quiet = dnd.value?.active === true;
  return (
    <>
      <div class="me-controls group-card">
        <button ref={opener} type="button" class="person-face profile-row" data-testid="person" title={name} aria-haspopup={wide ? "dialog" : undefined} aria-expanded={wide ? open : undefined} onClick={() => wide ? setOpen(true) : openPage("profile")}
          aria-label={[`${name} ${W.profile}`, unread ? W.unread(unread) : "", quiet ? `${W.dnd} ${W.dndOn}` : ""].filter(Boolean).join(SEP)}>
          <span class="one-line">{name}</span>
          <span class="person-mark"><PersonMark />{unread ? <span class="person-unread" aria-hidden="true" /> : null}</span>
          {quiet ? <span class="person-quiet" aria-hidden="true" data-testid="dnd-mark"><QuietIcon /></span> : null}
          <Disclosure />
        </button>
        {!open && !page && <><DndSwitch dnd={dnd} /><ThemeSwitch /></>}
      </div>
      {wide && open && opener.current ? <Menu opener={opener.current} dnd={dnd} onClose={() => setOpen(false)} /> : null}
      {page === "notices" ? <Notices onBack={back} onClose={() => setOpen(false)} /> : page === "profile" ? (
        <PhonePage title={W.profile} testid="profile-menu" closeId="profile-close">
          <div class="profile-top"><span class="profile-me"><PersonMark /><span class="one-line">{name}</span></span></div>
          <ProfileRows dnd={dnd} onRead={() => openPage("notices")} onClose={() => setOpen(false)} />
        </PhonePage>
      ) : null}
    </>
  );
}
