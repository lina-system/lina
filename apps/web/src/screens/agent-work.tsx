import type { ComponentChildren } from "preact";
import { useEffect, useState } from "preact/hooks";
import { agentFinalItems, type Automation, type AutomationAction, type GoalItem } from "../../../client/src/api/client";
import type { Store } from "../../../client/src/data/store";
import { itemLine, itemWords } from "../../../client/src/model";
import { plainSchedule } from "../../../client/src/model/schedule";
import type { SideItem } from "../side";
import { dateClock } from "../../../client/src/time";
import { CardMark, useCards } from "../ui/card";
import { ActivityIcon, NoteIcon, SlidersIcon } from "../ui/icons";
import { Disclosure, useApp } from "../ui/parts";
import { useOpen } from "../ui/side-nav";
import { AUTOMATION, SEP, STATE_WORD, W } from "../../../client/src/words";
import { useTurnWord } from "./talk";
import "./agent-work.css";

const nextRun = (automation: Automation) => automation.next_run === null ? null : `${AUTOMATION.next}${SEP}${dateClock(automation.next_run)}`;
const toggleOf = (automation: Automation) => automation.state === "on" ? "pause" : automation.state === "off" ? "resume" : null;

/** `plain` leaves out a schedule that has no plain words and gives its next run instead. */
function Summary({ automation, showLast = false, plain = false }: { automation: Automation; showLast?: boolean; plain?: boolean }) {
  const when = automation.kind === "routine" ? plainSchedule(automation.when) ?? (plain ? nextRun(automation) : automation.when) : automation.when;
  return (
    <span class="lines">
      <span class="title wrap-line">{automation.name}</span>
      <span class="sub wrap-line">{[AUTOMATION[automation.kind], AUTOMATION[automation.state]].join(SEP)}</span>
      {when && <span class="sub wrap-line">{when}</span>}
      {showLast && automation.fires[0] && <span class="sub">{AUTOMATION.last}{SEP}{dateClock(automation.fires[0].at)}</span>}
    </span>
  );
}

function ReadState({ status, empty }: { status: ReturnType<Store["status"]>; empty: string }) {
  const { store } = useApp();
  if (status === "failed") return <p role="alert">{W.readFailed()} <button class="text-button" onClick={() => void store.readFailed()}>{W.retry}</button></p>;
  return <p class="sub">{status === "pending" ? W.loading : status === "missing" ? W.notFound : empty}</p>;
}

function Row({ item, children }: { item: SideItem; children: ComponentChildren }) {
  const open = useOpen();
  return <li class="row"><button type="button" class="row-button" onClick={() => open(item)}>{children}<Disclosure /></button></li>;
}

function automationLine(status: ReturnType<Store["status"]>, automations: readonly Automation[]): string {
  if (status === "pending") return W.loading;
  if (status !== "ok") return W.readFailed();
  const on = automations.filter((each) => each.state === "on"), runs = on.flatMap((each) => each.next_run ?? []);
  return [on.length ? `${AUTOMATION.on} ${on.length}` : automations.length ? AUTOMATION.off : W.empty, runs.length && `${AUTOMATION.next} ${dateClock(Math.min(...runs))}`].filter(Boolean).join(SEP);
}

function useAutomationChange(agent: string, id: string) {
  const { store } = useApp(), [request, setRequest] = useState<"idle" | "pending" | "failed">("idle");
  async function change(action: AutomationAction) {
    setRequest("pending");
    const result = await store.write((source) => source.changeAutomation(agent, id, action), { refresh: false });
    if (result.ok || result.status === 404) await store.invalidate([["automations", agent]]);
    setRequest(result.ok ? "idle" : "failed");
  }
  return { request, change };
}

function DoingNow({ agent, goal }: { agent: string; goal: GoalItem | undefined }) {
  const turn = useTurnWord(agent);
  return (
    <section data-testid="agent-now">
      <h3>{W.doingNow}</h3>
      <ul class="rows group-card" aria-label={W.doingNow}>
        {goal ? (
          <Row item={{ kind: "item", id: goal.id }}><span class="lines"><span class="title wrap-line">{goal.title}</span><span class="sub">{STATE_WORD.in_progress}</span></span></Row>
        ) : <li class="row"><div class="row-body"><span class="lines title">{turn ?? W.resting}</span></div></li>}
      </ul>
    </section>
  );
}

// `relationship` stays out: the core writes one of two fixed sentences there, not the agent's own words (docs/design/chat.md, Read model).
function Tastes({ agent }: { agent: string }) {
  const { store } = useApp(), [tastes, setTastes] = useState<string>();
  useEffect(() => {
    let current = true;
    void store.source.agentSettings(agent).then((read) => { if (current && read.kind === "data") setTastes(read.data.taste_summary); });
    return () => { current = false; };
  }, [agent, store]);
  if (!tastes) return null;
  return (
    <section data-testid="agent-tastes">
      <h3>{W.tastes}</h3>
      <ul class="rows group-card" aria-label={W.tastes}><li class="row"><div class="row-body"><span class="lines title wrap-line">{tastes}</span></div></li></ul>
    </section>
  );
}

