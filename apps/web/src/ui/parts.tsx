import { createContext, type ComponentChildren, type Context, type JSX, type RefObject } from "preact";
import { useContext, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { agentPath, BOARD_BASE, type WorkState } from "../../../client/src/api/client";
import type { AppLabel } from "../../../client/src/data/http-source";
import type { ReportImage } from "../../../client/src/data/source";
import type { Store } from "../../../client/src/data/store";
import { restatesReason, type Agent, type CardRow, type ItemLine, type Model } from "../../../client/src/model";
import type { CardKind } from "../../../client/src/model/kind";
import { ago, duration } from "../../../client/src/time";
import { SEP, STATE_WORD, stateLabel, W } from "../../../client/src/words";
import type { Outgoing } from "../push";
import type { ReloadHeld } from "../kept-drafts";
import { ChevronIcon, CloseIcon, CodeIcon, DeviceKindIcon, DocsIcon, FolderIcon, ResearchIcon } from "./icons";
import { useLinkClick } from "./side-nav";

const KIND_ICON: Record<CardKind, () => JSX.Element> = { code: CodeIcon, docs: DocsIcon, research: ResearchIcon, device: DeviceKindIcon };

export interface AppContext {
  readonly page?: string | null;
  readonly model: Model; readonly store: Store; readonly now: number; readonly wide: boolean;
  readonly selected: string | null; readonly label: AppLabel | null; readonly forgetDevice: (() => void) | null;
  /** Starts the page again with every unsent draft, and returns only when the page stays, with the reason. */
  readonly reload: () => Promise<ReloadHeld>;
}

export function needContext<T>(ctx: Context<T | null>, name: string): T {
  const value = useContext(ctx);
  if (!value) throw new Error(`${name} outside the app shell`);
  return value;
}

export function useMedia(query: string, fallback = false): boolean {
  const [matches, setMatches] = useState(() => (typeof window.matchMedia === "function" ? window.matchMedia(query).matches : fallback));
  useEffect(() => {
    if (typeof window.matchMedia !== "function") return;
    const media = window.matchMedia(query), update = () => setMatches(media.matches);
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, [query]);
  return matches;
}

export function useResize(targets: () => (Element | null | undefined) | readonly (Element | null | undefined)[], onResize: () => void, deps: readonly unknown[] = []): void {
  const fn = useRef(onResize);
  fn.current = onResize;
  useLayoutEffect(() => {
    const raw = targets(), list = (Array.isArray(raw) ? raw : [raw]).filter((e): e is Element => Boolean(e));
    if (!list.length) return;
    fn.current();
    if (typeof ResizeObserver !== "function") return;
    const observer = new ResizeObserver(() => fn.current());
    for (const el of list) observer.observe(el);
    return () => observer.disconnect();
  }, deps);
}

export function useDismiss(open: boolean, onClose: () => void, opts: { ref?: RefObject<HTMLElement | null>; skip?: (e: KeyboardEvent) => boolean; preventDefault?: boolean } = {}): void {
  const latest = useRef({ onClose, opts });
  latest.current = { onClose, opts };
  useLayoutEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      const { onClose: close, opts: o } = latest.current;
      if (e.key !== "Escape" || e.isComposing || e.defaultPrevented || o.skip?.(e)) return;
      if (o.preventDefault) e.preventDefault();
      close();
    };
    const onDown = (e: Event) => { const { onClose: close, opts: o } = latest.current; if (o.ref && !o.ref.current?.contains(e.target as Node)) close(); };
    document.addEventListener("keydown", onKey);
    if (opts.ref) document.addEventListener("pointerdown", onDown);
    return () => { document.removeEventListener("keydown", onKey); if (opts.ref) document.removeEventListener("pointerdown", onDown); };
  }, [open]);
}

/** A click on a modal dialog's backdrop targets the dialog itself, as does one on its padding, so compare against its box. */
export function onBackdrop(dialog: HTMLElement | null, e: MouseEvent): boolean {
  if (!dialog || e.target !== dialog) return false;
  const box = dialog.getBoundingClientRect();
  return e.clientX < box.left || e.clientX > box.right || e.clientY < box.top || e.clientY > box.bottom;
}

export const Ctx = createContext<AppContext | null>(null);
export const SeenCtx = createContext<(agent: string) => void>(() => {});
export const useApp = () => needContext(Ctx, "useApp");
export const OutgoingCtx = createContext<Outgoing | null>(null);

/**
 * Drops the waiting notifications of an item this component draws, once per opening; null while nothing is drawn. For
 * what the core does not drop itself: it does on GET /goals/items/{id}, so the item screens need no call.
 */
