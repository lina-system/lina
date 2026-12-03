import { createContext, type ComponentChildren, type JSX } from "preact";
import { useContext, useEffect, useState } from "preact/hooks";
import { BOARD_BASE, type WorkState } from "../api/client";
import type { AppLabel } from "../data/http-source";
import type { ReportImage } from "../data/source";
import type { Store } from "../data/store";
import { restatesReason, type CardRow, type ItemLine, type Model, type Section } from "../model";
import { linkClick } from "../router";
import { ago, duration } from "../time";
import { KIND_WORD, SEP, STATE_WORD, stateLabel, W } from "../words";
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

const pictureLoads = new Map<string, Promise<ReportImage>>();

function pictureOf(source: Store["source"], path: string): Promise<ReportImage> {
  const pending = pictureLoads.get(path);
  if (pending) return pending;
  const next = source.picture(path);
  pictureLoads.set(path, next);
  return next;
}

function usePicture(path: string | null, fail: "agent" | "person", key: string): string | null {
  const { store } = useApp();
  const [url, setUrl] = useState<string | null>(null);
  const [, bump] = useState(0);
  useEffect(() => {
    setUrl(null);
    if (!path) return;
    let live = true;
    void pictureOf(store.source, path).then((image) => {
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

/** A work card's kind: its icon, and the kind word beside it in a detail head. */
export function KindMark({ work, word = false }: { work: CardKind; word?: boolean }) {
  return (
    <span class="kind-mark" data-testid="kind">
      <span class="kind" data-kind={work}>
        {KIND_ICON[work]()}
      </span>
      {word ? <span class="kind-name">{KIND_WORD[work]}</span> : null}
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

/** A goal's or to-do's state line's time (itemLine): an open decision waits since it was asked, as its 수신함 row says. */
export function itemTime(line: ItemLine, now: number): string {
  return line.asked && line.since !== null ? ago(now - line.since) : sinceText(line.state, line.since, now);
}

export function Link({ href, class: className, label, children, current }: { href: string; class?: string; label?: string; children: ComponentChildren; current?: boolean }) {
  return (
    <a href={href} class={className} aria-label={label} aria-current={current ? "page" : undefined} onClick={linkClick}>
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

export function SectionHead({ section }: { section: Section<unknown> }) {
  if (!section.title) return null;
  return (
    <h2 class="section-head" data-testid={`head-${section.id}`}>
      <span>{section.title}</span>
      <CountPair count={section.count} stopped={section.stopped} showZero />
    </h2>
  );
}

export function ListSection<T>({ section, render, label }: { section: Section<T>; render: (row: T) => ComponentChildren; label?: string }) {
  if (!section.count && !section.stopped) return null;
  return (
    <section class="list-section" data-testid={`section-${section.id}`}>
      <SectionHead section={section} />
      <ul class="rows" aria-label={label ?? section.title}>
        {section.rows.map(render)}
      </ul>
    </section>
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

/**
 * A to-do's round mark where pressing it does nothing (a work card's to-dos): a plain status mark, not a control. A
 * done one says 완료 to a screen reader; an open one says nothing beside its title (lina-app#128).
 */
export function CheckBox({ done }: { done: boolean }) {
  return (
    <>
      <span class={`check${done ? " is-done" : ""}`} aria-hidden="true" data-testid="todo-mark" />
      {done ? <span class="visually-hidden">{STATE_WORD.done}</span> : null}
    </>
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

export function Dial({ done, totalCount }: { done: number; totalCount: number }) {
  const r = 8;
  const circumference = 2 * Math.PI * r;
  const part = totalCount ? done / totalCount : 0;
  return (
    <svg class="dial" width="20" height="20" viewBox="0 0 20 20" aria-hidden="true" focusable="false">
      <circle cx="10" cy="10" r={r} class="dial-track" />
      {part > 0 ? <circle cx="10" cy="10" r={r} class="dial-fill" stroke-dasharray={`${circumference * part} ${circumference}`} transform="rotate(-90 10 10)" /> : null}
    </svg>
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
