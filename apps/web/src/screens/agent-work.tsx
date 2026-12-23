import type { ComponentChildren } from "preact";
import { useEffect, useId, useState } from "preact/hooks";
import { agentFinalItems, type Automation, type AutomationAction, type GoalItem } from "../../../client/src/api/client";
import type { ReadResult, Source } from "../../../client/src/data/source";
import type { Store } from "../../../client/src/data/store";
import { itemLine, itemWords } from "../../../client/src/model";
import { plainSchedule } from "../../../client/src/model/schedule";
import type { SideItem } from "../side";
import { clock, dateClock } from "../../../client/src/time";
import { CardMark, useCards } from "../ui/card";
import { ActivityIcon, ChatIcon, NoteIcon, SlidersIcon } from "../ui/icons";
import { AgentMark, agentName, Disclosure, itemTime, useApp } from "../ui/parts";
import { useOpen, useSideNav } from "../ui/side-nav";
import { AUTOMATION, SEP, STATE_WORD, W } from "../../../client/src/words";
import { useTurnWord } from "./talk";
import "./agent-work.css";

const toggleOf = (automation: Automation) => automation.state === "on" ? "pause" : automation.state === "off" ? "resume" : null;
/** When a routine or a follow-up runs, or what a monitor watches, in plain words; null when it has none. */
function plainWhen({ kind, when, measure, direction, threshold, unit }: Automation): string | null {
  if (kind === "routine") return plainSchedule(when);
  // A routine that checks a condition is a monitor too: its condition is a sentence and has no parts.
  if (kind === "monitor") return direction ? `${measure} ${threshold} ${unit} ${AUTOMATION.direction[direction]}` : when;
  const due = Date.parse(when.split(" ")[0]) / 1000;
  return Number.isNaN(due) ? null : dateClock(due);
}

const GLYPH = {
  repeat: "M16 3.5 19.5 7 16 10.5M4.5 11V9.5A2.5 2.5 0 0 1 7 7h12.5M8 20.5 4.5 17 8 13.5M19.5 13v1.5A2.5 2.5 0 0 1 17 17H4.5",
  pause: "M7 5h3v14H7zM14 5h3v14h-3z",
  play: "M7.5 5v14l11-7z",
  check: "m6 12.5 4 4 8-9",
  cross: "m7 7 10 10M7 17 17 7",
  passed: "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0M8 12.5l2.7 2.7L16 9.5",
  failed: "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0M9 9l6 6M9 15l6-6",
} as const;
const Glyph = ({ name }: { name: keyof typeof GLYPH }) => (
  <svg class="icon icon-stroke" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="var(--icon-stroke)" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d={GLYPH[name]} /></svg>
);

function ReadState({ status, empty }: { status: ReturnType<Store["status"]>; empty: string }) {
  const { store } = useApp();
  if (status === "failed") return <p role="alert">{W.readFailed()} <button class="text-button" onClick={() => void store.readFailed()}>{W.retry}</button></p>;
  return <p class="sub">{status === "pending" ? W.loading : status === "missing" ? W.notFound : empty}</p>;
}

/** `alone`: the title is the button's whole name, and the second line describes it. */
function Row({ item, icon, title, line, alone = false }: { item: SideItem; icon: ComponentChildren; title: string; line?: string; alone?: boolean }) {
  const open = useOpen(), id = useId();
  return (
    <li class="row">
      <button type="button" class="row-button" onClick={() => open(item)} {...(alone ? { "aria-label": title, "aria-describedby": line ? id : undefined } : {})}>
        <span class="row-mark">{icon}</span>
        <span class="lines"><span class="title wrap-line">{title}</span>{line && <span id={id} class="sub wrap-line">{line}</span>}</span>
        <Disclosure />
      </button>
    </li>
  );
}

const GOING = ["on", "watching", "waiting"] as const satisfies readonly Automation["state"][];

function automationLine(status: ReturnType<Store["status"]>, automations: readonly Automation[]): string {
  if (status === "pending") return W.loading;
  if (status !== "ok") return W.readFailed();
  const counts = GOING.map((state) => [state, automations.filter((each) => each.state === state).length] as const).filter(([, count]) => count);
  const idle = automations.find((each) => each.state === "off") ?? automations[0], runs = automations.flatMap((each) => each.next_run ?? []);
  return [...(counts.length ? counts.map(([state, count]) => `${AUTOMATION[state]} ${count}`) : [idle ? AUTOMATION[idle.state] : W.empty]), runs.length && `${AUTOMATION.next} ${dateClock(Math.min(...runs))}`].filter(Boolean).join(SEP);
}