export function useOutgoingSeen(kind: "todo" | "goal" | "report", id: string | null): void {
  const outgoing = useContext(OutgoingCtx);
  useEffect(() => (id === null ? undefined : outgoing?.opened({ item_kind: kind, item_id: id })), [outgoing, kind, id]);
}

export const agentName = (model: Model, id: string | null | undefined) => (id && model.names.get(id)) || "";

type PictureLoad = { readonly image: Promise<ReportImage>; marks: number };
const pictures = new WeakMap<Store["source"], Map<string, PictureLoad>>();

function pictureOf(source: Store["source"], path: string): { readonly image: Promise<ReportImage>; gone(): void } {
  const pictureLoads = pictures.get(source) ?? new Map<string, PictureLoad>();
  pictures.set(source, pictureLoads);
  const load = pictureLoads.get(path) ?? { image: source.picture(path), marks: 0 };
  pictureLoads.set(path, load);
  load.marks += 1;
  return { image: load.image, gone: () => { if (--load.marks > 0) return; pictureLoads.delete(path); void load.image.then((img) => { if (img.ok) img.release(); }); } };
}

function usePicture(path: string | null): string | null {
  const { store } = useApp(), [loaded, setLoaded] = useState<{ path: string; store: Store; url: string } | null>(null);
  useEffect(() => {
    setLoaded(null);
    if (!path) return;
    let live = true;
    const picture = pictureOf(store.source, path);
    void picture.image.then((image) => {
      if (live && image.ok) setLoaded({ path, store, url: image.url });
    });
    return () => { live = false; picture.gone(); };
  }, [path, store]);
  return loaded?.path === path && loaded.store === store ? loaded.url : null;
}

function AvatarMark({ className, style, letter, url }: { className: string; style?: Record<string, string>; letter: string; url: string | null }) {
  const [broken, setBroken] = useState<string | null>(null);
  return <span class={className} style={style} aria-hidden="true">{letter}{url && url !== broken ? <img class="mark-picture" src={url} alt="" decoding="async" onError={() => setBroken(url)} /> : null}</span>;
}

function initialInk(color: string): string {
  const linear = (start: number) => {
    const channel = parseInt(color.slice(start, start + 2), 16) / 255;
    return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
  };
  const luminance = 0.2126 * linear(1) + 0.7152 * linear(3) + 0.0722 * linear(5);
  return luminance > 0.179 ? "black" : "white";
}

/** The agent's one colour, wherever it is drawn. */
export const agentColor = (agent: Pick<Agent, "color" | "face">) => agent.color ?? `var(--agent-${agent.face})`;

export function AgentMark({ id }: { id: string | null | undefined }) {
  const agent = useApp().model.agents.find((c) => c.id === id);
  const url = usePicture(agent ? `${agentPath(agent.id)}/avatar` : null);
  if (!agent) return <span class="mark mark-none" aria-hidden="true" />;
  const style: Record<string, string> = { "--dot": agentColor(agent) };
  if (agent.color) style.color = initialInk(agent.color);
  return <AvatarMark className="mark" style={style} letter={agent.letter} url={url} />;
}

export const personName = (store: Store) => store.get("settings")?.person_name || W.me;

export function PersonMark() {
  const { store } = useApp();
  const url = usePicture(store.get("settings")?.person_picture === true ? `${BOARD_BASE}/person/avatar` : null);
  return <AvatarMark className="mark mark-person" letter={Array.from(personName(store))[0] ?? ""} url={url} />;
}

export const StateText = ({ state, reason, stop }: { state: WorkState; reason?: string | null; stop?: CardRow["stop"] }) => (
  <span class={stop && !stop.known ? "state is-plain" : "state"} data-state={state} data-testid="state">{stateWords(state, reason, stop)}</span>
);

export const stateWords = (state: WorkState, reason?: string | null, stop?: CardRow["stop"]) =>
  stop ? [STATE_WORD.stopped, stop.words].filter(Boolean).join(SEP) : stateLabel(state, reason);

export function sinceText(state: WorkState, since: number | null, now: number): string {
  return since === null || state === "planned" ? "" : state === "in_progress" ? duration(now - since) : ago(now - since);
}

export const cardTime = (card: CardRow, now: number) =>
  card.when || sinceText(card.state, card.state === "in_progress" ? card.startedAt : card.state === "done" ? card.endedAt : card.stateAt, now);

export const itemTime = (line: ItemLine, now: number) =>
  line.asked && line.since !== null ? ago(now - line.since) : sinceText(line.state, line.since, now);

