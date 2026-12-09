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
  /** The hash of the detail open beside the list, for the selected row. */
  readonly selected: string | null;
  /** Which install the app is open on, from the page (lina-app#181); none draws no chip. */
  readonly label: AppLabel | null;
  /** Drops the token kept on this device. Null when the core is synthetic, so the row is absent. */
  readonly forgetDevice: (() => void) | null;
}

export const Ctx = createContext<AppContext | null>(null);

/** A chat says that its history has landed and its messages are drawn (lina-app#514). The app keeps what was shown only then. */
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

/** A picture's one read, shared by the marks that show it now. */
const pictureLoads = new Map<string, { readonly image: Promise<ReportImage>; marks: number }>();

/**
 * The path's picture for one mark, and what that mark calls when it goes. With its last mark gone the picture's object
 * address is released and the next mark reads the path again, so a replaced picture is shown (lina#105).
 */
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

/** A running card's to-dos as a thin bar and their count (▮▮▮▯▯ 3/5); the number is the text, the bar its picture. */
export function Progress({ done, total, word = false }: { done: number; total: number; word?: boolean }) {
  return (
    <span class="progress" data-testid="progress" aria-label={W.todoProgress(done, total)}>
      <span class="progress-bar" aria-hidden="true">
        <span class="progress-fill" style={{ width: `${Math.round((100 * Math.min(done, total)) / total)}%` }} />
      </span>
      <span class="progress-count" aria-hidden="true">
        {word ? W.todoProgress(done, total) : W.progress(done, total)}
      </span>
    </span>
  );
}

export function StateText({ state, reason, stop }: { state: WorkState; reason?: string | null; stop?: CardRow["stop"] }) {
  return (
    <span class={stop && !stop.known ? "state is-plain" : "state"} data-state={state} data-testid="state">
      {stateWords(state, reason, stop)}
    </span>
  );
}

/** A row's state words: a stopped row's few words of why and who it waits on (CardRow.stop), else the state label. */
export function stateWords(state: WorkState, reason?: string | null, stop?: CardRow["stop"]): string {
  return stop ? [STATE_WORD.stopped, stop.words].filter(Boolean).join(SEP) : stateLabel(state, reason);
}

/**
 * A card's time on a list: a running card counts up (n분째); every other card says how long ago, a finished one how
 * long ago it ended (완료 · 20분 전). A row that reads the same lines as another of its group says when it moved instead
 * (CardRow.when, lina-app#152).
 */
export function cardTime(card: CardRow, now: number): string {
  if (card.when) return card.when;
  // A planned card has not started: no time beside it at all.
  if (card.state === "planned") return "";
  if (card.state === "in_progress" && card.startedAt !== null) return duration(now - card.startedAt);
  if (card.state === "done") return card.endedAt !== null ? ago(now - card.endedAt) : "";
  return card.stateAt !== null ? ago(now - card.stateAt) : "";
}

/** A record's time beside its state; a planned one has not started, so none, as on a card's row (cardTime, lina-app#179). */
export function sinceText(state: WorkState, since: number | null, now: number): string {
  if (since === null || state === "planned") return "";
  return state === "in_progress" ? duration(now - since) : ago(now - since);
}

/** A goal's or to-do's state line's time (itemLine): an open decision waits since it was asked. */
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