function useAutomationChange(agent: string, id: string) {
  const { store } = useApp(), [pending, setPending] = useState(false), [refusedAt, setRefusedAt] = useState<number>();
  const revision = () => store.get("automations", agent)?.automations.find((each) => each.id === id)?.revision;
  async function change(action: AutomationAction) {
    setPending(true); setRefusedAt(undefined);
    const result = await store.write((source) => source.changeAutomation(agent, id, action), { refresh: false });
    if (result.ok || result.status === 404) await store.invalidate([["automations", agent]]);
    setPending(false);
    if (!result.ok) setRefusedAt(revision());
  }
  // A refusal is about the record it was given for: once that has changed, it says nothing.
  return { pending, refused: refusedAt !== undefined && refusedAt === revision(), change };
}

/** The agent's card: who it is and what it does now. The status waits for the goals and the chat's history, so it never says resting too early. */
function AgentCard({ agent, goal, ready }: { agent: string; goal: GoalItem | undefined; ready: boolean }) {
  const { model, store } = useApp(), open = useOpen(), side = useSideNav(), turn = useTurnWord(agent);
  const role = store.get("agents")?.agents.find((each) => each.id === agent)?.specialty;
  return (
    <section class="group-card agent-person" data-testid="agent-person">
      <div class="agent-person-head">
        <AgentMark id={agent} />
        <span class="lines"><strong class="wrap-line">{agentName(model, agent)}</strong>{role && <span class="sub wrap-line">{role}</span>}</span>
      </div>
      {ready && (goal || turn !== undefined) && (
        <div role="group" aria-label={W.doingNow} data-testid="agent-now">
          {goal ? <button type="button" class="agent-now is-going" onClick={() => open({ kind: "item", id: goal.id })}><span class="wrap-line">{[STATE_WORD.in_progress, goal.title].join(SEP)}</span></button>
            : <span class={`agent-now${turn ? " is-going" : ""}`}><span class="wrap-line">{turn ?? W.resting}</span></span>}
        </div>
      )}
      <button type="button" class="agent-button is-soft" onClick={() => side.close(agent, true)}><ChatIcon />{W.talkField}</button>
    </section>
  );
}

/** A read of the panel outside the store. One that failed is made again when the store next changes; a refused one is not. */
function usePanelRead<T>(agent: string, read: (source: Source, agent: string) => Promise<ReadResult<T>>): T | undefined {
  const { store } = useApp(), [data, setData] = useState<T>();
  useEffect(() => {
    let current = true, failed = false, changed = false;
    const run = async () => {
      failed = changed = false;
      const result = await read(store.source, agent);
      if (!current) return;
      if (result.kind === "data") setData(result.data);
      failed = result.kind === "failed" && !result.denied;
      if (failed && changed) void run();
    };
    const stop = store.subscribe(() => { changed = true; if (failed) void run(); });
    void run();
    return () => { current = false; stop(); };
  }, [agent, store, read]);
  return data;
}
const readSettings = (source: Source, agent: string) => source.agentSettings(agent);
const readNotebook = (source: Source, agent: string) => source.notebook(agent);

// `relationship` stays out: the core writes one of two fixed sentences there, not the agent's own words (docs/design/chat.md, Read model).
function Tastes({ agent }: { agent: string }) {
  const tastes = usePanelRead(agent, readSettings)?.taste_summary;
  if (!tastes) return null;
  return (
    <section data-testid="agent-tastes">
      <h3>{W.tastes}</h3>
      <ul class="rows group-card" aria-label={W.tastes}><li class="row"><div class="row-body"><span class="lines title wrap-line">{tastes}</span></div></li></ul>
    </section>
  );
}

function useNotebookLine(agent: string): string | undefined {
  const entries = usePanelRead(agent, readNotebook)?.entries;
  if (!entries?.length) return undefined;
  const going = entries.filter((entry) => entry.verdict === "open").length;
  return [W.notebookCount(entries.length), going && `${W.verdict.open} ${going}`].filter(Boolean).join(SEP);
}

function Records({ agent }: { agent: string }) {
  const { store } = useApp(), turn = useTurnWord(agent), notebook = useNotebookLine(agent);
  return (
    <section>
      <h3>{W.agentRecords}</h3>
      <ul class="rows group-card" aria-label={W.agentRecords}>
        <Row item={{ kind: "activity" }} icon={<ActivityIcon />} title={W.activity} line={turn ?? undefined} />
        <Row item={{ kind: "automations" }} icon={<Glyph name="repeat" />} title={AUTOMATION.title} line={automationLine(store.status("automations", agent), store.get("automations", agent)?.automations ?? [])} />
        <Row item={{ kind: "notebook" }} icon={<NoteIcon />} title={W.notebook} line={notebook} alone />
        <Row item={{ kind: "agent-settings" }} icon={<SlidersIcon />} title={W.agentSettings} line={[W.agentName, W.faceColor, W.model, W.timezone].join(SEP)} alone />
      </ul>
    </section>
  );
}