export function Link({ href, class: className, label, children, current }: { href: string; class?: string; label?: string; children: ComponentChildren; current?: boolean }) {
  return <a href={href} class={className} aria-label={label} aria-current={current ? "page" : undefined} onClick={useLinkClick()}>{children}</a>;
}

export const StateTime = ({ state, reason, stop, time }: { state: WorkState; reason?: string | null; stop?: CardRow["stop"]; time: string }) => (
  <span class="sub"><StateText state={state} reason={reason} stop={stop} />{time ? <span class="time">{`${SEP}${time}`}</span> : null}</span>
);

export function CardRowView({ card, dim = false, bare = false, kindIcon = true, action, error }: { card: CardRow; dim?: boolean; bare?: boolean; kindIcon?: boolean; action?: ComponentChildren; error?: string }) {
  const { model, now, wide, selected } = useApp(), time = cardTime(card, now), state = stateWords(card.state, card.reason, card.stop);
  const label = [agentName(model, card.agent), card.name, card.sub ?? "", state].filter(Boolean).join(SEP);
  const nowLine = card.now && (card.state === "in_progress" ? wide : (card.state === "waiting" || card.state === "stopped") && !state.includes(card.now) && !restatesReason(card.reason, card.now)) ? card.now : null;
  const titleClass = card.title ? "title" : "title is-kind";
  return (
    <li class={`row card-row${card.state === "stopped" ? " is-stopped" : ""}${dim ? " is-dim" : ""}${action ? " has-action" : ""}`} data-testid="row">
      <Link href={card.href} label={label} current={selected === card.href}>
        {kindIcon && card.work !== "code" ? <span class="kind" data-kind={card.work}>{KIND_ICON[card.work]()}</span> : null}
        <AgentMark id={card.agent} />
        {dim ? <span class="lines"><span class="one-line"><span class={titleClass}>{card.name}</span>{!bare && <><span class="sub">{SEP}</span><StateTime state={card.state} reason={card.reason} stop={card.stop} time={time} /></>}</span></span> : (
          <span class="lines">
            <span class={`${titleClass} one-line`}>{card.name}</span>
            {card.sub ? <span class="sub row-sub one-line" data-testid="row-sub">{card.sub}</span> : null}
            <StateTime state={card.state} reason={card.reason} stop={card.stop} time={time} />
            {nowLine ? <span class="sub now one-line" data-testid="row-now">{nowLine}</span> : null}
          </span>
        )}
      </Link>
      {action}<ErrorLine line={error} />
    </li>
  );
}

export function CountPair({ count, stopped, showZero = false, countId = "count", stoppedId = "stopped-count" }: { count: number; stopped?: number; showZero?: boolean; countId?: string; stoppedId?: string }) {
  if (!count && !stopped && !showZero) return null;
  return <span class="count-pair">{count || showZero ? <span class="count" data-testid={countId}>{count}</span> : null}{stopped ? <span class="count is-stopped-count" data-testid={stoppedId} aria-label={W.stoppedCount(stopped)}>{stopped}</span> : null}</span>;
}

export const Box = ({ title, children, testid }: { title?: string; children: ComponentChildren; testid?: string }) =>
  <section class="box" data-testid={testid}>{title ? <h2 class="box-head">{title}</h2> : null}{children}</section>;
export const ErrorLine = ({ line }: { line: string | undefined }) => line ? <p class="write-error" role="alert" data-testid="write-error">{line}</p> : null;
/** A control the core refuses for this device: it keeps its place in the tab order, so a screen reader reaches why. */
export const refusedProps = (refused: boolean, why: string) => (refused ? { "aria-disabled": true, "aria-describedby": why } as const : {});
export const Refused = ({ id, line }: { id: string; line: string | null }) => line ? <span hidden id={id} data-testid="refused-why">{line}</span> : null;
export const Disclosure = () => <span class="disclosure"><ChevronIcon /></span>;
export const CloseButton = ({ onClose, testid }: { onClose: () => void; testid: string }) =>
  <button type="button" class="tool close-button" aria-label={W.close} title={W.close} onClick={onClose} data-testid={testid}><CloseIcon /></button>;
/** What an output card shows (class `output-card`, docs/design/cards.md): the folder mark, the file's name and the chevron. */
export const OutputFace = ({ name, note, children }: { name: string; note?: ComponentChildren; children?: ComponentChildren }) => <><FolderIcon />{children}<span class="output-name one-line">{name}</span>{note}<ChevronIcon /></>;
export const Empty = () => {
  const { store } = useApp();
  return store.version > 0 && store.unread() ? null : <p class="empty">{store.version === 0 ? W.loading : W.empty}</p>;
};
