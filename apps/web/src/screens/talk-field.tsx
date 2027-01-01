import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { KoreanInput } from "../korean-input";
import { openedAgain } from "../router";
import { SEP, W } from "../../../client/src/words";
import {
  type Attached, hasAttached, type Mention, mentionAt, AddGlyph, readFiles, type Reference, ReferenceList, AttachedRow,
  useReferenceEntries, withoutMention, withPasted, withFiles, withReference,
} from "./talk-attach";
import { type QuoteControl, QuoteSlot, type Selection } from "./talk-quote";
import { useAskedFocus } from "../ui/ask-focus";
import { useApp } from "../ui/parts";

export const TalkSvg = ({ d, rect }: { d?: string; rect?: boolean }) => (
  <svg viewBox="0 0 24 24" aria-hidden="true">{rect ? <rect x="7" y="7" width="10" height="10" rx="1" fill="currentColor" /> : <path d={d} fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" />}</svg>
);

const coarsePointer = () => typeof window.matchMedia === "function" && window.matchMedia("(pointer: coarse)").matches;
function focusFree(field: Element): boolean {
  const held = document.activeElement;
  if (!held || held === document.body) return true;
  if (held.closest("input, textarea, select, [contenteditable], [role=dialog], dialog")) return false;
  const pane = held.closest(".card-pane, .detail-pane");
  return !pane || pane.contains(field);
}

const isImeEvent = (event: KeyboardEvent) => event.isComposing || event.keyCode === 229;
const hasFiles = (transfer: DataTransfer | null) => transfer !== null && Array.from(transfer.types ?? []).includes("Files");
const pastedFiles = (transfer: DataTransfer | null): File[] => {
  if (!transfer || transfer.getData("text/plain")) return [];
  return Array.from(transfer.items ?? []).flatMap((item) => (item.kind === "file" ? [item.getAsFile()].filter((file): file is File => file !== null) : []));
};

const textareaText = (text: string) => text.replace(/\r\n?/g, "\n");

function pastedSlice(text: string, area: HTMLTextAreaElement, range: Selection | null): string {
  const end = area.selectionStart, oldEnd = text.length - (area.value.length - end);
  if (range) {
    const suffix = text.slice(range.end), limit = area.value.length - suffix.length;
    const selected = area.value.slice(range.start, limit);
    if (range.start <= limit && area.value.startsWith(text.slice(0, range.start)) && area.value.endsWith(suffix) &&
        (limit === end || (limit < end && selected.includes("\n")))) return selected;
  }
  let start = 0;
  while (start < oldEnd && start < end && text[start] === area.value[start]) start++;
  return area.value.slice(start, end);
}

interface FieldProps {
  readonly agent: string; readonly className?: string; readonly text: string; readonly onText: (value: string) => void; readonly onEnter: () => void;
  readonly attached: Attached; readonly onAttached: (change: (was: Attached) => Attached) => void; readonly onRefuse: (line: string) => void;
  readonly posting: boolean; readonly streaming: boolean; readonly open: boolean; readonly afterThis: boolean;
  readonly onAfterThis: () => void; readonly onSend: () => void; readonly onStop: () => void; readonly quote?: QuoteControl; readonly children?: ComponentChildren;
  readonly goalPicker?: ComponentChildren;
  /** What the empty field shows: who the message goes to. */
  readonly placeholder?: string;
  readonly goal: string | undefined;
  readonly reading: number;
  readonly onReading: (change: 1 | -1) => void;
  readonly card?: string;
  /** Names the draft in the field: when another takes its place, the field takes that one's cursor. */
  readonly layer?: number;
  readonly selection?: Selection;
  /** `text` is what the field held then. A press that changes the draft is told before the field shows the new one. */
  readonly onSelection: (selection: Selection, text: string) => void;
  /** Called when a read begins. What it returns puts the files in the draft they were chosen for, whatever is in the field by then. */
  readonly onFiles: () => (change: (was: Attached) => Attached) => void;
  /** What a message answers or quotes. A send that waits for a file does not go out to another one. */
  readonly about?: string;
}

export function TalkField({ agent, className, text, onText, onEnter, attached, onAttached, onRefuse, posting, streaming, open, afterThis, onAfterThis, onSend, onStop, quote, children, card, goalPicker, placeholder, goal, reading, onReading, layer = 0, selection: kept, onSelection, onFiles, about }: FieldProps) {
  const { store } = useApp();
  const form = useRef<HTMLDivElement>(null), picker = useRef<HTMLInputElement>(null), focusField = () => form.current?.querySelector("textarea")?.focus();
  useAskedFocus(focusField);
  const [caret, setCaret] = useState(0), [picked, setPicked] = useState<{ readonly list: string; readonly at: number }>({ list: "", at: 0 }), [dismissed, setDismissed] = useState<string | null>(null), [dropping, setDropping] = useState(false);
  const clipboard = useRef<string | null>(null);
  const selection = useRef<Selection | null>(null);
  const rememberSelection = (event: Event) => {
    const area = event.target;
    if (area instanceof HTMLTextAreaElement) {
      selection.current = area.selectionStart === area.selectionEnd ? null : { start: area.selectionStart, end: area.selectionEnd };
    }
  };
  const attachText = (pasted: string) => onAttached((was) => withPasted(was, pasted, "clipboard"));
  const caretTo = useRef<number | null>(null);
  const mention: Mention | null = mentionAt(text, caret), entries = useReferenceEntries(agent, mention?.query ?? null);
  // The highlighted entry starts at the first whenever the word or what is offered for it changes.
  const list = `${mention?.query}:${entries.map((entry) => entry.target).join("\n")}`, active = picked.list === list ? picked.at : 0, setActive = (at: number) => setPicked({ list, at });
  const listed = mention !== null && entries.length > 0 && dismissed !== `${mention.start}:${mention.query}`;
  const canSend = quote?.chosen ? text.trim().length > 0 && !quote.chosen.gone : text.trim().length > 0 || hasAttached(attached);

  const again = openedAgain();
  // Desktop opens ready for typing. Paint focus once the owner interacts or returns to the field.
  const showFocus = () => form.current?.removeAttribute("data-autofocus");
  useLayoutEffect(() => {
    const area = form.current?.querySelector("textarea");
    if (!area || !kept || (area.selectionStart === kept.start && area.selectionEnd === kept.end)) return;
    area.setSelectionRange(kept.start, kept.end);
    setCaret(kept.start);
  }, [layer]);
  // The browser tells a selection a frame late, so one made right before the field goes is read from the field itself.
  useLayoutEffect(() => {
    const area = form.current?.querySelector("textarea");
    return () => { if (area) onSelection({ start: area.selectionStart, end: area.selectionEnd }, area.value); };
  }, []);
  useEffect(() => {
    if (form.current && !coarsePointer() && focusFree(form.current)) {
      focusField();
      form.current.setAttribute("data-autofocus", "");
    }
  }, [card, again]);
  useLayoutEffect(() => {
    const area = form.current?.querySelector("textarea");
    if (!area) return;
    if (caretTo.current !== null) { area.setSelectionRange(caretTo.current, caretTo.current); setCaret(caretTo.current); caretTo.current = null; }
  }, [text]);
  useEffect(() => {
    const area = form.current?.querySelector("textarea");
    if (!area) return;
    if (listed) { area.setAttribute("aria-controls", "talk-mention"); area.setAttribute("aria-activedescendant", `talk-mention-${active}`); }
    else { area.removeAttribute("aria-controls"); area.removeAttribute("aria-activedescendant"); }
  }, [listed, active]);

  // A send asked for while a file is still being read waits for it, so the message never goes out without a
  // file the person already gave it. It goes out from the render that holds the file.
  const sendWhenRead = useRef(false);
  useLayoutEffect(() => { sendWhenRead.current = false; }, [agent, goal, layer, about]);
  const sendOnce = (send: () => void) => {
    if (reading > 0) sendWhenRead.current = !posting;
    else send();
  };
  useEffect(() => {
    if (reading > 0 || !sendWhenRead.current) return;
    sendWhenRead.current = false;
    onSend();
  }, [reading]);
  const take = async (files: readonly File[]) => {
    const put = onFiles();
    onReading(1);
    try {
      const read = await readFiles(files, store.source.talkFileLimit);
      let refused: readonly string[] = [];
      put((was) => {
        const next = withFiles(was, read);
        refused = next.refused;
        return next.attached;
      });
      if (refused.length) {
        // A send that waited for this file does not go out without it.
        sendWhenRead.current = false;
        onRefuse(refused.join(SEP));
      }
    } finally {
      onReading(-1);
    }
  };
  const choose = (reference: Reference) => {
    if (!mention) return;
    const rest = withoutMention(text, mention);
    caretTo.current = rest.caret;
    onAttached((was) => withReference(was, reference)); onText(rest.text); focusField();
  };
  const readCaret = () => { const area = form.current?.querySelector("textarea"); if (area) { setCaret(area.selectionStart); onSelection({ start: area.selectionStart, end: area.selectionEnd }, area.value); } };
  const keys = (event: KeyboardEvent) => {
    if (!listed || isImeEvent(event) || event.shiftKey) return;
    const step = event.key === "ArrowDown" ? 1 : event.key === "ArrowUp" ? -1 : 0;
    if (step) setActive((active + step + entries.length) % entries.length);
    else if (event.key === "Enter" || event.key === "Tab") choose(entries[Math.min(active, entries.length - 1)]);
    else if (event.key === "Escape" && mention) setDismissed(`${mention.start}:${mention.query}`);
    else return;
    event.preventDefault(); event.stopPropagation();
  };

  return (
    <div ref={form} class={`comment-form talk-form${className ? ` ${className}` : ""}${dropping ? " is-dropping" : ""}`}
      onPointerDown={showFocus} onFocusOut={showFocus} onKeyDown={showFocus}
      onKeyDownCapture={keys} onKeyUp={readCaret} onClick={readCaret} onInput={readCaret} onCompositionEnd={readCaret}
      onSelect={readCaret} onSelectCapture={rememberSelection} onBeforeInputCapture={rememberSelection}
      onPaste={(event) => {
        const files = pastedFiles(event.clipboardData);
        if (files.length) {
          event.preventDefault();
          void take(files);
          return;
        }
        const pasted = event.clipboardData?.getData("text/plain") ?? "";
        if (pasted.trim()) {
          event.preventDefault();
          clipboard.current = textareaText(pasted);
          attachText(pasted);
          setTimeout(() => { clipboard.current = null; }, 0);
        }
      }}
      onInputCapture={(event) => {
        const area = event.target;
        if (!(area instanceof HTMLTextAreaElement)) return;
        const range = selection.current;
        selection.current = null;
        if (!event.inputType?.startsWith("insertFromPaste")) return;
        event.stopPropagation();
        const end = area.selectionStart;
        const inserted = event.data || event.dataTransfer?.getData("text/plain") || clipboard.current || pastedSlice(text, area, range);
        const normalized = textareaText(inserted);
        const start = range?.start ?? Math.max(0, end - normalized.length);
        area.value = text;
        area.setSelectionRange(start, start);
        if (inserted.trim() && normalized !== clipboard.current) attachText(inserted);
        clipboard.current = null;
      }}
      onDragOver={(event) => { if (hasFiles(event.dataTransfer)) { event.preventDefault(); setDropping(true); } }}
      onDragLeave={(event) => { if (!form.current?.contains(event.relatedTarget as Node | null)) setDropping(false); }}
      onDrop={(event) => { if (!hasFiles(event.dataTransfer)) return; event.preventDefault(); setDropping(false); void take(Array.from(event.dataTransfer?.files ?? [])); }}>
      {children}
      <AttachedRow attached={attached} onChange={(next) => onAttached(() => next)} />
      <button type="button" class="talk-attach" aria-label={W.talkAttachFile} data-testid="talk-attach" onClick={() => picker.current?.click()}><AddGlyph /></button>
      {quote ? <QuoteSlot key={agent} agent={agent} control={quote} reading={reading > 0} onChosen={focusField} /> : null}
      <input ref={picker} type="file" multiple hidden tabIndex={-1} data-testid="talk-picker"
        onChange={(event) => { const input = event.currentTarget, files = Array.from(input.files ?? []); input.value = ""; void take(files); }} />
      {goalPicker}
      <KoreanInput label={quote?.chosen ? W.talkQuoteQuestion : W.talkField} placeholder={quote?.chosen ? undefined : placeholder} value={text} onValue={onText} onEnter={() => sendOnce(onEnter)} inline multiline />
      {streaming && !posting && !quote?.chosen && canSend ? <button type="button" class="talk-after" aria-pressed={afterThis} data-testid="after-this" onClick={onAfterThis}>{W.afterThis}</button> : null}
      {open ? <button type="button" class="talk-stop" aria-label={W.talkStop} data-testid="talk-stop" onClick={onStop}><TalkSvg rect /></button> : null}
      <button type="button" class="talk-send" aria-label={W.send} disabled={posting || !(canSend || reading > 0)} onClick={() => { sendOnce(onSend); focusField(); }}><TalkSvg d="M12 19V5M5 12l7-7 7 7" /></button>
      {listed ? <ReferenceList entries={entries} active={active} onActive={setActive} onChoose={choose} /> : null}
    </div>
  );
}
