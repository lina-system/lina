import { href } from "../router";
import { FeedIcon, FolderIcon, GearIcon, HomeIcon, QuietIcon, ScenarioIcon, ServerIcon } from "../ui/icons";
import { PersonMark, useApp } from "../ui/parts";
import { W } from "../../../client/src/words";
import { Appearance } from "./appearance";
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

export const destinations = [
  { id: "home", label: W.home, icon: HomeIcon },
  { id: "feed", label: W.feed, icon: FeedIcon },
  { id: "desk", label: W.desk, icon: FolderIcon },
  { id: "settings", label: W.me, icon: MeIcon },
] as const;

const NAMES_SHOWN = 3;

export function MeScreen() {
  const nodes = useApp().store.get("devices")?.nodes.map((node) => node.name);
  const named = nodes && ([nodes.slice(0, NAMES_SHOWN).join(", "), nodes.length > NAMES_SHOWN && W.more(nodes.length - NAMES_SHOWN)].filter(Boolean).join(" ") || W.empty);
  return <div class="list settings me-screen" data-testid="screen-me">
    <div class="me-column"><ProfileMenu /></div>
    <div class="me-column">
      <Appearance />
      <Group title={W.moreLinks}>
        <SettingRow to={href({ name: "settings" })} title={W.settings} sub={[W.bell, W.agents, W.models, W.machine].join(", ")} lead={<span class="me-icon"><GearIcon /></span>} testid="me-settings" />
        <SettingRow to={href({ name: "setting", page: "device" })} title={W.nodes} sub={named} lead={<span class="me-icon"><ServerIcon /></span>} testid="nav-nodes" />
        <ScenarioRow lead={<span class="me-icon"><ScenarioIcon /></span>} />
      </Group>
    </div>
  </div>;
}
