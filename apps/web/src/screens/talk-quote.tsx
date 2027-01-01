import type { RefObject } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { TalkSource, TalkSources } from "../../../client/src/api/client";
import { isImeEvent } from "../korean-input";
import { useApp, useDismiss } from "../ui/parts";
import type { TalkTarget } from "../ui/talk-target";
import { W } from "../../../client/src/words";
import { type Attached, hasAttached, NO_ATTACHED } from "./talk-attach";

/** `agent` wrote the message. A reply kept by an older build has none. */
export interface ReplyTo { readonly id: string; readonly text: string; readonly agent?: string; }
export interface Selection { readonly start: number; readonly end: number; }
interface Fields { readonly replyTo?: ReplyTo; readonly needsTarget?: boolean; readonly question?: string; readonly text: string; readonly attached: Attached; readonly afterThis: boolean; readonly selection?: Selection; }
export interface Quoted { readonly source: TalkSource; readonly gone: boolean; }
export type Draft = Fields & ({ readonly prior: null; readonly priorTarget?: never; readonly quote: null } | { readonly prior: Draft; readonly priorTarget?: TalkTarget | null; readonly quote: Quoted | null });
export const EMPTY_DRAFT: Draft = { text: "", attached: NO_ATTACHED, afterThis: false, prior: null, quote: null };

export function withQuote(draft: Draft, source: TalkSource): Draft {
  const quote = { source, gone: false };
  return draft.prior ? { ...draft, quote } : { ...EMPTY_DRAFT, prior: draft, quote };
}

export const restore = (draft: Draft): Draft => draft.prior ?? EMPTY_DRAFT;

/** How many drafts are set aside under this one: it names a draft while others come and go above it. */
export const layerOf = (draft: Draft): number => (draft.prior ? 1 + layerOf(draft.prior) : 0);
export function attachAt(draft: Draft, layer: number, change: (attached: Attached) => Attached): Draft {
  return draft.prior && layerOf(draft) > layer ? { ...draft, prior: attachAt(draft.prior, layer, change) } : { ...draft, attached: change(draft.attached) };
}
// A send from a draft with a prior one puts that prior back in the field, so on refusal the field is not the person's
// new words: the refused message returns over it, and cancel brings it back.
export function afterRefusal(draft: Draft, text: string, attached: Attached, quote: Quoted | null, overPrior: boolean, priorTarget: TalkTarget | null): Draft {
  if (draft.quote || draft.replyTo) return draft;
  if (quote || overPrior) return { text, attached, afterThis: false, quote, prior: draft, priorTarget };
  return draft.text.trim() || hasAttached(draft.attached) ? draft : { ...draft, text, attached };
}

export interface QuoteControl { readonly chosen: Quoted | null; readonly hasPrior: boolean; readonly name: string; readonly onChoose: (source: TalkSource) => void; readonly onRemove: () => void; readonly onCancel: () => void; }

/** Escape closes an open picker before any pane behind it, also from the message field, and a choice that had the focus gives it back. */
export function usePickerDismiss(open: boolean, close: () => void, opener: RefObject<HTMLButtonElement | null>, root?: RefObject<HTMLElement | null>) {
  useDismiss(open, close, { ...(root ? { ref: root } : {}), preventDefault: true });
  useLayoutEffect(() => {
    const form = opener.current?.closest<HTMLElement>(".talk-form");
    if (!open || !form) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || isImeEvent(event) || event.defaultPrevented) return;
      event.preventDefault(); event.stopPropagation();
      if (document.activeElement?.closest(".talk-mention")) opener.current?.focus();
      close();
    };
    form.addEventListener("keydown", onKey);
    return () => form.removeEventListener("keydown", onKey);
  }, [open]);
}

type Listed = { readonly kind: "loading" } | { readonly kind: "failed" } | { readonly kind: "ready"; readonly sources: TalkSources };
const LOADING: Listed = { kind: "loading" };

const QuoteGlyph = () => (
  <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M4 14c0-4.5 2-7 6-8v3c-2 .6-3 1.8-3 3h3v6H4zm10 0c0-4.5 2-7 6-8v3c-2 .6-3 1.8-3 3h3v6h-6z" fill="currentColor" /></svg>
);