export function CardRowView({ card, dim = false, bare = false, kindIcon = true, action: offered, error }: { card: CardRow; dim?: boolean; bare?: boolean; kindIcon?: boolean; action?: ComponentChildren; error?: string }) {
  const { model, now, wide, selected } = useApp();
  // A card from a board the core only reads (lina#481) offers no write, such as 다시 시도 (lina-app#149).
  const action = card.readOnly ? undefined : offered;
  const time = cardTime(card, now);
  const progress = wide && card.state === "in_progress" && card.progress ? card.progress : null;
  const state = stateWords(card.state, card.reason, card.stop);
  const label = [agentName(model, card.agent), card.name, card.sub ?? "", card.ask ?? "", state, progress ? W.todoProgress(progress.done, progress.total) : ""].filter(Boolean).join(SEP);
  // What the card does now (cardNow) under its state line: a going card's on a wide screen, a waiting or stopped card's
  // at every width (lina-app#269), unless its state line already says those words.
  const nowLine = card.now && (card.state === "in_progress" ? wide : (card.state === "waiting" || card.state === "stopped") && !state.includes(card.now) && !restatesReason(card.reason, card.now)) ? card.now : null;
  // No title: the kind word (a card's detail) or 제목 없음 (a list row) stands in its place, grey.
  const titleClass = card.title ? "title" : "title is-kind";
  return (
    <li class={`row card-row${card.state === "stopped" ? " is-stopped" : ""}${dim ? " is-dim" : ""}${action ? " has-action" : ""}`} data-testid="row">
      <Link href={card.href} label={label} current={selected === card.href}>
        {kindIcon && card.work !== "code" ? <span class="kind" data-kind={card.work}>{KIND_ICON[card.work]()}</span> : null}
        <AgentMark id={card.agent} />
        {dim ? (
          <span class="lines">
            <span class="one-line">
              <span class={titleClass}>{card.name}</span>
              {bare ? null : <span class="sub">{SEP}</span>}
              {bare ? null : <StateTime state={card.state} reason={card.reason} stop={card.stop} time={time} />}
            </span>
          </span>
        ) : (
          <span class="lines">
            <span class={`${titleClass} one-line`}>{card.name}</span>
            {card.sub ? (
              <span class="sub row-sub one-line" data-testid="row-sub">
                {card.sub}
              </span>
            ) : null}
            {card.ask ? (
              <span class="sub stop-ask one-line" data-testid="stop-ask">
                {card.ask}
              </span>
            ) : null}
            <StateTime state={card.state} reason={card.reason} stop={card.stop} time={time} />
            {nowLine ? (
              <span class="sub now one-line" data-testid="row-now">
                {nowLine}
              </span>
            ) : null}
          </span>
        )}
        {progress ? <Progress done={progress.done} total={progress.total} /> : null}
      </Link>
      {action}
      <ErrorLine line={error} />
    </li>
  );
}

/**
 * The one way a count is drawn: the grey number of a list, then its stopped cards as a small red number,
 * never summed. The sidebar, section headings and the agent head all use it.
 */
export function CountPair({ count, stopped, showZero = false, countId = "count", stoppedId = "stopped-count" }: { count: number; stopped?: number; showZero?: boolean; countId?: string; stoppedId?: string }) {
  if (!count && !stopped && !showZero) return null;
  return (
    <span class="count-pair">
      {count || showZero ? (
        <span class="count" data-testid={countId}>
          {count}
        </span>
      ) : null}
      {stopped ? (
        <span class="count is-stopped-count" data-testid={stoppedId} aria-label={W.stoppedCount(stopped)}>
          {stopped}
        </span>
      ) : null}
    </span>
  );
}

export function Box({ title, children, testid }: { title?: string; children: ComponentChildren; testid?: string }) {
  return (
    <section class="box" data-testid={testid}>
      {title ? <h2 class="box-head">{title}</h2> : null}
      {children}
    </section>
  );
}

export function ErrorLine({ line }: { line: string | undefined }) {
  if (!line) return null;
  return (
    <p class="write-error" role="alert" data-testid="write-error">
      {line}
    </p>
  );
}

export function Disclosure() {
  return (
    <span class="disclosure">
      <ChevronIcon />
    </span>
  );
}

/**
 * A list with no rows: 없음, or 불러오는 중 while the first read of the lists has not answered yet. Nothing while a list
 * was never read (lina-app#199): its rows are not known, and the head says the read failed.
 */
export function Empty() {
  const { store } = useApp();
  if (store.version > 0 && store.unread()) return null;
  return <p class="empty">{store.version === 0 ? W.loading : W.empty}</p>;
}
