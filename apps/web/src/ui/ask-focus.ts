import { useEffect, useRef } from "preact/hooks";

type Field = "message" | "todo";
let asked: Field | null = null;
const shown = new Map<Field, () => void>();
const FORM = { message: ".agent-talk-form", todo: ".quick-add-form" };

/** Whether a person could type in the field now: it is drawn, and nothing covers it. */
export const inReach = (field: Field) => [...document.querySelectorAll(FORM[field])].some(form => !form.closest("[inert]"));

/** Hands the keyboard to a field. After a navigation the field takes it once the new screen is drawn, also when it was there before. */
export function askFocus(field: Field, onScreen: boolean): void {
  asked = field;
  if (onScreen) shown.get(field)?.();
}

export function useAskedFocus(field: Field, focus: () => void): void {
  const latest = useRef(focus);
  latest.current = focus;
  useEffect(() => {
    const take = () => { if (asked === field && inReach(field)) { asked = null; latest.current(); } };
    shown.set(field, take);
    take();
    return () => { if (shown.get(field) === take) shown.delete(field); };
  });
}
