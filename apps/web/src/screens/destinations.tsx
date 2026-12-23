import { href } from "../router";
import { FeedIcon, FolderIcon, HomeIcon, QuietIcon, TodosIcon } from "../ui/icons";
import { PersonMark, useApp } from "../ui/parts";
import { W } from "../../../client/src/words";
import { useDndStatus } from "./dnd";
import { ProfileMenu } from "./profile-menu";
import { ScenarioRow } from "./scenarios";
import { Group, SettingRow } from "./settings-parts";

function MeIcon() {
  const { store } = useApp(), quiet = useDndStatus().value?.active;
  return <span class="tab-face"><PersonMark />
    {quiet && <span class="person-quiet" aria-label={`${W.dnd} ${W.dndOn}`} data-testid="tab-quiet"><QuietIcon /></span>}
    {!quiet && <span class="state-dot" data-tone={store.live === "open" && !store.offline ? "online" : undefined} data-testid="tab-presence" aria-hidden="true" />}
    {!!store.get("notices")?.unread && <span class="person-unread" aria-label={W.bell} data-testid="bell-dot" />}
  </span>;
}

const home = { id: "home", label: W.home, icon: HomeIcon } as const, feed = { id: "feed", label: W.feed, icon: FeedIcon } as const;
const desk = { id: "desk", label: W.desk, icon: FolderIcon } as const, me = { id: "settings", label: W.me, icon: MeIcon } as const;
export const destinations = [home, feed, desk, me] as const;
/** The phone bar. On a wide window to-dos are reached from Home's list. */
export const phoneTabs = [home, { id: "todos", label: W.todos, icon: TodosIcon }, desk, feed, me] as const;

export function MeScreen() {
  return <div class="list settings me-screen" data-testid="screen-me">
    <ProfileMenu />
    <Group label={W.me}>
      <SettingRow to={href({ name: "settings" })} title={W.settings} testid="me-settings" />
      <SettingRow to={href({ name: "setting", page: "device" })} title={W.nodes} testid="nav-nodes" />
      <ScenarioRow />
    </Group>
  </div>;
}
