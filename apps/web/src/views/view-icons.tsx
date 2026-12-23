import type { ComponentChildren } from "preact";

const Icon = ({ children, size = 18 }: { children: ComponentChildren; size?: number }) => (
  <svg class="icon icon-stroke" width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="var(--icon-stroke)" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">{children}</svg>
);

export const ListIcon = () => <Icon size={30}><path d="M3 5l1.5 1.5L7 4M3 12l1.5 1.5L7 11M3 19l1.5 1.5L7 18M11 5.5h10M11 12.5h10M11 19.5h10" /></Icon>;
export const SoundIcon = () => <Icon size={20}><path d="M6 3h8l4 4v14H6zM9 17v-5l5-1v5M9 17a1.5 1.5 0 1 1-3 0M14 16a1.5 1.5 0 1 1-3 0" /></Icon>;
export const WaveIcon = () => <Icon><path d="M3 10v4M7 6v12M11 9v6M15 4v16M19 8v8M22 11v2" /></Icon>;
export const PlayIcon = () => <Icon size={20}><path d="M7 4l13 8-13 8z" /></Icon>;
export const PauseIcon = () => <Icon size={20}><path d="M8 5v14M16 5v14" /></Icon>;
export const RewindIcon = () => <Icon><path d="M3 4v6h6M4 10a8.5 8.5 0 1 1-1 5" /></Icon>;