function QuoteCard({ chosen, name, onRemove, onCancel, reading }: QuoteControl & { chosen: Quoted; reading: boolean }) {
  const { source } = chosen;
  const excerpt = source.excerpt.startsWith(`${source.title}\n`) ? source.excerpt.slice(source.title.length + 1) : source.excerpt;
  return (
    <section class="talk-quote" role="group" aria-label={W.talkQuoteTo(name)} data-testid="talk-quote">
      <div class="talk-quote-head">
        <span class="talk-quote-to one-line">{W.talkQuoteTo(name)}</span>
        <button type="button" class="text-button" data-testid="talk-quote-remove" disabled={reading} onClick={onRemove}>{W.talkQuoteRemove}</button>
        <button type="button" class="text-button" data-testid="talk-quote-cancel" disabled={reading} onClick={onCancel}>{W.talkQuoteCancel}</button>
      </div>
      {chosen.gone ? <p class="talk-quote-gone" role="status" data-testid="talk-quote-gone">{W.talkQuoteGone}</p> : <>
        <p class="talk-quote-title" data-testid="talk-quote-title">{source.title}</p>
        <p class="talk-quote-origin one-line" data-testid="talk-quote-origin" title={source.origin}>{source.origin}</p>
        {excerpt !== source.title && <blockquote class="talk-quote-excerpt" data-testid="talk-quote-excerpt">{excerpt}</blockquote>}
      </>}
    </section>
  );
}

export function QuoteSlot({ agent, control, reading, onChosen }: { agent: string; control: QuoteControl; reading: boolean; onChosen: () => void }) {
  const { store } = useApp(), [open, setOpen] = useState(false), [listed, setListed] = useState<Listed>(LOADING), opener = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!open) return;
    const abort = new AbortController();
    const dismiss = (event: Event) => {
      if (event.target instanceof Element && !event.target.closest(".talk-quote-picker, .talk-quote-open")) setOpen(false);
    };
    document.addEventListener("pointerdown", dismiss);
    void store.source.talkSources(agent, abort.signal).then((result) => {
      if (abort.signal.aborted) return;
      setListed(result.kind === "data" ? { kind: "ready", sources: result.data } : result.kind === "missing" ? { kind: "ready", sources: [] } : { kind: "failed" });
    });
    return () => { abort.abort(); document.removeEventListener("pointerdown", dismiss); };
  }, [open, store, agent]);
  usePickerDismiss(open, () => setOpen(false), opener);
  const choose = (source: TalkSource) => { control.onChoose(source); setOpen(false); onChosen(); };
  return (
    <>
      <button ref={opener} type="button" class="talk-attach talk-quote-open" aria-label={W.talkQuoteOpen} aria-expanded={open} aria-controls="talk-quote-picker" data-testid="talk-quote-open" disabled={reading} onClick={() => { setListed(LOADING); setOpen(!open); }}><QuoteGlyph /></button>
      {control.hasPrior && !control.chosen ? <button type="button" class="text-button" disabled={reading} onClick={control.onCancel}>{W.cancel}</button> : null}
      {control.chosen ? <QuoteCard {...control} chosen={control.chosen} reading={reading} /> : null}
      {open ? (
        <ul class="talk-mention talk-quote-picker" id="talk-quote-picker" aria-label={W.talkQuotePick} data-testid="talk-quote-picker">
          {listed.kind === "loading" ? <li class="talk-quote-note" role="status">{W.loading}</li> : null}
          {listed.kind === "failed" ? <li class="talk-quote-note" role="status" data-testid="talk-quote-failed">{W.talkQuoteFailed}</li> : null}
          {listed.kind === "ready" && !listed.sources.length ? <li class="talk-quote-note" role="status" data-testid="talk-quote-none">{W.talkQuoteNone}</li> : null}
          {listed.kind === "ready" ? listed.sources.map((source) => (
            <li key={source.reference}>
              <button type="button" class="talk-quote-option" disabled={reading} aria-label={W.talkQuoteOption(source.title, source.origin)} data-testid="talk-quote-option" onClick={() => choose(source)}>
                <span class="talk-quote-option-title one-line">{source.title}</span><span class="talk-quote-option-origin one-line">{source.origin}</span>
              </button>
            </li>
          )) : null}
        </ul>
      ) : null}
    </>
  );
}