export function AgentWork({ agent }: { agent: string }) {
  const { model, now, store } = useApp(), cardFor = useCards();
  const goalLine = (goal: GoalItem) => {
    if (goal.state === "done") return `${W.done}${SEP}${dateClock(goal.since)}`;
    const line = itemLine(model, goal);
    return [itemWords(line), itemTime(line, now)].filter(Boolean).join(SEP);
  };
  const active = model.agentGoals.find((entry) => entry.agent.id === agent)?.goals.map((line) => line.item) ?? [];
  active.sort((a, b) => Number(b.state === "running") - Number(a.state === "running") || b.since - a.since);
  const recent = agentFinalItems(agent);
  const done = (store.get("items", recent)?.items ?? [])
    .filter((item): item is GoalItem => item.kind === "goal" && item.agent === agent && item.state === "done")
    .sort((a, b) => b.since - a.since);
  const goals = [...active, ...done];
  const goalStatus = store.status("items") === "ok" ? store.status("items", recent) : store.status("items");
  return (
    <div class="agent-work">
      <AgentCard agent={agent} goal={active.find((goal) => goal.state === "running")} ready={store.status("items") === "ok"} />
      <Tastes key={agent} agent={agent} />
      <section>
        <h3>{W.goals}</h3>
        <ul class="rows group-card" aria-label={W.goals}>
          {goals.map((goal) => <Row key={goal.id} item={{ kind: "item", id: goal.id }} icon={<CardMark card={cardFor(goal)} />} title={goal.title} line={goalLine(goal)} />)}
        </ul>
        {(!goals.length || goalStatus !== "ok") && <ReadState status={goalStatus} empty={W.empty} />}
      </section>
      <Records key={`records:${agent}`} agent={agent} />
    </div>
  );
}

type Fire = Automation["fires"][number];
// The core names an outcome only for some runs; a run without one is said to have run, not to have succeeded.
const outcomeWord = (fire: Fire) => AUTOMATION[fire.outcome ?? "fired"];
const FIRE_MARK = { failed: "cross", quiet: "check", reported: "check", skipped_by_check: null } as const satisfies Record<NonNullable<Fire["outcome"]>, keyof typeof GLYPH | null>;

function DayClock({ at }: { at: number }) {
  const time = clock(at);
  return <span><span class="routine-day">{dateClock(at).replace(time, `(${AUTOMATION.dayNames[new Date(at * 1000).getDay()]})`)}</span> {time}</span>;
}

function RoutineRow({ agent, automation }: { agent: string; automation: Automation }) {
  const open = useOpen(), { pending, refused, change } = useAutomationChange(agent, automation.id), toggle = toggleOf(automation), last = automation.fires[0];
  const mark = last?.outcome && FIRE_MARK[last.outcome];
  const planned = automation.kind === "follow_up" && automation.next_run !== null;
  const line = [!planned && plainWhen(automation), last && `${AUTOMATION.last} ${dateClock(last.at)}`, last?.outcome && outcomeWord(last)].filter(Boolean).join(SEP);
  return (
    <li class={`row routine${automation.state === "off" ? " is-off" : ""}`}>
      <div class="routine-line">
        <button type="button" class="row-button" onClick={() => open({ kind: "automation", id: automation.id })}>
          <span class="row-mark"><Glyph name="repeat" /></span>
          <span class="lines">
            <span class="title wrap-line">{automation.name}{mark && <span class={`routine-last${mark === "cross" ? " is-failed" : ""}`}><Glyph name={mark === "cross" ? "failed" : "passed"} /></span>}</span>
            <span class="sub wrap-line">{AUTOMATION[automation.state]}</span>
          </span>
          {automation.next_run !== null && <span class="routine-next"><span class="sub">{AUTOMATION.next}</span><DayClock at={automation.next_run} /></span>}
        </button>
        {toggle && <button type="button" role="switch" class="settings-switch" aria-label={`${automation.name} ${AUTOMATION.on}`} aria-checked={toggle === "pause"} disabled={pending} onClick={() => void change(toggle)}><span class="switch" aria-hidden="true" /></button>}
      </div>
      {line && <p class="sub wrap-line">{line}</p>}
      {refused && <p class="routine-refused" role="alert">{W.writeFailed}</p>}
    </li>
  );
}

const KINDS = ["routine", "monitor", "follow_up"] as const satisfies readonly Automation["kind"][];

