import { useEffect, useRef } from "preact/hooks";

const FORM = ".agent-talk-form";
let asked = false, shown: (() => void) | null = null;

/** Hands the keyboard to the chat's message field. After a navigation the field takes it once the new screen is drawn, also when it was there before. */
export function askFocus(onScreen: boolean): void {
  asked = true;
  if (onScreen) shown?.();
}

export function useAskedFocus(focus: () => void): void {
  const latest = useRef(focus);
  latest.current = focus;
  useEffect(() => {
    // A field that a panel still covers waits: it draws again once it is uncovered.
    const take = () => { if (asked && [...document.querySelectorAll(FORM)].some(form => !form.closest("[inert]"))) { asked = false; latest.current(); } };
    shown = take;
    take();
    return () => { if (shown === take) shown = null; };
  });
}
