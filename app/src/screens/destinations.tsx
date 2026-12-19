import { FeedIcon, FolderIcon, HomeIcon, SlidersIcon } from "../ui/icons";
import { useApp } from "../ui/parts";
import { W } from "../words";
import { ProfileMenu } from "./profile-menu";

export const destinations = [
  { id: "home", label: W.home, icon: HomeIcon },
  { id: "feed", label: W.feed, icon: FeedIcon },
  { id: "desk", label: W.desk, icon: FolderIcon },
  { id: "settings", label: W.settings, icon: SlidersIcon },
] as const;

export function RailFooter() { return <ProfileMenu />; }
export function SettingsProfile() { return useApp().wide ? null : <ProfileMenu />; }
