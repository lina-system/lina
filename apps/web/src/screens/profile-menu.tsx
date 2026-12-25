import { useLayoutEffect, useRef, useState } from "preact/hooks";
import { back, href, linkClick, openPage } from "../router";
import { BackIcon, BellIcon, ChevronIcon, ExpandIcon, GearIcon } from "../ui/icons";
import { Disclosure, onBackdrop, PersonMark, personName, useApp, useResize } from "../ui/parts";
import { PhonePage } from "../ui/phone-page";
import { SEP, W } from "../../../client/src/words";
import { SchemeRow } from "./appearance";
import { NoticeList, useNotices } from "./bell";
import { NotificationSwitch } from "./notification-switch";
import { Group, Lines } from "./settings-parts";
import "./profile-menu.css";

const OVERLAP = 6;
const EDGE = 10;
type Layer = "menu" | "notices";

/** The menu drops over the lower edge of the owner's card. */
function place(dialog: HTMLElement, card: HTMLElement) {
  const at = card.getBoundingClientRect();
  dialog.style.setProperty("--menu-left", `${Math.max(EDGE, Math.min(at.left, innerWidth - dialog.offsetWidth - EDGE))}px`);
  dialog.style.setProperty("--menu-top", `${Math.max(EDGE, Math.min(at.bottom - OVERLAP, innerHeight - dialog.offsetHeight - EDGE))}px`);
}

function Notices({ onBack, onClose }: { onBack: () => void; onClose: () => void }) {
  const notices = useNotices(), { wide } = useApp(), list = <NoticeList notices={notices} onOpen={onClose} />;
  if (!wide) return <PhonePage title={W.bell} testid="notices" closeId="close-notices" onScroll={notices.onScroll}>{list}</PhonePage>;
  return (
    <div class="profile-notices" data-testid="notices" onScroll={notices.onScroll}>
      <div class="notices-head"><button type="button" class="tool" aria-label={W.back} onClick={onBack} data-focus data-testid="close-notices"><BackIcon /></button><h2>{W.bell}</h2></div>
      {list}
    </div>
  );
}

function ProfileRows({ onRead, onLeave, onClose }: { onRead: () => void; onLeave: () => void; onClose?: () => void }) {
  const { store } = useApp(), unread = store.get("notices")?.unread;
  return <>
    <button type="button" class="profile-row" onClick={onRead} data-focus data-testid="bell"><BellIcon /><span>{W.bell}{unread ? <span data-testid="bell-unread">{SEP}{W.unread(unread)}</span> : null}</span><ChevronIcon /></button>
    <NotificationSwitch />
    <SchemeRow />
    <a class="profile-row" href={href({ name: "settings" })} onClick={(e) => { onLeave(); linkClick(e); }} data-testid="profile-settings"><GearIcon /><span>{W.settings}</span><ChevronIcon /></a>
    {onClose ? <button type="button" class="profile-row" aria-label={W.act(W.profile, W.close)} onClick={onClose} data-testid="profile-close"><span>{W.act(W.profile, W.close)}</span><small aria-hidden="true">{W.escKey}</small></button> : null}
  </>;
}

function Menu({ opener, card, layer, onClose }: { opener: HTMLElement; card: HTMLElement; layer: Layer; onClose: () => void }) {
  const ref = useRef<HTMLDialogElement>(null), [reading, setReading] = useState(layer === "notices");
  useLayoutEffect(() => {
    const dialog = ref.current!;
    dialog.showModal();
    return () => { dialog.close(); opener.focus({ preventScroll: true }); };
  }, [opener]);
  // The menu lands on its notices row, and the notices on their way back.
  useLayoutEffect(() => { ref.current!.querySelector<HTMLElement>("[data-focus]")?.focus({ preventScroll: true }); }, [reading]);
  useResize(() => ref.current, () => place(ref.current!, card), [card]);
  useLayoutEffect(() => {
    const again = () => place(ref.current!, card);
    addEventListener("resize", again);
    return () => removeEventListener("resize", again);
  }, [card]);
  return (
    // Escape closes this menu alone: the keys behind it, such as the goal list's related work, do not hear it.
    <dialog ref={ref} class="profile-menu" aria-label={W.profile} data-testid="profile-menu" onClick={(e) => { if (onBackdrop(ref.current, e)) onClose(); }} onCancel={(e) => { e.preventDefault(); onClose(); }} onKeyDown={(e) => { if (e.key === "Escape") e.stopPropagation(); }}>
      {reading ? <Notices onBack={() => layer === "notices" ? onClose() : setReading(false)} onClose={onClose} /> : <ProfileRows onRead={() => setReading(true)} onLeave={onClose} onClose={onClose} />}
    </dialog>
  );
}

/** The owner's card and the quick settings, with the menu and the notices they open. */
export function ProfileMenu() {
  const { store, wide, page } = useApp(), [open, setOpen] = useState<{ layer: Layer; opener: HTMLElement } | null>(null), card = useRef<HTMLButtonElement>(null);
  const name = personName(store), agents = store.get("agents")?.agents, unread = store.get("notices")?.unread, close = () => setOpen(null);
  const show = (layer: Layer) => (e: { currentTarget: HTMLElement }) => wide ? setOpen({ layer, opener: e.currentTarget }) : openPage(layer === "menu" ? "profile" : "notices");
  return (
    <>
      <button ref={card} type="button" class="person-face group-card" data-testid="person" title={name} aria-haspopup={wide ? "dialog" : undefined} aria-expanded={wide ? open?.layer === "menu" : undefined} onClick={show("menu")}
        aria-label={[`${name} ${W.profile}`, unread ? W.unread(unread) : ""].filter(Boolean).join(SEP)}>
        <span class="person-mark"><PersonMark /></span>
        <span class="lines"><strong class="one-line">{name}</strong>{agents ? <span>{W.agentCount(agents.length)}</span> : null}</span>
        <span class="person-more"><ExpandIcon open /></span>
      </button>
      <Group title={W.quickSettings} testid="me-quick">
        <li class="row settings-row"><button type="button" class="row-button" aria-haspopup={wide ? "dialog" : undefined} onClick={show("notices")} data-testid="me-bell">
          <span class="me-icon"><BellIcon /></span><Lines title={W.bell} sub={unread !== undefined ? W.unread(unread) : store.status("notices") === "pending" ? W.loading : W.readFailed()} /><Disclosure />
        </button></li>
        <li class="row settings-row"><NotificationSwitch /></li>
      </Group>
      {wide && open && card.current ? <Menu opener={open.opener} card={card.current} layer={open.layer} onClose={close} /> : null}
      {page === "notices" ? <Notices onBack={back} onClose={close} /> : page === "profile" ? (
        <PhonePage title={W.profile} testid="profile-menu" closeId="profile-close">
          <div class="profile-rows"><ProfileRows onRead={() => openPage("notices")} onLeave={close} /></div>
        </PhonePage>
      ) : null}
    </>
  );
}
