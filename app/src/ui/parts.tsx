import { createContext, type ComponentChildren, type Context, type JSX, type RefObject } from "preact";
import { useContext, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { BOARD_BASE, type WorkState } from "../api/client";
import type { AppLabel } from "../data/http-source";
import type { ReportImage } from "../data/source";
import type { Store } from "../data/store";
import { restatesReason, type CardRow, type ItemLine, type Model } from "../model";
import type { CardKind } from "../model/kind";
import { ago, duration } from "../time";
import { SEP, STATE_WORD, stateLabel, W } from "../words";
import { ChevronIcon, CodeIcon, DeviceKindIcon, DocsIcon, ResearchIcon } from "./icons";
import { useLinkClick } from "./side-nav";

const KIND_ICON: Record<CardKind, () => JSX.Element> = { code: CodeIcon, docs: DocsIcon, research: ResearchIcon, device: DeviceKindIcon };

export interface AppContext {
  readonly model: Model; readonly store: Store; readonly now: number; readonly wide: boolean;
  readonly selected: string | null; readonly label: AppLabel | null; readonly forgetDevice: (() => void) | null;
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

export const Ctx = createContext<AppContext | null>(null);
export const SeenCtx = createContext<(agent: string) => void>(() => {});
export const useApp = () => needContext(Ctx, "useApp");
export const agentName = (model: Model, id: string | null | undefined) => (id && model.names.get(id)) || "";

const failedPictures = new Set<string>();
let personPictureFailed = false;
const pictureLoads = new Map<string, { readonly image: Promise<ReportImage>; marks: number }>();

function pictureOf(source: Store["source"], path: string): { readonly image: Promise<ReportImage>; gone(): void } {
  const load = pictureLoads.get(path) ?? { image: source.picture(path), marks: 0 };
  pictureLoads.set(path, load);
  load.marks += 1;
  return { image: load.image, gone: () => { if (--load.marks > 0) return; pictureLoads.delete(path); void load.image.then((img) => { if (img.ok) img.release(); }); } };
}

function usePicture(path: string | null, fail: "agent" | "person", key: string): string | null {
  const { store } = useApp(), [url, setUrl] = useState<string | null>(null), [, bump] = useState(0);
  useEffect(() => {
    setUrl(null);
    if (!path) return;
    let live = true;
    const picture = pictureOf(store.source, path);
    void picture.image.then((image) => {
      if (!live) return;
      if (image.ok) return setUrl(image.url);
      if (fail === "agent") failedPictures.add(key); else personPictureFailed = true;
      bump((c) => c + 1);
    });
    return () => { live = false; picture.gone(); };
  }, [path, store, fail, key]);
  return path ? url : null;
}

function AvatarMark({ className, style, letter, url, onFail }: { className: string; style?: Record<string, string>; letter: string; url: string | null; onFail: () => void }) {
  const [, redraw] = useState(0);
  return <span class={className} style={style} aria-hidden="true">{letter}{url ? <img class="mark-picture" src={url} alt="" decoding="async" onError={() => { onFail(); redraw((c) => c + 1); }} /> : null}</span>;
}

export function AgentMark({ id }: { id: string | null | undefined }) {
  const agent = useApp().model.agents.find((c) => c.id === id);
  const path = agent && agent.avatar && !failedPictures.has(agent.id) ? `${BOARD_BASE}/agents/${encodeURIComponent(agent.id)}/avatar` : null;
  const url = usePicture(path, "agent", agent?.id ?? "");
  return !agent ? <span class="mark mark-none" aria-hidden="true" /> : <AvatarMark className="mark" style={{ "--dot": `var(--agent-${agent.index % 6})` }} letter={agent.letter} url={url} onFail={() => failedPictures.add(agent.id)} />;
}

export function PersonFace() {
  const settings = useApp().store.get("settings"), name = settings?.person_name || W.me;
  const url = usePicture(settings?.person_picture === true && !personPictureFailed ? `${BOARD_BASE}/person/avatar` : null, "person", "person");
  return <div class="person-face" data-testid="person"><AvatarMark className="mark mark-person" letter={Array.from(name)[0] ?? ""} url={url} onFail={() => { personPictureFailed = true; }} /><span class="one-line">{name}</span></div>;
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
export const Disclosure = () => <span class="disclosure"><ChevronIcon /></span>;
export const Empty = () => {
  const { store } = useApp();
  return store.version > 0 && store.unread() ? null : <p class="empty">{store.version === 0 ? W.loading : W.empty}</p>;
};
