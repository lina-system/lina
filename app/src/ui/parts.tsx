import { createContext, type ComponentChildren, type JSX } from "preact";
import { useContext, useEffect, useState } from "preact/hooks";
import { BOARD_BASE, type WorkState } from "../api/client";
import type { AppLabel } from "../data/http-source";
import type { ReportImage } from "../data/source";
import type { Store } from "../data/store";
import { restatesReason, type CardRow, type ItemLine, type Model } from "../model";
import { useLinkClick } from "./side-nav";
import { ago, duration } from "../time";
import { SEP, STATE_WORD, stateLabel, W } from "../words";
import { ChevronIcon, CodeIcon, DeviceKindIcon, DocsIcon, ResearchIcon } from "./icons";
import type { CardKind } from "../model/kind";

const KIND_ICON: Record<CardKind, () => JSX.Element> = { code: CodeIcon, docs: DocsIcon, research: ResearchIcon, device: DeviceKindIcon };

export interface AppContext {
  readonly model: Model;
  readonly store: Store;
  readonly now: number;
  readonly wide: boolean;

  readonly selected: string | null;

  readonly label: AppLabel | null;

  readonly forgetDevice: (() => void) | null;
}

export const Ctx = createContext<AppContext | null>(null);

export const SeenCtx = createContext<(agent: string) => void>(() => {});

export function useApp(): AppContext {
  const value = useContext(Ctx);
  if (!value) throw new Error("useApp outside the app shell");
  return value;
}

export function agentName(model: Model, id: string | null | undefined): string {
  return (id && model.names.get(id)) || "";
}

const failedPictures = new Set<string>();
let personPictureFailed = false;

const pictureLoads = new Map<string, { readonly image: Promise<ReportImage>; marks: number }>();

function pictureOf(source: Store["source"], path: string): { readonly image: Promise<ReportImage>; gone(): void } {
  const load = pictureLoads.get(path) ?? { image: source.picture(path), marks: 0 };
  pictureLoads.set(path, load);
  load.marks += 1;
  return {
    image: load.image,
    gone: () => {
      load.marks -= 1;
      if (load.marks > 0) return;
      pictureLoads.delete(path);
      void load.image.then((image) => {
        if (image.ok) image.release();
      });
    },
  };
}

function usePicture(path: string | null, fail: "agent" | "person", key: string): string | null {
  const { store } = useApp();
  const [url, setUrl] = useState<string | null>(null);
  const [, bump] = useState(0);
  useEffect(() => {
    setUrl(null);
    if (!path) return;
    let live = true;
    const picture = pictureOf(store.source, path);
    void picture.image.then((image) => {
      if (!live) return;
      if (image.ok) {
        setUrl(image.url);
        return;
      }
      if (fail === "agent") failedPictures.add(key);
      else personPictureFailed = true;
      bump((count) => count + 1);
    });
    return () => {
      live = false;
      picture.gone();
    };
  }, [path, store, fail, key]);
  return path ? url : null;
}

export function AgentMark({ id }: { id: string | null | undefined }) {
  const { model } = useApp();
  const [, redraw] = useState(0);
  const agent = model.agents.find((candidate) => candidate.id === id);
  const path = agent && agent.avatar && !failedPictures.has(agent.id) ? `${BOARD_BASE}/agents/${encodeURIComponent(agent.id)}/avatar` : null;
  const url = usePicture(path, "agent", agent?.id ?? "");
  if (!agent) return <span class="mark mark-none" aria-hidden="true" />;
  return (
    <span class="mark" style={{ "--dot": `var(--agent-${agent.index % 6})` }} aria-hidden="true">
      {agent.letter}
      {url ? (
        <img
          class="mark-picture"
          src={url}
          alt=""
          decoding="async"
          onError={() => {
            failedPictures.add(agent.id);
            redraw((count) => count + 1);
          }}
        />
      ) : null}
    </span>
  );
}

export function PersonFace() {
  const { store } = useApp();
  const [, redraw] = useState(0);
  const settings = store.get("settings");
  const name = settings?.person_name || W.me;
  const path = settings?.person_picture === true && !personPictureFailed ? `${BOARD_BASE}/person/avatar` : null;
  const url = usePicture(path, "person", "person");
  return (
    <div class="person-face" data-testid="person">
      <span class="mark mark-person" aria-hidden="true">
        {Array.from(name)[0]}
        {url ? (
          <img
            class="mark-picture"
            src={url}
            alt=""
            decoding="async"
            onError={() => {
              personPictureFailed = true;
              redraw((count) => count + 1);
            }}
          />
        ) : null}
      </span>
      <span class="one-line">{name}</span>
    </div>
  );
}

export function StateText({ state, reason, stop }: { state: WorkState; reason?: string | null; stop?: CardRow["stop"] }) {
  return (
    <span class={stop && !stop.known ? "state is-plain" : "state"} data-state={state} data-testid="state">
      {stateWords(state, reason, stop)}
    </span>
  );
}

