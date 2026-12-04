import { useLayoutEffect, useRef } from "preact/hooks";

type Props = {
  label: string;
  value: string;
  onValue: (value: string) => void;
  /** Shows the label inside the empty field instead of before it; the field keeps it as its accessible name. */
  inline?: boolean;
  /** Enter sends, outside a form: an Enter that ends a Hangul composition only commits the syllable. */
  onEnter?: () => void;
  /** Escape leaves the field; it is marked handled, so the frame around the field stays open. */
  onEscape?: () => void;
  onBlur?: () => void;
  /** Takes focus, the caret at the end, as it appears and again when it is enabled again. */
  autoFocus?: boolean;
  disabled?: boolean;
  /** A field that grows with its lines up to its CSS max-height, then scrolls: Enter sends, Shift+Enter breaks a line. */
  multiline?: boolean;
};

function isImeEvent(event: KeyboardEvent): boolean {
  return event.isComposing || event.keyCode === 229;
}

type Field = HTMLInputElement | HTMLTextAreaElement;

/** Sets a multi-line field's height to its lines and its border; its CSS max-height stops it and it scrolls from there. */
function grow(element: Field) {
  if (!(element instanceof HTMLTextAreaElement)) return;
  element.style.height = "auto";
  element.style.height = `${element.scrollHeight + element.offsetHeight - element.clientHeight}px`;
}

export function KoreanInput({ label, value, onValue, inline = false, onEnter, onEscape, onBlur, autoFocus = false, disabled = false, multiline = false }: Props) {
  const ref = useRef<Field>(null);
  const composing = useRef(false);

  // Sync before paint: a passive effect can run a frame late and overwrite keys
  // typed in between.
  useLayoutEffect(() => {
    const element = ref.current;
    if (!element || composing.current) return;
    if (element.value !== value) element.value = value;
    grow(element);
  }, [value]);

  useLayoutEffect(() => {
    const element = ref.current;
    if (!element || !autoFocus || disabled) return;
    element.focus();
    element.setSelectionRange(element.value.length, element.value.length);
  }, [autoFocus, disabled]);

  const commit = (element: Field) => {
    grow(element);
    if (element.value !== value) onValue(element.value);
  };

  const Tag = multiline ? "textarea" : "input";
  return (
    <label class={inline ? "note is-inline" : "note"}>
      {inline ? <span class="visually-hidden">{label}</span> : label}
      <Tag
        placeholder={inline ? label : undefined}
        ref={ref as never}
        type={multiline ? undefined : "text"}
        rows={multiline ? 1 : undefined}
        lang="ko"
        name="lina-note"
        inputMode="text"
        enterKeyHint={onEnter ? "send" : "done"}
        autoCapitalize="none"
        autoCorrect="on"
        spellcheck
        autoComplete="off"
        disabled={disabled}
        defaultValue={value}
        onCompositionStart={() => {
          composing.current = true;
        }}
        onCompositionEnd={(event: CompositionEvent) => {
          composing.current = false;
          commit(event.currentTarget as Field);
        }}
        onInput={(event: InputEvent) => {
          if (composing.current || event.isComposing) return;
          commit(event.currentTarget as Field);
        }}
        onKeyDown={(event: KeyboardEvent) => {
          if (isImeEvent(event) || composing.current) return;
          if (event.key === "Escape" && onEscape) {
            event.preventDefault();
            onEscape();
            return;
          }
          if (event.key !== "Enter" || !onEnter || (multiline && event.shiftKey)) return;
          event.preventDefault();
          commit(event.currentTarget as Field);
          onEnter();
        }}
        onBlur={onBlur}
        onFocus={(event: FocusEvent) => {
          const element = event.currentTarget as Field;
          requestAnimationFrame(() => element.scrollIntoView?.({ block: "center" }));
        }}
      />
    </label>
  );
}
