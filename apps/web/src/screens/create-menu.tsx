import type { ComponentChildren } from "preact";
import { useLayoutEffect, useRef, useState } from "preact/hooks";
import { firstChat } from "../../../client/src/model";
import { W } from "../../../client/src/words";
import { currentPath, navigate, parse, recentFor } from "../router";
import { askFocus, inReach } from "../ui/ask-focus";
import { ChatIcon, DoneIcon, PlusIcon } from "../ui/icons";
import { useApp, useDismiss } from "../ui/parts";
import { useSideNav } from "../ui/side-nav";

/** The rail's first button: what a person can start from any screen. */
export function CreateMenu() {
  const { model, store, page } = useApp(), side = useSideNav(), [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null), opener = useRef<HTMLButtonElement>(null), menu = useRef<HTMLDivElement>(null);
  const items = () => [...menu.current!.querySelectorAll("button")];
  useLayoutEffect(() => { if (open) items()[0].focus({ preventScroll: true }); }, [open]);
  useDismiss(open, () => setOpen(false), { ref: root, preventDefault: true });
  // Search or a page opened from the keyboard takes the menu's place.
  useLayoutEffect(() => setOpen(false), [page]);
  const route = parse(currentPath().at(-1)!);
  const message = () => {
    const recent = recentFor("home").map(hash => parse(hash)).find(seen => seen.name === "talk");
    const id = firstChat(model, route.name === "talk" ? route.id : route.name === "thread" ? route.agent : recent?.name === "talk" ? recent.id : store.get("settings")?.lina_agent);
    if (!id) return;
    // A detail that covers the chat keeps its field out of reach, so it gives way.
    if (route.name === "talk" && !page && id === route.id) return inReach("message") ? askFocus("message", true) : side.close(id, true);
    askFocus("message", false);
    navigate({ name: "talk", id }, { pick: "home" });
  };
  const todo = () => {
    if (route.name === "todos" && !page && inReach("todo")) return askFocus("todo", true);
    askFocus("todo", false);
    navigate({ name: "todos" }, { pick: "home" });
  };
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === "Escape") { e.preventDefault(); setOpen(false); opener.current?.focus({ preventScroll: true }); return; }
    if (e.key === "Tab") return setOpen(false);
    const all = items(), now = all.indexOf(document.activeElement as HTMLButtonElement);
    const next = e.key === "ArrowDown" ? now + 1 : e.key === "ArrowUp" ? now - 1 : e.key === "Home" ? 0 : e.key === "End" ? -1 : null;
    if (next === null) return;
    e.preventDefault();
    all.at(next % all.length)!.focus({ preventScroll: true });
  };
  const entry = (icon: ComponentChildren, name: string, testid: string, act: () => void) =>
    <button type="button" role="menuitem" tabIndex={-1} data-testid={testid} onPointerMove={e => e.currentTarget.focus({ preventScroll: true })} onClick={() => { setOpen(false); act(); }}>{icon}<span>{name}</span></button>;
  return <div ref={root} class="create">
    <button ref={opener} type="button" title={W.create} aria-label={W.create} aria-haspopup="menu" aria-expanded={open} disabled={!model.agents.length} data-testid="create" onClick={() => setOpen(!open)}><PlusIcon /></button>
    {open && <div ref={menu} class="action-menu" role="menu" aria-label={W.create} data-testid="create-menu" onKeyDown={onKeyDown}>
      {entry(<ChatIcon />, W.newMessage, "create-message", message)}
      {entry(<DoneIcon />, W.newTodo, "create-todo", todo)}
    </div>}
  </div>;
}
