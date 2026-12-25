import { href } from "../router";
import { FeedIcon, FolderIcon, GearIcon, HomeIcon, ScenarioIcon, ServerIcon, TodosIcon } from "../ui/icons";
import { PersonMark, useApp } from "../ui/parts";
import { usageWords as U } from "../../../client/src/usage-words";
import { W } from "../../../client/src/words";
import { Appearance } from "./appearance";
import { PinnedMeTools } from "../views/tool-pins";
import { ProfileMenu } from "./profile-menu";
import { ScenarioRow } from "./scenarios";
import { Group, SettingRow } from "./settings-parts";

function MeIcon() {
  const { store } = useApp();
  return <span class="tab-face"><PersonMark />
    <span class="state-dot" data-tone={store.live === "open" && !store.offline ? "online" : undefined} data-testid="tab-presence" aria-hidden="true" />
    {!!store.get("notices")?.unread && <span class="person-unread" aria-label={W.bell} data-testid="bell-dot" />}
  </span>;
}

const home = { id: "home", label: W.home, icon: HomeIcon } as const, feed = { id: "feed", label: W.feed, icon: FeedIcon } as const;
const desk = { id: "desk", label: W.desk, icon: FolderIcon } as const, me = { id: "settings", label: W.me, icon: MeIcon } as const;
export const destinations = [home, feed, desk, me] as const;
/** The phone bar. On a wide window to-dos are reached from Home's list. */
export const phoneTabs = [home, { id: "todos", label: W.todos, icon: TodosIcon }, desk, feed, me] as const;

const NAMES_SHOWN = 3;

export function MeScreen() {
  const nodes = useApp().store.get("devices")?.nodes.map((node) => node.name);
  const named = nodes && ([nodes.slice(0, NAMES_SHOWN).join(", "), nodes.length > NAMES_SHOWN && W.more(nodes.length - NAMES_SHOWN)].filter(Boolean).join(" ") || W.empty);
  return <div class="list settings me-screen" data-testid="screen-me">
    <div class="me-column"><ProfileMenu /><PinnedMeTools /></div>
    <div class="me-column">
      <Appearance />
      <Group title={W.moreLinks}>
        <SettingRow to={href({ name: "settings" })} title={W.settings} sub={[W.bell, W.agents, U.page, W.machine].join(", ")} lead={<span class="me-icon"><GearIcon /></span>} testid="me-settings" />
        <SettingRow to={href({ name: "setting", page: "device" })} title={W.nodes} sub={named} lead={<span class="me-icon"><ServerIcon /></span>} testid="nav-nodes" />
        <ScenarioRow lead={<span class="me-icon"><ScenarioIcon /></span>} />
      </Group>
    </div>
  </div>;
}
