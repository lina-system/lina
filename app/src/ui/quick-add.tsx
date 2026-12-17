import { useEffect, useRef, useState } from "preact/hooks";
import { KoreanInput } from "../korean-input";
import { quickAddKeeper } from "../model/todos";
import { writeError } from "../screens/write-error";
import { W } from "../words";
import { PlusIcon } from "./icons";
import { ErrorLine, useApp } from "./parts";

export function QuickAddForm() {
  const { store } = useApp(), [text, setText] = useState(""), [due, setDue] = useState(""), [error, setError] = useState<string | null>(null);
  const draft = useRef({ text: "", due: "" });
  draft.current = { text, due };
  useEffect(() => {
    const leave = () => setError(null);
    window.addEventListener("hashchange", leave);
    return () => window.removeEventListener("hashchange", leave);
  }, []);
  const save = async (event: Event) => {
    event.preventDefault();
    const submitted = text, submittedDue = due, { agent, text: words } = quickAddKeeper(submitted, store.get("agents")?.agents ?? []);
    if (!words) return;
    const dueDate = submittedDue || null;
    setText(""); setDue(""); draft.current = { text: "", due: "" }; setError(null);
    const result = await store.write((source) => source.addItem(agent ? { agent, text: words, due: dueDate } : { text: words, due: dueDate }));
    if (!result.ok) {
      setError(writeError("comment", result));
      if (!draft.current.text && !draft.current.due) { setText(submitted); setDue(submittedDue); draft.current = { text: submitted, due: submittedDue }; }
    }
  };
  return (
    <form class="comment-form quick-add-form" onSubmit={(e) => void save(e)}>
      <KoreanInput label={W.quickAddField} value={text} onValue={(v) => { setText(v); setError(null); }} inline />
      <span class="quick-add-end">
        <label class="note is-inline quick-add-due"><span class="visually-hidden">{W.due}</span><input type="date" value={due} onInput={(e) => setDue(e.currentTarget.value)} /></label>
        <button type="submit" class="tool quick-add-submit" aria-label={W.save} title={W.save} disabled={!text.trim() || !store.get("agents")?.agents.length}><PlusIcon /></button>
      </span>
      <ErrorLine line={error ?? undefined} />
    </form>
  );
}
