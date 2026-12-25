import type { ComponentChildren } from "preact";
import { useLayoutEffect, useRef, useState } from "preact/hooks";
import { useDismiss } from "./parts";

export interface RailEntry { readonly key: string; readonly icon: ComponentChildren; readonly name: string; readonly act: () => void }

/** A rail button that opens a menu of actions beside it. */
export function RailMenu({ icon, label, testid, entries }: { icon: ComponentChildren; label: string; testid: string; entries: readonly RailEntry[] }) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null), opener = useRef<HTMLButtonElement>(null), menu = useRef<HTMLDivElement>(null);
  const items = () => [...menu.current!.querySelectorAll("button")];
  useLayoutEffect(() => {
    if (!open) return;
    menu.current!.style.setProperty("--menu-top", `${menu.current!.getBoundingClientRect().top}px`);
    items()[0].focus({ preventScroll: true });
  }, [open]);
  // The entry in hand can go away while the menu is open.
  useLayoutEffect(() => { if (open && document.activeElement === document.body) items()[0]?.focus({ preventScroll: true }); }, [entries.map((entry) => entry.key).join("\n")]);
  useDismiss(open, () => setOpen(false), { ref: root, preventDefault: true });
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === "Escape") { e.preventDefault(); setOpen(false); opener.current?.focus({ preventScroll: true }); return; }
    if (e.key === "Tab") return setOpen(false);
    const all = items(), now = all.indexOf(document.activeElement as HTMLButtonElement);
    const next = e.key === "ArrowDown" ? now + 1 : e.key === "ArrowUp" ? now - 1 : e.key === "Home" ? 0 : e.key === "End" ? -1 : null;
    if (next === null) return;
    e.preventDefault();
    all.at(next % all.length)!.focus();
  };
  return <div ref={root} class={testid}>
    <button ref={opener} type="button" title={label} aria-label={label} aria-haspopup="menu" aria-expanded={open} data-testid={testid} onClick={() => setOpen(!open)}>{icon}</button>
    {open && <div ref={menu} class="action-menu" role="menu" aria-label={label} onKeyDown={onKeyDown}>
      {entries.map(({ key, icon, name, act }) => <button key={key} type="button" role="menuitem" tabIndex={-1} onPointerMove={e => e.currentTarget.focus({ preventScroll: true })} onClick={() => { setOpen(false); act(); }}>{icon}<span class="one-line">{name}</span></button>)}
    </div>}
  </div>;
}
