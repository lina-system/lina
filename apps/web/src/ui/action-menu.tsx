import type { ComponentChildren, RefObject } from "preact";
import { useLayoutEffect, useRef } from "preact/hooks";
import { useApp, useDismiss } from "./parts";

type Props = {
  readonly box: RefObject<HTMLDivElement | null>; readonly label: string; readonly testid: string; readonly children: ComponentChildren;
  /** A press outside this closes the menu; the menu itself unless its button counts as inside. */
  readonly within?: RefObject<HTMLElement | null>;
  /** `key` is the key in the menu that closed it, for a caller that then gives the focus back. */
  readonly onClose: (key?: "Escape" | "Tab") => void;
  readonly onContextMenu?: (e: MouseEvent) => void;
};

/** An open menu of actions: its first entry takes the focus, the arrow keys go round, and Escape, Tab, a press outside, Search or a page closes it. */
export function ActionMenu({ box, within = box, label, testid, onClose, onContextMenu, children }: Props) {
  const { page } = useApp(), openedOn = useRef(page);
  const items = () => [...box.current!.querySelectorAll("button")];
  useLayoutEffect(() => items()[0].focus({ preventScroll: true }), []);
  useDismiss(true, onClose, { ref: within, preventDefault: true });
  // Search or a page opened from the keyboard takes the menu's place.
  useLayoutEffect(() => { if (page !== openedOn.current) onClose(); }, [page]);
  const onKeyDown = (e: KeyboardEvent) => {
    // Escape closes this menu alone: related work or a page that is open beside it stays.
    if (e.key === "Escape") { e.preventDefault(); onClose("Escape"); return; }
    if (e.key === "Tab") { onClose("Tab"); return; }
    const all = items(), now = all.indexOf(document.activeElement as HTMLButtonElement);
    const next = e.key === "ArrowDown" ? now + 1 : e.key === "ArrowUp" ? now - 1 : e.key === "Home" ? 0 : e.key === "End" ? -1 : null;
    if (next === null) return;
    e.preventDefault();
    all.at(next % all.length)!.focus({ preventScroll: true });
  };
  return <div ref={box} class="action-menu" role="menu" aria-label={label} data-testid={testid} onKeyDown={onKeyDown} onContextMenu={onContextMenu}>{children}</div>;
}

export const MenuEntry = ({ icon, name, testid, act }: { icon: ComponentChildren; name: string; testid?: string; act: () => void }) =>
  <button type="button" role="menuitem" tabIndex={-1} data-testid={testid} onPointerMove={e => e.currentTarget.focus({ preventScroll: true })} onClick={act}>{icon}<span>{name}</span></button>;
