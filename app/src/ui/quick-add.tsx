import { useEffect, useRef, useState } from "preact/hooks";
import { KoreanInput } from "../korean-input";
import { quickAddKeeper } from "../model/todos";
import { writeError } from "../screens/write-error";
import { W } from "../words";
import { ErrorLine, useApp } from "./parts";

/** 할 일 추가 at the head of 내 할 일 (lina-app#95): opens the one-line form under the head, or closes it. */
export function QuickAddButton({ open, onToggle }: { open: boolean; onToggle: () => void }) {
  return (
    <button type="button" class="text-button quick-add-open" aria-expanded={open} onClick={onToggle} data-testid="quick-add">
      {W.quickAdd}
    </button>
  );
}

export function QuickAddForm({ onClose, onAdded }: { onClose?: () => void; onAdded?: () => void }) {
  const { store } = useApp();
  const [text, setText] = useState("");
  const [due, setDue] = useState("");
  const [error, setError] = useState<string | null>(null);
  const form = useRef<HTMLFormElement>(null);

  useEffect(() => {
    if (onClose) form.current?.querySelector<HTMLInputElement>("input[type=text]")?.focus();
    // The home stays drawn under a page opened from it: a refusal does not wait there for the owner's return.
    const leave = () => setError(null);
    window.addEventListener("hashchange", leave);
    return () => window.removeEventListener("hashchange", leave);
  }, []);

  const save = async (event: Event) => {
    event.preventDefault();
    const submitted = text;
    const submittedDue = due;
    const { agent, text: words } = quickAddKeeper(submitted, store.get("agents")?.agents ?? []);
    if (!words) return;
    const dueDate = submittedDue || null;
    // The field clears at once, so the next item can be typed while this one is saved (lina-app#372).
    setText("");
    setDue("");
    setError(null);
    const result = await store.write((source) => source.addItem(agent ? { agent, text: words, due: dueDate } : { text: words, due: dueDate }));
    // The add has no kind of its own in writeError; a comment's table reads its refusals (text, 429).
    if (!result.ok) {
      setError(writeError("comment", result));
      // The typed line comes back with its mention, unless a newer draft already replaced it.
      setText((current) => current || submitted);
      setDue((current) => current || submittedDue);
      return;
    }
    onAdded?.();
  };

  return (
    <form ref={form} class="comment-form quick-add-form" onSubmit={(event) => void save(event)}>
      <KoreanInput
        label={W.quickAddField}
        value={text}
        onValue={(value) => {
          setText(value);
          setError(null);
        }}
        inline
      />
      <label class="note is-inline quick-add-due">
        <span class="visually-hidden">{W.due}</span>
        <input type="date" value={due} onInput={(event) => setDue(event.currentTarget.value)} />
      </label>
      <button type="submit" class="text-button" disabled={!text.trim() || !store.get("agents")?.agents.length}>
        {W.save}
      </button>
      {onClose ? (
        <button type="button" class="text-button" onClick={onClose}>
          {W.cancel}
        </button>
      ) : null}
      <ErrorLine line={error ?? undefined} />
    </form>
  );
}