function LiveRow({ agent, automation }: { agent: string; automation: Automation }) {
  const open = useOpen(), { request, change } = useAutomationChange(agent, automation.id), toggle = toggleOf(automation);
  return (
    <li class="row has-action">
      <button type="button" class="row-button" onClick={() => open({ kind: "automation", id: automation.id })}><Summary automation={automation} plain /></button>
      {toggle && <button type="button" class="text-button" aria-label={`${automation.name} ${AUTOMATION[toggle]}`} disabled={request === "pending"} onClick={() => void change(toggle)}>{AUTOMATION[toggle]}</button>}
      {request === "failed" && <span class="sub" role="alert">{W.writeFailed}</span>}
    </li>
  );
}

function LiveAutomations({ agent }: { agent: string }) {
  const { store } = useApp();
  if (store.status("automations", agent) !== "ok") return null;
  const live = (store.get("automations", agent)?.automations ?? []).filter(({ kind, state }) => kind !== "follow_up" && (state === "on" || state === "off" || state === "watching"));
  if (!live.length) return null;
  return (
    <section data-testid="agent-automations">
      <h3>{AUTOMATION.live}</h3>
      <ul class="rows group-card" aria-label={AUTOMATION.live}>
        {live.map((automation) => <LiveRow key={automation.id} agent={agent} automation={automation} />)}
      </ul>
    </section>
  );
}

export function AgentWork({ agent }: { agent: string }) {
  const { model, store } = useApp(), cardFor = useCards();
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
      {store.status("items") === "ok" && <DoingNow agent={agent} goal={active.find((goal) => goal.state === "running")} />}
      <Tastes key={agent} agent={agent} />
      <LiveAutomations key={`live:${agent}`} agent={agent} />
      <section>
        <h3>{W.goals}</h3>
        <ul class="rows group-card" aria-label={W.goals}>
          {goals.map((goal) => (
            <Row key={goal.id} item={{ kind: "item", id: goal.id }}>
              <CardMark card={cardFor(goal)} />
              <span class="lines">
                <span class="title wrap-line">{goal.title}</span>
                <span class="sub wrap-line">{goal.state === "done" ? `${W.done}${SEP}${dateClock(goal.since)}` : itemWords(itemLine(model, goal))}</span>
              </span>
            </Row>
          ))}
        </ul>
        {(!goals.length || goalStatus !== "ok") && <ReadState status={goalStatus} empty={W.empty} />}
      </section>
      <section>
        <h3>{W.agentRecords}</h3>
        <ul class="rows group-card" aria-label={W.agentRecords}>
          <Row item={{ kind: "automations" }}><ActivityIcon /><span class="lines"><span class="title">{AUTOMATION.title}</span><span class="sub wrap-line">{automationLine(store.status("automations", agent), store.get("automations", agent)?.automations ?? [])}</span></span></Row>
          <Row item={{ kind: "notebook" }}><NoteIcon /><span class="lines title">{W.notebook}</span></Row>
          <Row item={{ kind: "agent-settings" }}><SlidersIcon /><span class="lines title">{W.agentSettings}</span></Row>
        </ul>
      </section>
    </div>
  );
}

export function Automations({ agent }: { agent: string }) {
  const { store } = useApp(), status = store.status("automations", agent), automations = store.get("automations", agent)?.automations ?? [];
  return (
    <div class="agent-work">
      <ul class="rows group-card" aria-label={AUTOMATION.title}>
        {automations.map((automation) => <Row key={automation.id} item={{ kind: "automation", id: automation.id }}><Summary automation={automation} showLast /></Row>)}
      </ul>
      {(!automations.length || status !== "ok") && <ReadState status={status} empty={W.empty} />}
    </div>
  );
}

export function AutomationDetail({ agent, id }: { agent: string; id: string }) {
  const { store } = useApp(), { request, change } = useAutomationChange(agent, id);
  const automation = store.get("automations", agent)?.automations.find((entry) => entry.id === id);
  const status = store.status("automations", agent);
  if (!automation || status !== "ok") return <div class="agent-work"><ReadState status={status} empty={W.notFound} /></div>;
  const toggle = toggleOf(automation), next = nextRun(automation);
  const canRun = automation.state === "on" || automation.state === "off" || automation.state === "watching";
  return (
    <div class="agent-work" data-testid="automation-detail">
      <section class="automation-summary">
        <Summary automation={automation} />
        {next && <span class="sub">{next}</span>}
        <div class="automation-actions">
          {toggle && <button type="button" class={toggle === "resume" ? "is-filled" : undefined} disabled={request === "pending"} onClick={() => void change(toggle)}>{AUTOMATION[toggle]}</button>}
          {canRun && <button type="button" disabled={request === "pending"} onClick={() => void change("run")}>{AUTOMATION.run}</button>}
        </div>
        {request === "failed" && <span role="alert">{W.writeFailed}</span>}
      </section>
      <section>
        <h3>{AUTOMATION.history}</h3>
        {automation.fires.length ? (
          <ol class="rows group-card" aria-label={AUTOMATION.history}>
            {automation.fires.map((fire) => (
              <li class="row" key={fire.turn ?? fire.slot}>
                <div class="row-body">
                  <span class="lines">
                    <span class="wrap-line">{dateClock(fire.at)}{fire.outcome && `${SEP}${AUTOMATION[fire.outcome]}`}</span>
                    {fire.outcome === "failed" && fire.reason && <span class="sub wrap-line">{fire.reason}</span>}
                    {fire.missed > 0 && <span class="sub">{AUTOMATION.missed(fire.missed)}</span>}
                  </span>
                </div>
              </li>
            ))}
          </ol>
        ) : <p class="sub">{W.empty}</p>}
      </section>
    </div>
  );
}
