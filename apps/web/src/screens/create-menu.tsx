import { firstChat } from "../../../client/src/model";
import { W } from "../../../client/src/words";
import { currentPath, navigate, parse, recentFor } from "../router";
import { askFocus } from "../ui/ask-focus";
import { ChatIcon, DoneIcon, PlusIcon } from "../ui/icons";
import { useApp } from "../ui/parts";
import { RailMenu } from "../ui/rail-menu";

/** The rail's first button: what a person can start from any screen. */
export function CreateMenu() {
  const { model, store, page } = useApp();
  const route = parse(currentPath().at(-1)!);
  const message = () => {
    if (route.name === "talk" && !page) return askFocus("message", true);
    const recent = recentFor("home").map(hash => parse(hash)).find(seen => seen.name === "talk");
    const id = route.name === "thread" ? route.agent : firstChat(model, recent?.name === "talk" ? recent.id : store.get("settings")?.lina_agent);
    if (!id) return;
    askFocus("message", false);
    navigate({ name: "talk", id }, { pick: "home" });
  };
  const todo = () => {
    if (route.name === "todos" && !page) return askFocus("todo", true);
    askFocus("todo", false);
    navigate({ name: "todos" }, { pick: "home" });
  };
  return <RailMenu kind="create" icon={<PlusIcon />} label={W.create} testid="create" menuTestid="create-menu" disabled={!model.agents.length} entries={[
    { key: "message", icon: <ChatIcon />, name: W.newMessage, testid: "create-message", act: message },
    { key: "todo", icon: <DoneIcon />, name: W.newTodo, testid: "create-todo", act: todo },
  ]} />;
}
