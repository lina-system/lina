import { useRef, useState } from "preact/hooks";
import { clockAt } from "../time";
import { type HeldText } from "../model/timeline";
import { agentName, useApp } from "../ui/parts";
import { DETAIL_WORD, SEP, W } from "../words";

/**
 * A folded line (lina-app#241): a button that opens what it holds, each text whole and as written, in the order of the
 * history around it, with its time and its author's name (none for a record row or an author the app has no name for,
 * never an id). On a history it reads `time · words` as every line does (`at`). The gate does not read an opened text: the owner chose to read it. 접기 at its end closes it and puts
 * focus back on the line, so the reader is where they opened it.
 */
export function FoldLine({ label, held, at = null }: { label: string; held: readonly HeldText[]; at?: number | null }) {
  const { model, now } = useApp();
  const [open, setOpen] = useState(false);
  const line = useRef<HTMLButtonElement>(null);
  return (
    <>
      <button ref={line} type="button" class="fold-toggle" aria-expanded={open} onClick={() => setOpen(!open)}>
        {at === null ? label : [clockAt(at, now), label].join(SEP)}
      </button>
      {open ? (
        <div class="fold-held" data-testid="fold-held">
          <ol class="held-list">
            {held.map((text, index) => (
              <li key={`${text.at}:${index}`} class="held">
                <span class="sub" data-testid="held-head">
                  {[text.at === null ? "" : clockAt(text.at, now), agentName(model, text.by)].filter(Boolean).join(SEP)}
                </span>
                <p class="held-text" data-testid="held-text">
                  {text.text}
                </p>
              </li>
            ))}
          </ol>
          <button
            type="button"
            class="text-button fold-close"
            onClick={() => {
              setOpen(false);
              line.current?.focus();
            }}
          >
            {DETAIL_WORD.close}
          </button>
        </div>
      ) : null}
    </>
  );
}

/** 보내기, and while it cannot send one line beside it saying why (lina-app#142): the field is empty, or the last one is on its way. */
export function SendButton({ busy, empty }: { busy: boolean; empty: boolean }) {
  const why = busy ? W.sendWhyBusy : empty ? W.sendWhyEmpty : null;
  return (
    <>
      <button type="submit" class="text-button" disabled={why !== null}>
        {W.send}
      </button>
      {why ? (
        <span class="send-why" data-testid="send-why">
          {why}
        </span>
      ) : null}
    </>
  );
}
