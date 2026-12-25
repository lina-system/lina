import { useEffect, useState } from "preact/hooks";
import { readJson, writeJson } from "../../../client/src/data/storage";
import { VIEW_WORD, W } from "../../../client/src/words";
import type { ViewSummary } from "../../../client/src/views/view-model";
import { href, navigate } from "../router";
import { StarIcon } from "../screens/desk-icons";
import { Group, SettingRow } from "../screens/settings-parts";
import { PanelIcon } from "../ui/icons";
import { useApp } from "../ui/parts";
import { RailMenu } from "../ui/rail-menu";
import { useViews } from "./view-route";

/** Only ids, in the order they were pinned: names and access always come from the core's list. */
const KEY = "lina-app:tool-pins", watchers = new Set<() => void>();
const read = (): string[] => { const saved = readJson<unknown>("local", KEY, []); return Array.isArray(saved) ? [...new Set(saved.filter((id) => typeof id === "string"))] : []; };

function toggle(id: string) {
  const pins = read();
  writeJson("local", KEY, pins.includes(id) ? pins.filter((each) => each !== id) : [...pins, id]);
  for (const changed of watchers) changed();
}

export const forgetToolPins = () => writeJson("local", KEY, null);

function usePins(): readonly string[] {
  const [pins, setPins] = useState(read);
  useEffect(() => {
    const changed = () => setPins(read()), follow = (e: StorageEvent) => { if (e.key === KEY || e.key === null) changed(); };
    watchers.add(changed);
    window.addEventListener("storage", follow);
    return () => { watchers.delete(changed); window.removeEventListener("storage", follow); };
  }, []);
  return pins;
}

function usePinnedTools(pins: readonly string[]): readonly ViewSummary[] {
  const views = useViews();
  return pins.flatMap((id) => views?.find((view) => view.id === id) ?? []);
}

export function ToolPin({ view }: { view: ViewSummary }) {
  const { wide } = useApp(), pinned = usePins().includes(view.id);
  return <button type="button" class="desk-pin" aria-label={`${view.title} ${W.pinned}`} aria-pressed={pinned} onClick={() => toggle(view.id)}>{wide ? <StarIcon /> : pinned ? "★" : "☆"}</button>;
}

function RailTools({ pins }: { pins: readonly string[] }) {
  const tools = usePinnedTools(pins);
  return tools.length ? <RailMenu icon={<PanelIcon />} label={W.pinned} testid="pinned-tools"
    entries={tools.map(({ id, title }) => ({ key: id, icon: <PanelIcon />, name: title, act: () => navigate({ name: "view", id }, { pick: "desk" }) }))} /> : null;
}
export function PinnedRailTools() {
  const pins = usePins();
  return pins.length ? <RailTools pins={pins} /> : null;
}

function MeTools({ pins }: { pins: readonly string[] }) {
  const tools = usePinnedTools(pins);
  return tools.length ? <Group title={VIEW_WORD.views} testid="me-tools">{tools.map(({ id, title }) => <SettingRow key={id} to={href({ name: "view", id })} title={title} />)}</Group> : null;
}
export function PinnedMeTools() {
  const pins = usePins();
  return pins.length ? <MeTools pins={pins} /> : null;
}
