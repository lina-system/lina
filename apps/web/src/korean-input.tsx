import { useLayoutEffect, useRef } from "preact/hooks";
import { LANGUAGE } from "../../client/src/language";

/** `saved` is the saved value the field opens with, when what it holds is not all new text.
 *  `refusedWhy` names the element that says why nothing can be typed; the field keeps its place in the tab order.
 *  `placeholder` is what an empty inline field shows when it says more than its label, such as who a message goes to. */
type Props = { label: string; placeholder?: string; value: string; saved?: string; onValue: (value: string) => void; inline?: boolean; onEnter?: () => void; onEscape?: () => void; onBlur?: () => void; autoFocus?: boolean; disabled?: boolean; refusedWhy?: string; multiline?: boolean };

export const isImeEvent = (e: KeyboardEvent) => e.isComposing || e.keyCode === 229;
type Field = HTMLInputElement | HTMLTextAreaElement;

function grow(el: Field) {
  if (!(el instanceof HTMLTextAreaElement)) return;
  el.style.height = "auto";
  el.style.height = `${el.scrollHeight + el.offsetHeight - el.clientHeight}px`;
}

export function KoreanInput({ label, placeholder, value, saved, onValue, inline = false, onEnter, onEscape, onBlur, autoFocus = false, disabled = false, refusedWhy, multiline = false }: Props) {
  const ref = useRef<Field>(null), composing = useRef(false);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el || composing.current) return;
    if (el.value !== value) el.value = value;
    grow(el);
  }, [value]);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el || !autoFocus || disabled) return;
    el.focus();
    el.setSelectionRange(el.value.length, el.value.length);
  }, [autoFocus, disabled]);
  const commit = (el: Field) => { grow(el); if (el.value !== value) onValue(el.value); };
  const Tag = multiline ? "textarea" : "input";
  return (
    <label class={inline ? "note is-inline" : "note"}>
      {inline ? <span class="visually-hidden">{label}</span> : label}
      <Tag placeholder={placeholder ?? (inline ? label : undefined)} ref={ref as never} type={multiline ? undefined : "text"} rows={multiline ? 1 : undefined} lang={LANGUAGE} name="lina-note" inputMode="text"
        enterKeyHint={onEnter ? "send" : "done"} autoCapitalize="none" autoCorrect="on" spellcheck autoComplete="off" disabled={disabled} readOnly={refusedWhy !== undefined} aria-disabled={refusedWhy === undefined ? undefined : true} aria-describedby={refusedWhy} defaultValue={value} data-saved={saved}
        onCompositionStart={() => { composing.current = true; }}
        onCompositionEnd={(e: CompositionEvent) => { composing.current = false; commit(e.currentTarget as Field); }}
        onInput={(e: InputEvent) => { if (!composing.current && !e.isComposing) commit(e.currentTarget as Field); }}
        onKeyDown={(e: KeyboardEvent) => {
          if (isImeEvent(e) || composing.current) return;
          if (e.key === "Escape" && onEscape) { e.preventDefault(); onEscape(); return; }
          if (e.key !== "Enter" || !onEnter || (multiline && e.shiftKey)) return;
          e.preventDefault(); commit(e.currentTarget as Field); onEnter();
        }}
        onBlur={onBlur}
        onFocus={(e: FocusEvent) => { const el = e.currentTarget as Field; requestAnimationFrame(() => el.scrollIntoView?.({ block: "center" })); }} />
    </label>
  );
}
