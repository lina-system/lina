import { useEffect, useState } from "preact/hooks";
import { readStorage, writeStorage } from "../../client/src/data/storage";

export type Theme = "light" | "dark";

// The inline script in index.html reads the same key before the first paint, so a chosen scheme never flashes the other.
const KEY = "lina-app:theme";
const SYSTEM_DARK = "(prefers-color-scheme: dark)";
const watchers = new Set<() => void>();
let bars: { readonly meta: HTMLMetaElement; readonly media: string }[] | null = null;

function chosen(): Theme | null {
  const kept = readStorage(KEY);
  return kept === "light" || kept === "dark" ? kept : null;
}

const system = (): Theme => (typeof window.matchMedia === "function" && window.matchMedia(SYSTEM_DARK).matches ? "dark" : "light");

export const currentTheme = (): Theme => chosen() ?? system();

// tokens.css reads data-theme on the root. The browser bar's two colours follow the system through their media, so a
// choice overrides that media and no choice restores it.
function apply(): void {
  const theme = chosen(), root = document.documentElement;
  if (theme) root.dataset.theme = theme;
  else delete root.dataset.theme;
  bars ??= [...document.querySelectorAll<HTMLMetaElement>('meta[name="theme-color"]')].map((meta) => ({ meta, media: meta.media }));
  for (const { meta, media } of bars) meta.media = !theme ? media : media.includes(theme) ? "all" : "not all";
  for (const tell of watchers) tell();
}

export function chooseTheme(theme: Theme): void {
  writeStorage(KEY, theme);
  apply();
}

export function bindTheme(): void {
  apply();
  // A storage event comes only from another window: this one follows the choice made there.
  window.addEventListener("storage", (event) => { if (event.key === KEY) apply(); });
}

export function useTheme(): Theme {
  const [theme, setTheme] = useState(currentTheme);
  useEffect(() => {
    const update = () => setTheme(currentTheme());
    const media = typeof window.matchMedia === "function" ? window.matchMedia(SYSTEM_DARK) : null;
    watchers.add(update);
    media?.addEventListener("change", update);
    return () => { watchers.delete(update); media?.removeEventListener("change", update); };
  }, []);
  return theme;
}