export function stateWords(state: WorkState, reason?: string | null, stop?: CardRow["stop"]): string {
  return stop ? [STATE_WORD.stopped, stop.words].filter(Boolean).join(SEP) : stateLabel(state, reason);
}

export function cardTime(card: CardRow, now: number): string {
  if (card.when) return card.when;

  if (card.state === "planned") return "";
  if (card.state === "in_progress" && card.startedAt !== null) return duration(now - card.startedAt);
  if (card.state === "done") return card.endedAt !== null ? ago(now - card.endedAt) : "";
  return card.stateAt !== null ? ago(now - card.stateAt) : "";
}

export function sinceText(state: WorkState, since: number | null, now: number): string {
  if (since === null || state === "planned") return "";
  return state === "in_progress" ? duration(now - since) : ago(now - since);
}

export function itemTime(line: ItemLine, now: number): string {
  return line.asked && line.since !== null ? ago(now - line.since) : sinceText(line.state, line.since, now);
}

export function Link({ href, class: className, label, children, current }: { href: string; class?: string; label?: string; children: ComponentChildren; current?: boolean }) {
  const click = useLinkClick();
  return (
    <a href={href} class={className} aria-label={label} aria-current={current ? "page" : undefined} onClick={click}>
      {children}
    </a>
  );
}

export function StateTime({ state, reason, stop, time }: { state: WorkState; reason?: string | null; stop?: CardRow["stop"]; time: string }) {
  return (
    <span class="sub">
      <StateText state={state} reason={reason} stop={stop} />
      {time ? <span class="time">{`${SEP}${time}`}</span> : null}
    </span>
  );
}

export function CardRowView({ card, dim = false, bare = false, kindIcon = true, action, error }: { card: CardRow; dim?: boolean; bare?: boolean; kindIcon?: boolean; action?: ComponentChildren; error?: string }) {
  const { model, now, wide, selected } = useApp();
  const time = cardTime(card, now);
  const state = stateWords(card.state, card.reason, card.stop);
  const label = [agentName(model, card.agent), card.name, card.sub ?? "", state].filter(Boolean).join(SEP);
  const nowLine = card.now && (card.state === "in_progress" ? wide : (card.state === "waiting" || card.state === "stopped") && !state.includes(card.now) && !restatesReason(card.reason, card.now)) ? card.now : null;
  const titleClass = card.title ? "title" : "title is-kind";
  return (
    <li class={`row card-row${card.state === "stopped" ? " is-stopped" : ""}${dim ? " is-dim" : ""}${action ? " has-action" : ""}`} data-testid="row">
      <Link href={card.href} label={label} current={selected === card.href}>
        {kindIcon && card.work !== "code" ? <span class="kind" data-kind={card.work}>{KIND_ICON[card.work]()}</span> : null}
        <AgentMark id={card.agent} />
        {dim ? (
          <span class="lines"><span class="one-line"><span class={titleClass}>{card.name}</span>{bare ? null : <span class="sub">{SEP}</span>}{bare ? null : <StateTime state={card.state} reason={card.reason} stop={card.stop} time={time} />}</span></span>
        ) : (
          <span class="lines">
            <span class={`${titleClass} one-line`}>{card.name}</span>
            {card.sub ? <span class="sub row-sub one-line" data-testid="row-sub">{card.sub}</span> : null}
            <StateTime state={card.state} reason={card.reason} stop={card.stop} time={time} />
            {nowLine ? <span class="sub now one-line" data-testid="row-now">{nowLine}</span> : null}
          </span>
        )}
      </Link>
      {action}
      <ErrorLine line={error} />
    </li>
  );
}

export function CountPair({ count, stopped, showZero = false, countId = "count", stoppedId = "stopped-count" }: { count: number; stopped?: number; showZero?: boolean; countId?: string; stoppedId?: string }) {
  if (!count && !stopped && !showZero) return null;
  return (
    <span class="count-pair">
      {count || showZero ? <span class="count" data-testid={countId}>{count}</span> : null}
      {stopped ? <span class="count is-stopped-count" data-testid={stoppedId} aria-label={W.stoppedCount(stopped)}>{stopped}</span> : null}
    </span>
  );
}

export const Box = ({ title, children, testid }: { title?: string; children: ComponentChildren; testid?: string }) => (
  <section class="box" data-testid={testid}>{title ? <h2 class="box-head">{title}</h2> : null}{children}</section>
);

export const ErrorLine = ({ line }: { line: string | undefined }) => line ? <p class="write-error" role="alert" data-testid="write-error">{line}</p> : null;
export const Disclosure = () => <span class="disclosure"><ChevronIcon /></span>;

export function Empty() {
  const { store } = useApp();
  if (store.version > 0 && store.unread()) return null;
  return <p class="empty">{store.version === 0 ? W.loading : W.empty}</p>;
}
