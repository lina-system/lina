import { useEffect, useRef, useState } from "preact/hooks";
import { KoreanInput } from "../korean-input";
import { quickAddKeeper } from "../../../client/src/model/todos";
import { writeError } from "../screens/write-error";
import { dayLabel } from "../../../client/src/time";
import { W } from "../../../client/src/words";
import { useAskedFocus } from "./ask-focus";
import { CalendarIcon, PlusIcon } from "./icons";
import { ErrorLine, useApp } from "./parts";

export function QuickAddForm() {
  const { store } = useApp(), [assignee, setAssignee] = useState(""), [text, setText] = useState(""), [due, setDue] = useState(""), [error, setError] = useState<string | null>(null);
  const draft = useRef({ text: "", due: "" }), form = useRef<HTMLFormElement>(null);
  useAskedFocus("todo", () => form.current?.querySelector("input")?.focus());
  draft.current = { text, due };
  useEffect(() => {
    const leave = () => setError(null);
    window.addEventListener("hashchange", leave);
    return () => window.removeEventListener("hashchange", leave);
  }, []);
  const save = async (event: Event) => {
    event.preventDefault();
    const submitted = text, submittedDue = due, { agent: mention, text: words } = quickAddKeeper(submitted, store.get("agents")?.agents ?? []);
    const agent = mention ?? assignee;
    if (!words) return;
    const dueDate = submittedDue || null;
    setText(""); setDue(""); setAssignee(""); draft.current = { text: "", due: "" }; setError(null);
    const result = await store.write((source) => source.addItem(agent ? { agent, text: words, due: dueDate } : { text: words, due: dueDate }));
    if (!result.ok) {
      setError(writeError("comment", result));
      if (!draft.current.text && !draft.current.due) { setText(submitted); setDue(submittedDue); setAssignee(assignee); draft.current = { text: submitted, due: submittedDue }; }
    }
  };
  return (
    <form ref={form} class="comment-form quick-add-form" onSubmit={(e) => void save(e)}>
      <KoreanInput label={W.quickAddField} value={text} onValue={(v) => { setText(v); setError(null); }} inline />
      <select aria-label={W.assignee} value={assignee} onChange={e => setAssignee(e.currentTarget.value)}>
        <option value="">{W.me}</option>
        {store.get("agents")?.agents.map(agent => <option key={agent.id} value={agent.id}>{agent.name}</option>)}
      </select>
      <span class="quick-add-end">
        <label class="quick-add-due" title={due || W.due}>
          <span aria-hidden="true">{due ? dayLabel(due) : <CalendarIcon />}</span>
          <input type="date" aria-label={W.due} value={due} onInput={(e) => setDue(e.currentTarget.value)} />
        </label>
        <button type="submit" class="tool quick-add-submit" aria-label={W.save} title={W.save} disabled={!text.trim() || !store.get("agents")?.agents.length}><PlusIcon /></button>
      </span>
      <ErrorLine line={error ?? undefined} />
    </form>
  );
}
