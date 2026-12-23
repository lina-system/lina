import { useRef, useState } from "preact/hooks";
import { firstChat } from "../../../client/src/model";
import { W } from "../../../client/src/words";
import { currentPath, navigate, parse, recentFor } from "../router";
import { ActionMenu, MenuEntry } from "../ui/action-menu";
import { askFocus } from "../ui/ask-focus";
import { ChatIcon, DoneIcon, PlusIcon } from "../ui/icons";
import { useApp } from "../ui/parts";

/** The rail's first button: what a person can start from any screen. */
export function CreateMenu() {
  const { model, store, page } = useApp(), [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null), opener = useRef<HTMLButtonElement>(null), menu = useRef<HTMLDivElement>(null);
  const route = parse(currentPath().at(-1)!);
  const message = () => {
    // A side panel without room beside the chat covers it, so the message needs the chat on its own.
    if (route.name === "talk" && !page && !document.querySelector("[inert] .agent-talk-form")) return askFocus("message", true);
    const recent = recentFor("home").map(hash => parse(hash)).find(seen => seen.name === "talk");
    const id = route.name === "talk" ? route.id : route.name === "thread" ? route.agent : firstChat(model, recent?.name === "talk" ? recent.id : store.get("settings")?.lina_agent);
    if (!id) return;
    askFocus("message", false);
    navigate({ name: "talk", id }, { pick: "home" });
  };
  const todo = () => {
    if (route.name === "todos" && !page) return askFocus("todo", true);
    askFocus("todo", false);
    navigate({ name: "todos" }, { pick: "home" });
  };
  const close = (key?: "Escape" | "Tab") => { setOpen(false); if (key === "Escape") opener.current?.focus({ preventScroll: true }); };
  return <div ref={root} class="create">
    <button ref={opener} type="button" title={W.create} aria-label={W.create} aria-haspopup="menu" aria-expanded={open} disabled={!model.agents.length} data-testid="create" onClick={() => setOpen(!open)}><PlusIcon /></button>
    {open && <ActionMenu box={menu} within={root} label={W.create} testid="create-menu" onClose={close}>
      <MenuEntry icon={<ChatIcon />} name={W.newMessage} testid="create-message" act={() => { setOpen(false); message(); }} />
      <MenuEntry icon={<DoneIcon />} name={W.newTodo} testid="create-todo" act={() => { setOpen(false); todo(); }} />
    </ActionMenu>}
  </div>;
}
