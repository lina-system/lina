import type { ComponentChildren } from "preact";

function Icon({ children, size = 18 }: { children: ComponentChildren; size?: number }) {
  return (
    <svg class="icon icon-stroke" width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="var(--icon-stroke)" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">
      {children}
    </svg>
  );
}

export const BrandIcon = () => <svg class="icon" width="28" height="28" viewBox="0 0 28 28" fill="currentColor" aria-hidden="true" focusable="false"><path d="M2 4a3 3 0 0 1 6 0v15h13a3 3 0 1 1 0 6H5q-3 0-3-3zM17 0q0 9 9 9-9 0-9 9 0-9-9-9 9 0 9-9" /></svg>;
export const FeedIcon = () => <Icon><path d="M12 5v16" /><path d="M20.001 19A2 2 0 0 0 22 17V5a2 2 0 0 0-1.999-2L16 3.002A5 5 0 0 0 12 5a5 5 0 0 0-4-2H4a2 2 0 0 0-2 2v12a2 2 0 0 0 1.999 2H8a5 5 0 0 1 4 2 5 5 0 0 1 4-2z" /></Icon>;
export const FunnelIcon = () => <Icon><path d="M10 20a1 1 0 0 0 .553.895l2 1A1 1 0 0 0 14 21v-7a2 2 0 0 1 .517-1.341L21.74 4.67A1 1 0 0 0 21 3H3a1 1 0 0 0-.742 1.67l7.225 7.989A2 2 0 0 1 10 14z" /></Icon>;
export const GearIcon = () => <Icon><path d="M9.671 4.136a2.34 2.34 0 0 1 4.659 0 2.34 2.34 0 0 0 3.319 1.915 2.34 2.34 0 0 1 2.33 4.033 2.34 2.34 0 0 0 0 3.831 2.34 2.34 0 0 1-2.33 4.033 2.34 2.34 0 0 0-3.319 1.915 2.34 2.34 0 0 1-4.659 0 2.34 2.34 0 0 0-3.32-1.915 2.34 2.34 0 0 1-2.33-4.033 2.34 2.34 0 0 0 0-3.831A2.34 2.34 0 0 1 6.35 6.051a2.34 2.34 0 0 0 3.319-1.915" /><circle cx="12" cy="12" r="3" /></Icon>;
export const HomeIcon = () => <Icon><path d="M15 21v-8a1 1 0 0 0-1-1h-4a1 1 0 0 0-1 1v8" /><path d="M3 10a2 2 0 0 1 .709-1.528l7-6a2 2 0 0 1 2.582 0l7 6A2 2 0 0 1 21 10v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" /></Icon>;
export const TodosIcon = () => <Icon><path d="m3 17 2 2 4-4M3 7l2 2 4-4M13 6h8M13 12h8M13 18h8" /></Icon>;
export const DoneIcon = () => <Icon><rect width="18" height="18" x="3" y="3" rx="2" /><path d="m16 9-5.5 5.5L8 12" /></Icon>;
export const CalendarIcon = () => <Icon><rect x="3" y="5" width="18" height="16" rx="3" /><path d="M7 3v4m10-4v4M3 10h18" /></Icon>;
export const SlidersIcon = () => <Icon><path d="M3 7h4m4 0h10M3 17h10m4 0h4M11 7a2 2 0 1 1-4 0 2 2 0 1 1 4 0M17 17a2 2 0 1 1-4 0 2 2 0 1 1 4 0" /></Icon>;
export const CheckIcon = () => <Icon size={18}><path d="m5.5 12.5 4 4 9-9" /></Icon>;
export const BellIcon = () => <Icon><path d="M6.5 16.5V11a5.5 5.5 0 0 1 11 0v5.5l1.5 1.5H5z" /><path d="M10 20a2 2 0 0 0 4 0" /></Icon>;
export const MenuIcon = () => <Icon size={22}><path d="M4.5 7h15M4.5 12h15M4.5 17h15" /></Icon>;
export const DockIcon = () => <Icon><rect x="3" y="3" width="18" height="18" rx="2" /><path d="M9 3v18" /></Icon>;
export const TargetIcon = () => <Icon><path d="M21 12a9 9 0 1 1-9-9M16 12a4 4 0 1 1-4-4M12 12l9-9m-4 0v4h4" /></Icon>;
export const TrendIcon = () => <Icon size={16}><path d="M3 3v16a2 2 0 0 0 2 2h16m0-12-5 5-4-4-3 3" /></Icon>;
export const HelpIcon = () => <Icon size={16}><path d="M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0M9 9.5a3 2.5 0 0 1 6 0c0 2-2 2-3 3.5M12 17h.01" /></Icon>;
export const BookmarkIcon = () => <Icon size={17}><path d="M17 3a2 2 0 0 1 2 2v15a1 1 0 0 1-1.496.868l-4.512-2.578a2 2 0 0 0-1.984 0l-4.512 2.578A1 1 0 0 1 5 20V5a2 2 0 0 1 2-2z" /></Icon>;
export const PencilIcon = () => <Icon size={17}><path d="M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497zM15 5l4 4" /></Icon>;
export const MoreIcon = () => <Icon><circle cx="12" cy="12" r="1" /><circle cx="19" cy="12" r="1" /><circle cx="5" cy="12" r="1" /></Icon>;
export const CloseIcon = () => <Icon><path d="M6 6l12 12M6 18 18 6" /></Icon>;
export const LinkIcon = () => <Icon size={16}><path transform="rotate(-45 12 12)" d="M9.5 16.5H7a4.5 4.5 0 0 1 0-9h2.5M14.5 7.5H17a4.5 4.5 0 0 1 0 9h-2.5M8.5 12h7" /></Icon>;
export const ActivityIcon = () => <Icon size={19}><path d="M3 12h4l3-7 4 14 3-7h4" /></Icon>;
export const PanelIcon = () => <Icon size={20}><rect x="3.5" y="5" width="17" height="14" rx="3" /><path d="M14.5 5v14" /></Icon>;
export const SearchIcon = () => <Icon><path d="m21 21-4.34-4.34" /><circle cx="11" cy="11" r="8" /></Icon>;
export const BackIcon = () => <Icon size={22}><path d="M14.5 5.5 8 12l6.5 6.5" /></Icon>;
export const ChevronIcon = () => <Icon size={14}><path d="m9.5 6 6 6-6 6" /></Icon>;
export const CodeIcon = () => <Icon size={16}><path d="m8.5 7.5-4.5 4.5 4.5 4.5M15.5 7.5l4.5 4.5-4.5 4.5M13.5 5.5l-3 13" /></Icon>;
export const DocsIcon = () => <Icon size={16}><path d="M6.5 3.5h7l4 4v13h-11z" /><path d="M13.5 3.5v4h4M9 12h6M9 15.5h6" /></Icon>;
export const ResearchIcon = () => <Icon size={16}><circle cx="10.5" cy="10.5" r="6" /><path d="m15 15 5 5" /></Icon>;
export const DeviceKindIcon = () => <Icon size={16}><rect x="3.5" y="5" width="17" height="11" rx="2" /><path d="M9 19.5h6M12 16v3.5" /></Icon>;
export const NodeIcon = () => <Icon><path d="M2 4h20v12H2zM12 16v4m-5 0h10" /></Icon>;
export const ScenarioIcon = () => <Icon><path d="M13 5h8M13 12h8M13 19h8M3 17l2 2 4-4M3 7l2 2 4-4" /></Icon>;
export const EyeIcon = () => <Icon><path d="M2.062 12.348a1 1 0 0 1 0-.696 10.75 10.75 0 0 1 19.876 0 1 1 0 0 1 0 .696 10.75 10.75 0 0 1-19.876 0" /><circle cx="12" cy="12" r="3" /></Icon>;
export const SunIcon = () => <Icon><circle cx="12" cy="12" r="4" /><path d="M12 3v1.5M12 19.5V21M3 12h1.5M19.5 12H21M5.6 5.6l1.1 1.1M17.3 17.3l1.1 1.1M5.6 18.4l1.1-1.1M17.3 6.7l1.1-1.1" /></Icon>;
export const MoonIcon = () => <Icon><path d="M20 14.5A8.5 8.5 0 1 1 9.5 4a7 7 0 0 0 10.5 10.5z" /></Icon>;
export const ReportIcon = () => <Icon><path d="M6.5 3.5h7.5l4 4v13h-11.5z" /><path d="M14 3.5v4h4M9.5 12h5.5M9.5 15h5.5M9.5 18h3.5" /></Icon>;
export const ChatIcon = () => <Icon><path d="M4 5h16v11h-8.5L7 20v-4H4z" /></Icon>;
export const NoteIcon = () => <Icon><path d="M6 3.5h12v17H6zM9.5 3.5v17M12.5 8h3M12.5 11.5h3" /></Icon>;
export const FolderIcon = () => <Icon><path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z" /></Icon>;
export const WarnIcon = () => <Icon><path d="M12 4 21 19.5H3z" /><path d="M12 10v4.5M12 17v.01" /></Icon>;
export const FileIcon = () => <Icon><path d="M6.5 3.5h7.5l4 4v13h-11.5z" /><path d="M14 3.5v4h4" /></Icon>;
export const WarningIcon = () => <Icon><path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3M12 9v4M12 17h.01" /></Icon>;
export const LockIcon = () => <Icon size={17}><rect x="5.5" y="10.5" width="13" height="9.5" rx="2" /><path d="M8.5 10.5V8a3.5 3.5 0 0 1 7 0v2.5" /></Icon>;
export const PlusIcon = () => <Icon size={20}><path d="M12 5v14M5 12h14" /></Icon>;
export const ExpandIcon = ({ open }: { open: boolean }) => <Icon size={22}><path d={open ? "m5.5 9 6.5 6.5L18.5 9" : "m5.5 15 6.5-6.5 6.5 6.5"} /></Icon>;
export const BotIcon = () => <Icon><rect x="4.5" y="8.5" width="15" height="11" rx="2.5" /><path d="M12 8.5V5H9M2 13.5v2m20-2v2M9.5 13v2m5-2v2" /></Icon>;
export const ChartIcon = () => <Icon><path d="M4 4v16h16M8.5 16v-4m4 4V7m4 9v-6" /></Icon>;
export const CpuIcon = () => <Icon><rect x="5.5" y="5.5" width="13" height="13" rx="2" /><rect x="9.5" y="9.5" width="5" height="5" rx="1" /><path d="M9 2.5v3m6-3v3m-6 13v3m6-3v3M2.5 9h3m-3 6h3m13-6h3m-3 6h3" /></Icon>;
export const PlugIcon = () => <Icon><path d="M9 3v5m6-5v5M6.5 8h11v3a5.5 5.5 0 0 1-11 0zM12 16.5V21" /></Icon>;
export const LaptopIcon = () => <Icon><rect x="5" y="5" width="14" height="10" rx="1.5" /><path d="M2.5 18.5h19" /></Icon>;
export const ServerIcon = () => <Icon><rect x="3.5" y="4" width="17" height="7" rx="2" /><rect x="3.5" y="13" width="17" height="7" rx="2" /><path d="M7 7.5h.01M7 16.5h.01" /></Icon>;
export const HistoryIcon = () => <Icon><path d="M4 5v4h4M4.3 9A8.5 8.5 0 1 1 3.5 12M12 7.5V12l3 2" /></Icon>;
export const ErrorIcon = () => <Icon><circle cx="12" cy="12" r="8.5" /><path d="M12 7.5v5m0 3.5h.01" /></Icon>;
export const CopyIcon = () => <Icon size={16}><rect x="8" y="8" width="12" height="12" rx="2" /><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2" /></Icon>;
export const RetryIcon = () => <Icon size={16}><path d="M20 5v5h-5M4 19v-5h5M19.2 10A8 8 0 0 0 5.6 7.6L4 9.5m.8 4.5a8 8 0 0 0 13.6 2.4l1.6-1.9" /></Icon>;
export const DriveIcon = () => <Icon><path d="M3 13h18M6 5h12l3 8v6H3v-6zM7 16h.01M11 16h.01" /></Icon>;
export const LanguageIcon = () => <Icon><circle cx="12" cy="12" r="8.5" /><path d="M3.5 12h17M12 3.5q-7.5 8.5 0 17M12 3.5q7.5 8.5 0 17" /></Icon>;
export const UndoIcon = () => <Icon><path d="M9 6 4 11l5 5M4 11h10.5a4.5 4.5 0 0 1 0 9H11" /></Icon>;
export const AlertIcon = () => <Icon><path d="M12 4 2.8 19.5h18.4zM12 10v4m0 2.5h.01" /></Icon>;
export const ReconnectingIcon = () => <Icon><path d="M21 12a9 9 0 1 1-6.2-8.56" /></Icon>;
export const OfflineIcon = () => <Icon><path d="M12 20h.01M8.5 16.4a5 5 0 0 1 7 0M5 12.9a10 10 0 0 1 5.2-2.7M19 12.9a10 10 0 0 0-2-1.5M2 8.8a15 15 0 0 1 4.2-2.6M22 8.8a15 15 0 0 0-11.3-3.8M2 2l20 20" /></Icon>;