export function Automations({ agent }: { agent: string }) {
  const { store } = useApp(), status = store.status("automations", agent), automations = store.get("automations", agent)?.automations ?? [];
  return (
    <div class="agent-work">
      {automations.length > 0 && status === "ok" ? <p class="sub">{automationLine(status, automations)}</p> : <ReadState status={status} empty={W.empty} />}
      {KINDS.map((kind) => {
        const rows = automations.filter((each) => each.kind === kind);
        return rows.length > 0 && (
          <section key={kind}>
            <h3>{AUTOMATION[kind]}</h3>
            <ul class="rows" aria-label={AUTOMATION[kind]}>{rows.map((each) => <RoutineRow key={each.id} agent={agent} automation={each} />)}</ul>
          </section>
        );
      })}
    </div>
  );
}

function FireItem({ fire }: { fire: Fire }) {
  const mark = fire.outcome ? FIRE_MARK[fire.outcome] : "check", time = clock(fire.at), day = dateClock(fire.at).slice(0, -time.length - 1);
  return (
    <li class={`fire${fire.outcome === "failed" ? " is-failed" : mark ? "" : " is-skipped"}`}>
      <span class="fire-day">{day}</span>
      <span class="fire-dot">{mark && <Glyph name={mark} />}</span>
      <span class="lines">
        <strong class="wrap-line">{outcomeWord(fire)}</strong>
        <span class="sub wrap-line">{[time, fire.outcome === "failed" && fire.reason, fire.missed > 0 && AUTOMATION.missed(fire.missed)].filter(Boolean).join(SEP)}</span>
      </span>
    </li>
  );
}

/** A monitor's crossing card in a chat (MessageRef kind `monitor`): its name and the core's line, which holds the observed
 *  value inside free text and so is shown whole. A goal's thread has no sidebar: there it opens beside the agent's chat. */
export function MonitorCard({ agent, id, title, line }: { agent: string; id: string; title?: string; line: string }) {
  const side = useSideNav();
  return (
    <button type="button" class="item-card is-row monitor-card" data-testid="monitor-card" onClick={() => side.open(agent, { kind: "automation", id }, "chat")}>
      <span class="item-card-row">
        <span class="monitor-card-mark"><ActivityIcon /></span>
        <span class="item-card-text"><span class="item-card-title">{title || AUTOMATION.monitor}</span> <span class="item-card-status"><span class="one-line">{line}</span></span></span>
        <Disclosure />
      </span>
    </button>
  );
}

export function AutomationDetail({ agent, id }: { agent: string; id: string }) {
  const { store } = useApp(), { pending, refused, change } = useAutomationChange(agent, id);
  const automation = store.get("automations", agent)?.automations.find((entry) => entry.id === id);
  const status = store.status("automations", agent);
  if (!automation || status !== "ok") return <div class="agent-work"><ReadState status={status} empty={W.notFound} /></div>;
  const toggle = toggleOf(automation);
  const canRun = automation.state === "on" || automation.state === "off" || automation.state === "watching";
  return (
    <div class="agent-work" data-testid="automation-detail">
      <div class="routine-head"><strong class="wrap-line">{automation.name}</strong><span class="routine-tag">{AUTOMATION[automation.kind]}</span><span class="routine-tag">{AUTOMATION[automation.state]}</span></div>
      <dl class="group-card routine-facts">
        <div><dt>{automation.kind === "monitor" ? AUTOMATION.condition : AUTOMATION.runsAt}</dt><dd>{plainWhen(automation) ?? automation.when}</dd></div>
        {automation.next_run !== null && <div class="is-next"><dt>{AUTOMATION.next}</dt><dd>{dateClock(automation.next_run)}</dd></div>}
      </dl>
      {canRun && (
        <div class="automation-actions">
          {toggle && <button type="button" class="agent-button" disabled={pending} onClick={() => void change(toggle)}><Glyph name={toggle === "pause" ? "pause" : "play"} />{AUTOMATION[toggle]}</button>}
          <button type="button" class="agent-button is-filled" disabled={pending} onClick={() => void change("run")}><Glyph name="play" />{AUTOMATION.run}</button>
        </div>
      )}
      {refused && <p class="routine-refused" role="alert">{W.writeFailed}</p>}
      <section class="group-card fires">
        <h3>{AUTOMATION.history}</h3>
        {automation.fires.length ? <ol aria-label={AUTOMATION.history}>{automation.fires.map((fire) => <FireItem key={fire.turn ?? fire.slot} fire={fire} />)}</ol> : <p class="sub">{W.empty}</p>}
      </section>
    </div>
  );
}
