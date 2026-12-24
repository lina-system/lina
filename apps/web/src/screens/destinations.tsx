import { href } from "../router";
import { FeedIcon, FolderIcon, HomeIcon } from "../ui/icons";
import { PersonMark, useApp } from "../ui/parts";
import { W } from "../../../client/src/words";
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

export const destinations = [
  { id: "home", label: W.home, icon: HomeIcon },
  { id: "feed", label: W.feed, icon: FeedIcon },
  { id: "desk", label: W.desk, icon: FolderIcon },
  { id: "settings", label: W.me, icon: MeIcon },
] as const;

export function MeScreen() {
  return <div class="list settings me-screen" data-testid="screen-me">
    <ProfileMenu />
    <PinnedMeTools />
    <Group label={W.me}>
      <SettingRow to={href({ name: "settings" })} title={W.settings} testid="me-settings" />
      <SettingRow to={href({ name: "setting", page: "device" })} title={W.nodes} testid="nav-nodes" />
      <ScenarioRow />
    </Group>
  </div>;
}
