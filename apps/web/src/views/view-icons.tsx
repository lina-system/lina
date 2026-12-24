import type { ComponentChildren } from "preact";

const Icon = ({ children, size = 18 }: { children: ComponentChildren; size?: number }) => (
  <svg class="icon icon-stroke" width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="var(--icon-stroke)" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">{children}</svg>
);

export const ListIcon = () => <Icon size={30}><path d="M3 7l2 2 4-4M3 17l2 2 4-4M13 5h8M13 12h8M13 19h8" /></Icon>;
export const SoundIcon = () => <Icon size={20}><path d="M4 7V4a2 2 0 0 1 2-2h9l5 5v13a2 2 0 0 1-2 2M14 2v6h6M2 19v-3a6 6 0 0 1 12 0v3M2 18h4v4H2zM10 18h4v4h-4z" /></Icon>;
export const GoneIcon = () => <Icon size={28}><path d="M6 2.5h8.5L19 7v14.5H6zM14 2.5V7.5h5" /></Icon>;
export const LockIcon = () => <Icon size={28}><path d="M4 11h16v10H4zM7.5 11V7a4.5 4.5 0 0 1 9 0v4" /></Icon>;
export const UnreadIcon = () => <Icon size={28}><path d="M3 3l18 18M2 9a15 15 0 0 1 4.5-2.8M11 5a15 15 0 0 1 11 4M5.5 13a10 10 0 0 1 5-2.7M16 11.2a10 10 0 0 1 2.5 1.8M9 16.5a4.5 4.5 0 0 1 6 0M12 20h.01" /></Icon>;
export const AlertIcon = () => <Icon><path d="M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18M12 8v4.5M12 16h.01" /></Icon>;
export const AgainIcon = () => <Icon size={16}><path d="M3 12a9 9 0 0 1 15-6.7L21 8M21 3v5h-5M21 12a9 9 0 0 1-15 6.7L3 16M3 21v-5h5" /></Icon>;
export const PeopleIcon = () => <Icon><path d="M2 20v-2a6 6 0 0 1 12 0v2M11.5 7a3.5 3.5 0 1 1-7 0 3.5 3.5 0 0 1 7 0M15 4a3 3 0 0 1 0 6M16 13a6 6 0 0 1 6 6v1" /></Icon>;
export const WaveIcon = () => <Icon><path d="M2 10v3M6 6v11M10 3v18M14 8v7M18 5v13M22 10v3" /></Icon>;
export const PlayIcon = () => <Icon size={20}><path d="M6 4l14 8-14 8z" /></Icon>;
export const PauseIcon = () => <Icon size={20}><path d="M5 3h5v18H5zM14 3h5v18h-5z" /></Icon>;
export const RewindIcon = () => <Icon><path d="M3 3v5h5M3 8a10 10 0 1 1-1 4" /></Icon>;
