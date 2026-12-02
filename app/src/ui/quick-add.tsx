import { useEffect, useRef, useState } from "preact/hooks";
import { KoreanInput } from "../korean-input";
import { quickAddKeeper } from "../model/todos";
import { writeError } from "../screens/write-error";
import { W } from "../words";
import { useActions } from "./actions";
import { ErrorLine, useApp } from "./parts";

/** 할 일 추가 at the head of 내 할 일 (lina-app#95): opens the one-line form under the head, or closes it. */
export function QuickAddButton({ open, onToggle }: { open: boolean; onToggle: () => void }) {
  return (
    <button type="button" class="text-button quick-add-open" aria-expanded={open} onClick={onToggle} data-testid="quick-add">
      {W.quickAdd}
    </button>
  );
}

/**
 * One line and an optional date, opened in place. Saving adds the item to the record (`POST /work/items`) for the agent
 * the text names as `@<name>`, else the first agent the core lists (quickAddKeeper); its row comes with the record's own
 * read after the core takes it, never drawn before. A refusal keeps the text and shows one line read from the core's
 * refusal until the text changes. Opened by 할 일 추가 (`onClose`), the field takes focus, which scrolls it clear of the
 * phone's keyboard (KoreanInput), and 취소 closes it; the to-do list's row is always open and empties once saved.
 */
export function QuickAddForm({ onClose, onAdded }: { onClose?: () => void; onAdded?: () => void }) {
  const { store } = useApp();
  const actions = useActions();
  const [text, setText] = useState("");
  const [due, setDue] = useState("");
  const [busy, setBusy] = useState(false);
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
    // The item needs an agent to keep it: the one the text names, else the first the core lists.
    const { agent, text: words } = quickAddKeeper(text, store.get("agents")?.agents ?? []);
    if (!words || busy || !agent) return;
    setBusy(true);
    setError(null);
    const result = await store.write((source) => source.addItem({ agent, text: words, due: due || null }));
    setBusy(false);
    // The add has no kind of its own in writeError; a comment's table reads its refusals (text, 429).
    if (!result.ok) return setError(writeError("comment", result));
    setText("");
    setDue("");
    onAdded?.();
    actions.note(W.todoAdded);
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
        disabled={busy}
      />
      <label class="note is-inline quick-add-due">
        <span class="visually-hidden">{W.due}</span>
        <input type="date" value={due} disabled={busy} onInput={(event) => setDue(event.currentTarget.value)} />
      </label>
      <button type="submit" class="text-button" disabled={busy || !text.trim() || !store.get("agents")?.agents.length}>
        {W.save}
      </button>
      {onClose ? (
        <button type="button" class="text-button" disabled={busy} onClick={onClose}>
          {W.cancel}
        </button>
      ) : null}
      <ErrorLine line={error ?? undefined} />
    </form>
  );
}
