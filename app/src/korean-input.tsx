import { useLayoutEffect, useRef } from "preact/hooks";

type Props = {
  label: string;
  value: string;
  onValue: (value: string) => void;

  inline?: boolean;

  onEnter?: () => void;

  onEscape?: () => void;
  onBlur?: () => void;

  autoFocus?: boolean;
  disabled?: boolean;

  multiline?: boolean;
};

function isImeEvent(event: KeyboardEvent): boolean {
  return event.isComposing || event.keyCode === 229;
}

type Field = HTMLInputElement | HTMLTextAreaElement;

function grow(element: Field) {
  if (!(element instanceof HTMLTextAreaElement)) return;
  element.style.height = "auto";
  element.style.height = `${element.scrollHeight + element.offsetHeight - element.clientHeight}px`;
}

export function KoreanInput({ label, value, onValue, inline = false, onEnter, onEscape, onBlur, autoFocus = false, disabled = false, multiline = false }: Props) {
  const ref = useRef<Field>(null);
  const composing = useRef(false);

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
