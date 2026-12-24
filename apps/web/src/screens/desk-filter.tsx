import { useId, useLayoutEffect, useRef, useState } from "preact/hooks";
import { THREAD_WORD } from "../../../client/src/words";
import { CheckIcon, ChevronIcon } from "../ui/icons";
import { useDismiss } from "../ui/parts";

/** One filter in a window: a pill that opens the drawn menu. It takes the keys a native select takes, and focus never leaves the pill. */
export function DeskSelect({ label, value, options, onChange }: { label: string; value: string; options: readonly string[]; onChange: (next: string) => void }) {
  const id = useId(), root = useRef<HTMLDivElement>(null), list = useRef<HTMLUListElement>(null), typed = useRef({ text: "", at: 0 });
  const [open, setOpen] = useState(false), [active, setActive] = useState(0);
  const rows = ["", ...options], word = (row: string) => row || THREAD_WORD.all, last = rows.length - 1;
  const show = (row: number) => { setActive(row); setOpen(true); };
  const showChosen = () => show(Math.max(rows.indexOf(value), 0));
  const close = () => { typed.current.text = ""; setOpen(false); };
  const pick = (row: number) => { close(); if (rows[row] !== value) onChange(rows[row]); };
  useDismiss(open, close, { ref: root });
  useLayoutEffect(() => { if (open) list.current?.children[active]?.scrollIntoView?.({ block: "nearest" }); }, [open, active]);

  /** Letters pressed within half a second make one search; one letter pressed again moves to the next match. */
  const find = (key: string) => {
    const now = Date.now(), before = now - typed.current.at < 500 ? typed.current.text : "";
    const text = before === key ? key : before + key, from = open ? active : Math.max(rows.indexOf(value), 0);
    typed.current = { text, at: now };
    const order = rows.map((_, i) => (from + i + (text.length === 1 ? 1 : 0)) % rows.length);
    const found = order.find((i) => word(rows[i]).toLowerCase().startsWith(text));
    if (found !== undefined) show(found);
  };
  const onKeyDown = (event: KeyboardEvent) => {
    const { key } = event;
    if (event.isComposing || event.ctrlKey || event.metaKey) return;
    if (key === "Tab") { if (open) pick(active); return; }
    const typing = key.length === 1 && (key !== " " || (typed.current.text !== "" && Date.now() - typed.current.at < 500));
    if (typing) find(key.toLowerCase());
    else if (!open) { if (!["ArrowDown", "ArrowUp", "Enter", " "].includes(key)) return; showChosen(); }
    else if (key === "Escape") close();
    else if (key === "Enter" || key === " ") pick(active);
    else if (key === "ArrowDown") setActive(Math.min(active + 1, last));
    else if (key === "ArrowUp") setActive(Math.max(active - 1, 0));
    else if (key === "Home") setActive(0);
    else if (key === "End") setActive(last);
    else return;
    event.preventDefault();
  };
  return <div class="desk-field" ref={root}>
    <span aria-hidden="true">{label}</span>
    <button type="button" class="desk-pill" role="combobox" aria-label={label} aria-haspopup="listbox" aria-expanded={open} aria-controls={open ? id : undefined} aria-activedescendant={open ? `${id}-${active}` : undefined} data-active={value ? "" : undefined}
      onClick={(event) => { event.currentTarget.focus(); if (open) close(); else showChosen(); }} onKeyDown={onKeyDown} onKeyUp={(event) => { if (event.key === " ") event.preventDefault(); }} onBlur={close}>
      {value && <CheckIcon />}<span class="one-line">{word(value)}</span><ChevronIcon />
    </button>
    {/* A press on the menu must not take the focus, or the pill's blur would close it before the click lands. */}
    {open && <ul class="desk-menu" role="listbox" id={id} aria-label={label} ref={list} onMouseDown={(event) => event.preventDefault()}>
      {rows.map((row, i) => <li key={row} id={`${id}-${i}`} role="option" aria-selected={row === value} class={i === active ? "is-active" : undefined} onMouseMove={() => setActive(i)} onClick={() => pick(i)}>
        <span class="desk-menu-check">{row === value && <CheckIcon />}</span><span class="one-line">{word(row)}</span>
      </li>)}
    </ul>}
  </div>;
}
